use std::cmp::Ordering;
use std::collections::BinaryHeap;

use rstar::{AABB, PointDistance, RTree, RTreeObject};
use transit_registry::{TransitMode, WayDir};

use crate::config::{MatchConfig, ModeSnapRule, RoutingConfig};
use crate::fast_hash::FastHashMap;
use crate::geo::{
    LocalProjection, dist_m, project_point_to_segment_xy, subsample_shape, unit_vec_xy,
};
use crate::osm::OsmTrackWay;

const DENSE_EDGE_LIMIT: usize = 1_500_000;
const NO_EDGE: u32 = u32::MAX;

/// Compact 28-byte `Copy` directed half-edge in CSR layout.
#[derive(Debug, Clone, Copy)]
pub struct GraphEdge {
    pub from: u32,
    pub to: u32,
    pub length_m: f32,
    pub cost_m: f32,
    pub dir_ux: f32,
    pub dir_uy: f32,
    pub way_idx: u32,
}

/// Metric-projected R-Tree segment item with exact point-to-segment distance.
#[derive(Debug, Clone, Copy)]
pub struct EdgeRTreeItem {
    pub from: u32,
    pub to: u32,
    pub from_xy: [f64; 2],
    pub to_xy: [f64; 2],
    pub dir: WayDir,
    pub way_idx: u32,
}

impl RTreeObject for EdgeRTreeItem {
    type Envelope = AABB<[f64; 2]>;

    fn envelope(&self) -> Self::Envelope {
        AABB::from_corners(
            [
                self.from_xy[0].min(self.to_xy[0]),
                self.from_xy[1].min(self.to_xy[1]),
            ],
            [
                self.from_xy[0].max(self.to_xy[0]),
                self.from_xy[1].max(self.to_xy[1]),
            ],
        )
    }
}

impl PointDistance for EdgeRTreeItem {
    fn distance_2(&self, point: &[f64; 2]) -> f64 {
        let (_, dist) = project_point_to_segment_xy(*point, self.from_xy, self.to_xy);
        dist * dist
    }
}

#[derive(Debug, Clone)]
pub struct WaySnapHit {
    pub point: [f64; 2],
    pub osm_edge: [i64; 2],
    pub distance_m: f64,
    pub way_name: Option<String>,
}

/// Dense `u32` CSR transit track/road graph with metric edge R-Tree.
pub struct TrackGraph {
    pub mode: TransitMode,
    pub projection: LocalProjection,
    pub osm_node_ids: Vec<i64>,
    pub coords_wgs84: Vec<[f64; 2]>,
    pub coords_xy: Vec<[f64; 2]>,
    pub adj_offsets: Vec<u32>,
    pub edges: Vec<GraphEdge>,
    pub way_names: Vec<Option<String>>,
    pub way_osm_ids: Vec<i64>,
    pub edge_rtree: RTree<EdgeRTreeItem>,
}

impl TrackGraph {
    pub fn build(
        mode: TransitMode,
        ways: &[OsmTrackWay],
        projection: LocalProjection,
        config: &MatchConfig,
    ) -> Self {
        let rule = config.modes.get(mode);
        let reverse_factor = config.routing.preferred_dir_reverse_factor as f32;

        let mut osm_to_dense: FastHashMap<i64, u32> = FastHashMap::default();
        let mut osm_node_ids: Vec<i64> = Vec::new();
        let mut coords_wgs84: Vec<[f64; 2]> = Vec::new();
        let mut coords_xy: Vec<[f64; 2]> = Vec::new();

        let mut way_names: Vec<Option<String>> = Vec::with_capacity(ways.len());
        let mut way_osm_ids: Vec<i64> = Vec::with_capacity(ways.len());
        let mut raw_edges: Vec<GraphEdge> = Vec::new();
        let mut rtree_items: Vec<EdgeRTreeItem> = Vec::new();

        let intern_node = |osm_id: i64,
                           wgs: [f64; 2],
                           map: &mut FastHashMap<i64, u32>,
                           ids: &mut Vec<i64>,
                           c_wgs: &mut Vec<[f64; 2]>,
                           c_xy: &mut Vec<[f64; 2]>|
         -> u32 {
            if let Some(&idx) = map.get(&osm_id) {
                return idx;
            }
            let idx = ids.len() as u32;
            ids.push(osm_id);
            c_wgs.push(wgs);
            c_xy.push(projection.project(wgs));
            map.insert(osm_id, idx);
            idx
        };

        for way in ways {
            if way.node_ids.len() < 2 || way.node_ids.len() != way.coords.len() {
                continue;
            }
            let way_idx = way_names.len() as u32;
            way_names.push(way.name.clone());
            way_osm_ids.push(way.way_id);

            let dense_nodes: Vec<u32> = way
                .node_ids
                .iter()
                .zip(&way.coords)
                .map(|(&nid, &pt)| {
                    intern_node(
                        nid,
                        pt,
                        &mut osm_to_dense,
                        &mut osm_node_ids,
                        &mut coords_wgs84,
                        &mut coords_xy,
                    )
                })
                .collect();

            for pair in dense_nodes.windows(2) {
                let (u, v) = (pair[0], pair[1]);
                if u == v {
                    continue;
                }
                let u_xy = coords_xy[u as usize];
                let v_xy = coords_xy[v as usize];
                let dx = v_xy[0] - u_xy[0];
                let dy = v_xy[1] - u_xy[1];
                let proj_len = (dx * dx + dy * dy).sqrt();
                let true_len = dist_m(coords_wgs84[u as usize], coords_wgs84[v as usize]);
                if proj_len < 1e-3 || true_len < 1e-3 {
                    continue;
                }
                let len_f32 = true_len as f32;
                let ux = (dx / proj_len) as f32;
                let uy = (dy / proj_len) as f32;

                rtree_items.push(EdgeRTreeItem {
                    from: u,
                    to: v,
                    from_xy: u_xy,
                    to_xy: v_xy,
                    dir: way.dir,
                    way_idx,
                });

                let make_fwd = |cost: f32| GraphEdge {
                    from: u,
                    to: v,
                    length_m: len_f32,
                    cost_m: cost,
                    dir_ux: ux,
                    dir_uy: uy,
                    way_idx,
                };
                let make_bwd = |cost: f32| GraphEdge {
                    from: v,
                    to: u,
                    length_m: len_f32,
                    cost_m: cost,
                    dir_ux: -ux,
                    dir_uy: -uy,
                    way_idx,
                };

                match way.dir {
                    WayDir::Both => {
                        raw_edges.push(make_fwd(len_f32));
                        raw_edges.push(make_bwd(len_f32));
                    }
                    WayDir::Forward => {
                        raw_edges.push(make_fwd(len_f32));
                        if !rule.respect_oneway {
                            raw_edges.push(make_bwd(len_f32));
                        }
                    }
                    WayDir::Backward => {
                        raw_edges.push(make_bwd(len_f32));
                        if !rule.respect_oneway {
                            raw_edges.push(make_fwd(len_f32));
                        }
                    }
                    WayDir::PreferForward => {
                        raw_edges.push(make_fwd(len_f32));
                        raw_edges.push(make_bwd(len_f32 * reverse_factor));
                    }
                    WayDir::PreferBackward => {
                        raw_edges.push(make_bwd(len_f32));
                        raw_edges.push(make_fwd(len_f32 * reverse_factor));
                    }
                }
            }
        }

        // Pack directed edges into CSR format by `from` node.
        let n_nodes = osm_node_ids.len();
        let mut counts = vec![0u32; n_nodes];
        for e in &raw_edges {
            counts[e.from as usize] += 1;
        }
        let mut adj_offsets = Vec::with_capacity(n_nodes + 1);
        let mut acc = 0u32;
        adj_offsets.push(0);
        for c in &counts {
            acc += *c;
            adj_offsets.push(acc);
        }
        let mut cursor = adj_offsets[..n_nodes].to_vec();
        let mut edges = vec![
            GraphEdge {
                from: 0,
                to: 0,
                length_m: 0.0,
                cost_m: 0.0,
                dir_ux: 0.0,
                dir_uy: 0.0,
                way_idx: 0,
            };
            raw_edges.len()
        ];
        for e in raw_edges {
            let slot = cursor[e.from as usize] as usize;
            edges[slot] = e;
            cursor[e.from as usize] += 1;
        }

        let edge_rtree = RTree::bulk_load(rtree_items);

        Self {
            mode,
            projection,
            osm_node_ids,
            coords_wgs84,
            coords_xy,
            adj_offsets,
            edges,
            way_names,
            way_osm_ids,
            edge_rtree,
        }
    }

    #[inline]
    pub fn node_count(&self) -> usize {
        self.osm_node_ids.len()
    }

    #[inline]
    pub fn outgoing_range(&self, node: u32) -> std::ops::Range<usize> {
        let start = self.adj_offsets[node as usize] as usize;
        let end = self.adj_offsets[node as usize + 1] as usize;
        start..end
    }

    /// Finds the name of a way connecting consecutive dense nodes `u -> v` (if any).
    pub fn edge_way_name(&self, u: u32, v: u32) -> Option<&str> {
        for idx in self.outgoing_range(u) {
            let e = &self.edges[idx];
            if e.to == v {
                return self.way_names[e.way_idx as usize].as_deref();
            }
        }
        None
    }

    /// Snaps an arbitrary WGS84 coordinate onto the nearest graph edge within `max_dist_m`.
    pub fn snap_point(&self, point: [f64; 2], max_dist_m: f64) -> Option<WaySnapHit> {
        let pt_xy = self.projection.project(point);
        let search_r = max_dist_m * self.projection.search_radius_factor(point[1]);
        let max_sq = search_r * search_r;
        let mut best: Option<WaySnapHit> = None;
        for (item, dist_sq) in self
            .edge_rtree
            .nearest_neighbor_iter_with_distance_2(&pt_xy)
            .take(8)
        {
            if dist_sq > max_sq {
                break;
            }
            let (proj_xy, _) = project_point_to_segment_xy(pt_xy, item.from_xy, item.to_xy);
            let proj_wgs = self.projection.unproject(proj_xy);
            let true_dist = dist_m(point, proj_wgs);
            if true_dist <= max_dist_m
                && best.as_ref().is_none_or(|cur| true_dist < cur.distance_m)
            {
                best = Some(WaySnapHit {
                    point: proj_wgs,
                    osm_edge: [
                        self.osm_node_ids[item.from as usize],
                        self.osm_node_ids[item.to as usize],
                    ],
                    distance_m: true_dist,
                    way_name: self.way_names[item.way_idx as usize].clone(),
                });
            }
        }
        best
    }
}

#[derive(Debug, Clone, Copy)]
struct HeapEntry {
    cost: f32,
    edge_idx: u32,
}

impl PartialEq for HeapEntry {
    fn eq(&self, other: &Self) -> bool {
        self.edge_idx == other.edge_idx && self.cost.to_bits() == other.cost.to_bits()
    }
}

impl Eq for HeapEntry {}

impl Ord for HeapEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .cost
            .total_cmp(&self.cost)
            .then_with(|| other.edge_idx.cmp(&self.edge_idx))
    }
}

impl PartialOrd for HeapEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

enum EdgeStateTable {
    Dense {
        generation: u32,
        seen: Vec<u32>,
        dist: Vec<f32>,
        parent: Vec<u32>,
    },
    Sparse(FastHashMap<u32, (f32, u32)>),
}

impl EdgeStateTable {
    fn new() -> Self {
        Self::Sparse(FastHashMap::default())
    }

    fn prepare(&mut self, edge_count: usize) {
        if edge_count <= DENSE_EDGE_LIMIT {
            match self {
                Self::Dense {
                    generation,
                    seen,
                    dist,
                    parent,
                } => {
                    if seen.len() < edge_count {
                        seen.resize(edge_count, 0);
                        dist.resize(edge_count, f32::INFINITY);
                        parent.resize(edge_count, NO_EDGE);
                    }
                    *generation = generation.wrapping_add(1);
                    if *generation == 0 {
                        seen.fill(0);
                        *generation = 1;
                    }
                }
                Self::Sparse(_) => {
                    *self = Self::Dense {
                        generation: 1,
                        seen: vec![0; edge_count],
                        dist: vec![f32::INFINITY; edge_count],
                        parent: vec![NO_EDGE; edge_count],
                    };
                }
            }
        } else {
            match self {
                Self::Sparse(map) => map.clear(),
                Self::Dense { .. } => *self = Self::Sparse(FastHashMap::default()),
            }
        }
    }

    #[inline]
    fn get_dist(&self, edge_idx: u32) -> f32 {
        match self {
            Self::Dense {
                generation,
                seen,
                dist,
                ..
            } => {
                if seen[edge_idx as usize] == *generation {
                    dist[edge_idx as usize]
                } else {
                    f32::INFINITY
                }
            }
            Self::Sparse(map) => map
                .get(&edge_idx)
                .map_or(f32::INFINITY, |&(d, _)| d),
        }
    }

    #[inline]
    fn get_parent(&self, edge_idx: u32) -> u32 {
        match self {
            Self::Dense {
                generation,
                seen,
                parent,
                ..
            } => {
                if seen[edge_idx as usize] == *generation {
                    parent[edge_idx as usize]
                } else {
                    NO_EDGE
                }
            }
            Self::Sparse(map) => map.get(&edge_idx).map_or(NO_EDGE, |&(_, p)| p),
        }
    }

    #[inline]
    fn set(&mut self, edge_idx: u32, cost: f32, prev_edge: u32) {
        match self {
            Self::Dense {
                generation,
                seen,
                dist,
                parent,
            } => {
                let i = edge_idx as usize;
                seen[i] = *generation;
                dist[i] = cost;
                parent[i] = prev_edge;
            }
            Self::Sparse(map) => {
                map.insert(edge_idx, (cost, prev_edge));
            }
        }
    }
}

/// Zero-allocation thread-local Dijkstra workspace with generation counters and edge-based turn state.
pub struct SearchWorkspace {
    state: EdgeStateTable,
    heap: BinaryHeap<HeapEntry>,
    target_best: Vec<(f32, u32)>,
}

impl Default for SearchWorkspace {
    fn default() -> Self {
        Self::new()
    }
}

impl SearchWorkspace {
    pub fn new() -> Self {
        Self {
            state: EdgeStateTable::new(),
            heap: BinaryHeap::with_capacity(256),
            target_best: Vec::with_capacity(16),
        }
    }

    #[inline]
    fn turn_penalty(
        in_edge: GraphEdge,
        out_edge: GraphEdge,
        mode: TransitMode,
        rule: &ModeSnapRule,
        routing: &RoutingConfig,
    ) -> Option<f32> {
        if rule.forbid_uturns && out_edge.to == in_edge.from {
            return None;
        }
        let cos_turn = in_edge.dir_ux * out_edge.dir_ux + in_edge.dir_uy * out_edge.dir_uy;
        if mode.is_rail_like() {
            if cos_turn < routing.rail_sharp_turn_cos as f32 {
                return None;
            }
            Some(0.0)
        } else if cos_turn < routing.road_sharp_turn_cos as f32 {
            Some(routing.road_sharp_turn_penalty_m as f32)
        } else {
            Some(0.0)
        }
    }

    /// Single-source multi-target edge-based Dijkstra search.
    ///
    /// Returns a slice of `(distance_m, final_edge_idx)` aligned 1-to-1 with `targets`
    /// (`distance_m == f32::INFINITY` if unreachable within `max_budget_m`).
    #[allow(clippy::too_many_arguments)]
    pub fn multi_target_dijkstra(
        &mut self,
        graph: &TrackGraph,
        src_node: u32,
        incoming_edge: Option<u32>,
        targets: &[u32],
        max_budget_m: f32,
        rule: &ModeSnapRule,
        routing: &RoutingConfig,
    ) -> &[(f32, u32)] {
        self.target_best.clear();
        self.target_best
            .resize(targets.len(), (f32::INFINITY, NO_EDGE));

        let mut remaining_targets = 0usize;
        for (i, &t) in targets.iter().enumerate() {
            if t == src_node {
                self.target_best[i] = (0.0, incoming_edge.unwrap_or(NO_EDGE));
            } else {
                remaining_targets += 1;
            }
        }
        if remaining_targets == 0 || graph.edges.is_empty() {
            return &self.target_best;
        }

        self.state.prepare(graph.edges.len());
        self.heap.clear();

        let in_edge_opt = incoming_edge
            .filter(|&e| e != NO_EDGE && (e as usize) < graph.edges.len())
            .map(|e| graph.edges[e as usize]);

        // Seed outgoing edges from `src_node` honoring incoming turn constraints.
        for edge_idx in graph.outgoing_range(src_node) {
            let e = graph.edges[edge_idx];
            let penalty = if let Some(in_e) = in_edge_opt {
                let Some(p) = Self::turn_penalty(in_e, e, graph.mode, rule, routing) else {
                    continue;
                };
                p
            } else {
                0.0
            };
            let cost = e.cost_m + penalty;
            if cost <= max_budget_m {
                self.state.set(edge_idx as u32, cost, NO_EDGE);
                self.heap.push(HeapEntry {
                    cost,
                    edge_idx: edge_idx as u32,
                });
            }
        }

        while let Some(HeapEntry { cost, edge_idx }) = self.heap.pop() {
            if cost > max_budget_m || cost > self.state.get_dist(edge_idx) {
                continue;
            }
            let cur_edge = graph.edges[edge_idx as usize];
            let u = cur_edge.to;

            for (i, &t) in targets.iter().enumerate() {
                if t == u && cost < self.target_best[i].0 {
                    if self.target_best[i].0.is_infinite() {
                        remaining_targets -= 1;
                    }
                    self.target_best[i] = (cost, edge_idx);
                }
            }
            if remaining_targets == 0 {
                break;
            }

            for next_idx in graph.outgoing_range(u) {
                let next_edge = graph.edges[next_idx];
                let Some(penalty) =
                    Self::turn_penalty(cur_edge, next_edge, graph.mode, rule, routing)
                else {
                    continue;
                };
                let next_cost = cost + next_edge.cost_m + penalty;
                if next_cost <= max_budget_m && next_cost < self.state.get_dist(next_idx as u32) {
                    self.state.set(next_idx as u32, next_cost, edge_idx);
                    self.heap.push(HeapEntry {
                        cost: next_cost,
                        edge_idx: next_idx as u32,
                    });
                }
            }
        }

        &self.target_best
    }

    /// Reconstructs the shortest node sequence `src_node -> ... -> dst_node` and final incoming edge.
    #[allow(clippy::too_many_arguments)]
    pub fn shortest_path_nodes(
        &mut self,
        graph: &TrackGraph,
        src_node: u32,
        incoming_edge: Option<u32>,
        dst_node: u32,
        max_budget_m: f32,
        rule: &ModeSnapRule,
        routing: &RoutingConfig,
    ) -> Option<(Vec<u32>, Option<u32>)> {
        if src_node == dst_node {
            return Some((vec![src_node], incoming_edge));
        }
        let target = [dst_node];
        let res = self.multi_target_dijkstra(
            graph,
            src_node,
            incoming_edge,
            &target,
            max_budget_m,
            rule,
            routing,
        );
        let (dist, end_edge) = res[0];
        if !dist.is_finite() || end_edge == NO_EDGE {
            return None;
        }
        let mut nodes = Vec::new();
        let mut cur = end_edge;
        let mut guard = 0usize;
        while cur != NO_EDGE && guard < graph.edges.len() + 1 {
            guard += 1;
            let e = graph.edges[cur as usize];
            nodes.push(e.to);
            let prev = self.state.get_parent(cur);
            if prev == NO_EDGE {
                nodes.push(e.from);
                break;
            }
            cur = prev;
        }
        nodes.reverse();
        Some((nodes, Some(end_edge)))
    }
}

#[derive(Debug, Clone, Copy)]
struct SampleCandidate {
    node: u32,
    emission_m: f64,
}

/// Result of map-matching a GTFS polyline against a [`TrackGraph`].
///
/// Routing gaps split into distinct contiguous chains — NEVER bridged by synthetic teleport edges.
#[derive(Debug, Clone, Default)]
pub struct MatchedShape {
    pub chains: Vec<Vec<u32>>,
    pub snap_failures: usize,
    pub route_gaps: usize,
}

fn gather_candidates(
    graph: &TrackGraph,
    sample_wgs: [f64; 2],
    sample_xy: [f64; 2],
    heading_xy: Option<[f64; 2]>,
    rule: &ModeSnapRule,
    routing: &RoutingConfig,
) -> Vec<SampleCandidate> {
    let max_snap = rule.max_path_snap_m;
    let search_snap = max_snap * graph.projection.search_radius_factor(sample_wgs[1]);
    let max_sq = search_snap * search_snap;
    let mut best_by_node: FastHashMap<u32, f64> = FastHashMap::default();

    for (item, dist_sq) in graph
        .edge_rtree
        .nearest_neighbor_iter_with_distance_2(&sample_xy)
        .take(routing.rtree_candidate_scan_limit)
    {
        if dist_sq > max_sq {
            break;
        }
        let (proj_xy, _) = project_point_to_segment_xy(sample_xy, item.from_xy, item.to_xy);
        let proj_dist = dist_m(sample_wgs, graph.projection.unproject(proj_xy));
        if proj_dist > max_snap {
            continue;
        }

        let mut penalty = proj_dist;
        let edge_unit = unit_vec_xy(item.from_xy, item.to_xy);
        if let (Some(h), Some(eu)) = (heading_xy, edge_unit) {
            let dot = h[0] * eu[0] + h[1] * eu[1];
            if rule.respect_oneway {
                match item.dir {
                    WayDir::Forward if dot < -0.25 => penalty += routing.wrong_way_penalty_m,
                    WayDir::Backward if dot > 0.25 => penalty += routing.wrong_way_penalty_m,
                    WayDir::PreferForward if dot < -0.25 => {
                        penalty += routing.prefer_wrong_way_penalty_m;
                    }
                    WayDir::PreferBackward if dot > 0.25 => {
                        penalty += routing.prefer_wrong_way_penalty_m;
                    }
                    _ => {}
                }
            }
            penalty = (penalty - routing.heading_alignment_bonus_m * dot.abs()).max(0.0);
        }

        // Prefer the closer endpoint, while also offering the farther endpoint with a slight
        // tie-break offset so midpoint GPS jitter on one-way edges never forces an illegal U-turn gap.
        let d_from_sq = (sample_xy[0] - item.from_xy[0]).powi(2)
            + (sample_xy[1] - item.from_xy[1]).powi(2);
        let d_to_sq =
            (sample_xy[0] - item.to_xy[0]).powi(2) + (sample_xy[1] - item.to_xy[1]).powi(2);
        let (closer, farther) = if d_from_sq <= d_to_sq {
            (item.from, item.to)
        } else {
            (item.to, item.from)
        };

        for (node, cand_penalty) in [(closer, penalty), (farther, penalty + 1.0)] {
            best_by_node
                .entry(node)
                .and_modify(|cur| {
                    if cand_penalty < *cur {
                        *cur = cand_penalty;
                    }
                })
                .or_insert(cand_penalty);
        }
    }

    let mut candidates: Vec<SampleCandidate> = best_by_node
        .into_iter()
        .map(|(node, emission_m)| SampleCandidate { node, emission_m })
        .collect();
    candidates.sort_unstable_by(|a, b| {
        a.emission_m
            .total_cmp(&b.emission_m)
            .then_with(|| a.node.cmp(&b.node))
    });
    candidates.truncate(routing.candidate_limit);
    candidates
}

fn search_budget_m(straight_dist_m: f64, routing: &RoutingConfig) -> f32 {
    (straight_dist_m * routing.path_budget_factor + routing.path_budget_base_m)
        .max(routing.path_budget_min_m) as f32
}

/// Reconstructs the concrete OSM node chain for a decoded candidate sequence `[n_0, n_1, ..., n_k]`.
fn reconstruct_chain(
    graph: &TrackGraph,
    chosen_nodes: &[u32],
    sample_wgs: &[[f64; 2]],
    rule: &ModeSnapRule,
    routing: &RoutingConfig,
    ws: &mut SearchWorkspace,
) -> Vec<Vec<u32>> {
    if chosen_nodes.len() < 2 {
        return Vec::new();
    }
    let mut chains: Vec<Vec<u32>> = Vec::new();
    let mut cur_chain: Vec<u32> = vec![chosen_nodes[0]];
    let mut incoming_edge: Option<u32> = None;

    for i in 0..chosen_nodes.len() - 1 {
        let a = chosen_nodes[i];
        let b = chosen_nodes[i + 1];
        if a == b {
            continue;
        }
        let straight = dist_m(sample_wgs[i], sample_wgs[i + 1]);
        let node_dist = dist_m(graph.coords_wgs84[a as usize], graph.coords_wgs84[b as usize]);
        let budget = search_budget_m(straight.max(node_dist), routing);
        if let Some((seg_nodes, end_edge)) =
            ws.shortest_path_nodes(graph, a, incoming_edge, b, budget, rule, routing)
        {
            if cur_chain.last() == seg_nodes.first() {
                cur_chain.extend_from_slice(&seg_nodes[1..]);
            } else {
                cur_chain.extend_from_slice(&seg_nodes);
            }
            incoming_edge = end_edge;
        } else {
            // Even during final backtrack, never inject a synthetic teleport edge across a gap!
            if cur_chain.len() >= 2 {
                chains.push(std::mem::take(&mut cur_chain));
            } else {
                cur_chain.clear();
            }
            cur_chain.push(b);
            incoming_edge = None;
        }
    }
    if cur_chain.len() >= 2 {
        chains.push(cur_chain);
    }
    chains
}

/// Map-matches a GTFS shape polyline onto `graph` using Viterbi HMM sequence decoding
/// (or greedy chaining when `routing.use_viterbi_hmm == false`), splitting cleanly on routing gaps.
pub fn match_shape(
    graph: &TrackGraph,
    mode: TransitMode,
    raw_points: &[[f64; 2]],
    config: &MatchConfig,
    ws: &mut SearchWorkspace,
) -> MatchedShape {
    let mut result = MatchedShape::default();
    if raw_points.len() < 2 || graph.edges.is_empty() {
        return result;
    }

    let rule = config.modes.get(mode);
    let routing = &config.routing;
    let samples = subsample_shape(raw_points, config.sample_step_m);
    if samples.len() < 2 {
        return result;
    }

    let sample_xys: Vec<[f64; 2]> = samples
        .iter()
        .map(|&pt| graph.projection.project(pt))
        .collect();

    // Build per-sample candidate sets.
    let mut valid_steps: Vec<([f64; 2], [f64; 2], Vec<SampleCandidate>)> =
        Vec::with_capacity(samples.len());
    for i in 0..samples.len() {
        let heading = if i > 0 && i + 1 < samples.len() {
            unit_vec_xy(sample_xys[i - 1], sample_xys[i + 1])
        } else if i + 1 < samples.len() {
            unit_vec_xy(sample_xys[i], sample_xys[i + 1])
        } else {
            unit_vec_xy(sample_xys[i - 1], sample_xys[i])
        };
        let cands = gather_candidates(graph, samples[i], sample_xys[i], heading, rule, routing);
        if cands.is_empty() {
            result.snap_failures += 1;
        } else {
            valid_steps.push((samples[i], sample_xys[i], cands));
        }
    }

    if valid_steps.len() < 2 {
        return result;
    }

    let sigma = routing.hmm_emission_sigma_m.max(1.0);
    let beta = routing.hmm_transition_beta_m.max(1.0);
    let emission_nll = |c: SampleCandidate| -> f64 {
        let ratio = c.emission_m / sigma;
        0.5 * ratio * ratio
    };

    if !routing.use_viterbi_hmm {
        // Greedy fallback mode (still splits cleanly on gaps!).
        let chosen_nodes: Vec<u32> = valid_steps.iter().map(|(_, _, c)| c[0].node).collect();
        let wgs: Vec<[f64; 2]> = valid_steps.iter().map(|(w, _, _)| *w).collect();
        let chains = reconstruct_chain(graph, &chosen_nodes, &wgs, rule, routing, ws);
        result.route_gaps = chains.len().saturating_sub(1);
        result.chains = chains;
        return result;
    }

    // Viterbi HMM decoding with gap splitting!
    let mut segment_start = 0usize;
    let mut prev_costs: Vec<f64> = valid_steps[0]
        .2
        .iter()
        .map(|&c| emission_nll(c))
        .collect();
    let mut prev_in_edges: Vec<Option<u32>> = vec![None; valid_steps[0].2.len()];
    let mut backpointers: Vec<Vec<usize>> = Vec::new();
    let mut target_nodes_buf: Vec<u32> = Vec::with_capacity(routing.candidate_limit);

    let flush_viterbi_segment = |start_idx: usize,
                                 end_idx: usize,
                                 final_costs: &[f64],
                                 bps: &[Vec<usize>],
                                 steps: &[([f64; 2], [f64; 2], Vec<SampleCandidate>)],
                                 ws: &mut SearchWorkspace,
                                 out_chains: &mut Vec<Vec<u32>>| {
        if end_idx <= start_idx {
            return;
        }
        let Some((mut best_k, _)) = final_costs
            .iter()
            .enumerate()
            .filter(|(_, c)| c.is_finite())
            .min_by(|a, b| a.1.total_cmp(b.1))
        else {
            return;
        };
        let len = end_idx - start_idx + 1;
        let mut chosen_nodes = vec![0u32; len];
        let mut chosen_wgs = vec![[0.0; 2]; len];
        chosen_nodes[len - 1] = steps[end_idx].2[best_k].node;
        chosen_wgs[len - 1] = steps[end_idx].0;
        for step_offset in (0..bps.len()).rev() {
            best_k = bps[step_offset][best_k];
            let step_i = start_idx + step_offset;
            chosen_nodes[step_offset] = steps[step_i].2[best_k].node;
            chosen_wgs[step_offset] = steps[step_i].0;
        }
        let built = reconstruct_chain(graph, &chosen_nodes, &chosen_wgs, rule, routing, ws);
        out_chains.extend(built);
    };

    for t in 1..valid_steps.len() {
        let (prev_wgs, prev_xy, ref prev_cands) = valid_steps[t - 1];
        let (curr_wgs, curr_xy, ref curr_cands) = valid_steps[t];
        let straight = dist_m(prev_wgs, curr_wgs);
        let step_dx = curr_xy[0] - prev_xy[0];
        let step_dy = curr_xy[1] - prev_xy[1];
        let step_len_xy = (step_dx * step_dx + step_dy * step_dy).sqrt();

        target_nodes_buf.clear();
        target_nodes_buf.extend(curr_cands.iter().map(|c| c.node));

        let mut curr_costs = vec![f64::INFINITY; curr_cands.len()];
        let mut curr_bp = vec![0usize; curr_cands.len()];
        let mut curr_in_edges: Vec<Option<u32>> = vec![None; curr_cands.len()];

        for (i, &prev_cand) in prev_cands.iter().enumerate() {
            let base_cost = prev_costs[i];
            if !base_cost.is_finite() {
                continue;
            }
            let prev_node_wgs = graph.coords_wgs84[prev_cand.node as usize];
            let prev_node_xy = graph.coords_xy[prev_cand.node as usize];

            // Budget MUST accommodate the actual Euclidean distance between snapped graph nodes
            // (e.g. a 1 km straight motorway or railway edge between two OSM vertices)!
            let max_node_dist = target_nodes_buf
                .iter()
                .map(|&tn| dist_m(prev_node_wgs, graph.coords_wgs84[tn as usize]))
                .fold(straight, f64::max);
            let budget = search_budget_m(max_node_dist, routing);

            let dists = ws.multi_target_dijkstra(
                graph,
                prev_cand.node,
                prev_in_edges[i],
                &target_nodes_buf,
                budget,
                rule,
                routing,
            );
            for (j, &(route_dist, end_edge)) in dists.iter().enumerate() {
                if !route_dist.is_finite() {
                    continue;
                }
                let tgt_node = curr_cands[j].node as usize;
                let node_dist = dist_m(prev_node_wgs, graph.coords_wgs84[tgt_node]);
                let mut backward_pen = 0.0;
                if step_len_xy > 10.0 && node_dist > 15.0 {
                    let tgt_xy = graph.coords_xy[tgt_node];
                    let ndx = tgt_xy[0] - prev_node_xy[0];
                    let ndy = tgt_xy[1] - prev_node_xy[1];
                    let nlen = (ndx * ndx + ndy * ndy).sqrt();
                    if nlen > 1.0 && (ndx * step_dx + ndy * step_dy) / (nlen * step_len_xy) < -0.25 {
                        backward_pen = node_dist / beta;
                    }
                }
                let trans_nll = ((route_dist as f64) - node_dist).abs() / beta + backward_pen;
                let total = base_cost + trans_nll + emission_nll(curr_cands[j]);
                if total < curr_costs[j] {
                    curr_costs[j] = total;
                    curr_bp[j] = i;
                    curr_in_edges[j] = (end_edge != NO_EDGE).then_some(end_edge);
                }
            }
        }

        let any_reachable = curr_costs.iter().any(|c| c.is_finite());
        if any_reachable {
            backpointers.push(curr_bp);
            prev_costs = curr_costs;
            prev_in_edges = curr_in_edges;
        } else {
            // Routing gap! Finish the previous contiguous chain and start fresh at `t`.
            result.route_gaps += 1;
            flush_viterbi_segment(
                segment_start,
                t - 1,
                &prev_costs,
                &backpointers,
                &valid_steps,
                ws,
                &mut result.chains,
            );
            segment_start = t;
            backpointers.clear();
            prev_costs = curr_cands.iter().map(|&c| emission_nll(c)).collect();
            prev_in_edges = vec![None; curr_cands.len()];
        }
    }

    flush_viterbi_segment(
        segment_start,
        valid_steps.len() - 1,
        &prev_costs,
        &backpointers,
        &valid_steps,
        ws,
        &mut result.chains,
    );

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::BBox;

    fn make_way(way_id: i64, mode: TransitMode, dir: WayDir, nodes: &[(i64, [f64; 2])]) -> OsmTrackWay {
        OsmTrackWay {
            way_id,
            mode,
            dir,
            name: Some(format!("Way {way_id}")),
            track_ref: None,
            node_ids: nodes.iter().map(|(id, _)| *id).collect(),
            coords: nodes.iter().map(|(_, c)| *c).collect(),
        }
    }

    #[test]
    fn viterbi_hmm_picks_coherent_parallel_corridor_and_splits_gaps_cleanly() {
        // Build two disconnected rail segments separated by a 500m unmapped gap:
        // Segment 1: nodes 1 -> 2 -> 3 (south to north)
        // Segment 2: nodes 10 -> 11 -> 12 (farther north, disconnected!)
        let ways = vec![
            make_way(
                1,
                TransitMode::Tram,
                WayDir::Forward,
                &[
                    (1, [21.0000, 52.2000]),
                    (2, [21.0000, 52.2010]),
                    (3, [21.0000, 52.2020]),
                ],
            ),
            make_way(
                2,
                TransitMode::Tram,
                WayDir::Forward,
                &[
                    (10, [21.0000, 52.2060]),
                    (11, [21.0000, 52.2070]),
                    (12, [21.0000, 52.2080]),
                ],
            ),
        ];
        let proj = LocalProjection::from_bbox(BBox {
            min_lng: 20.99,
            min_lat: 52.19,
            max_lng: 21.01,
            max_lat: 52.21,
        });
        let cfg = MatchConfig::default();
        let graph = TrackGraph::build(TransitMode::Tram, &ways, proj, &cfg);
        let mut ws = SearchWorkspace::new();

        let shape = vec![
            [21.00002, 52.2000],
            [21.00002, 52.2010],
            [21.00002, 52.2020],
            [21.00002, 52.2060],
            [21.00002, 52.2070],
            [21.00002, 52.2080],
        ];
        let matched = match_shape(&graph, TransitMode::Tram, &shape, &cfg, &mut ws);
        assert_eq!(matched.route_gaps, 1, "gap between disconnected components must be counted");
        assert_eq!(
            matched.chains.len(),
            2,
            "disconnected components must split into 2 separate chains with zero teleport edges"
        );
        // Verify neither chain jumps from node 3 to node 10.
        for chain in &matched.chains {
            let osm_chain: Vec<i64> = chain.iter().map(|&u| graph.osm_node_ids[u as usize]).collect();
            assert!(!(osm_chain.contains(&3) && osm_chain.contains(&10)));
        }
    }

    #[test]
    fn long_single_osm_edge_over_500m_matches_without_false_gap() {
        // A single 900m straight one-way motorway/rail edge between two vertices (1 -> 2),
        // traversed by dense 80m GTFS shape samples!
        let ways = vec![make_way(
            99,
            TransitMode::Bus,
            WayDir::Forward,
            &[(1, [21.0000, 52.2000]), (2, [21.0000, 52.2082])], // ~906m long single edge
        )];
        let proj = LocalProjection::from_center([21.0000, 52.2040]);
        let cfg = MatchConfig::default();
        let graph = TrackGraph::build(TransitMode::Bus, &ways, proj, &cfg);
        let mut ws = SearchWorkspace::new();

        let shape: Vec<[f64; 2]> = (0..=10)
            .map(|i| [21.00002, 52.2000 + (i as f64) * 0.00082])
            .collect();
        let matched = match_shape(&graph, TransitMode::Bus, &shape, &cfg, &mut ws);
        assert_eq!(matched.route_gaps, 0, "900m unbroken OSM edge must NOT create a false route gap");
        assert_eq!(matched.chains.len(), 1);
        let osm_chain: Vec<i64> = matched.chains[0]
            .iter()
            .map(|&u| graph.osm_node_ids[u as usize])
            .collect();
        assert_eq!(osm_chain, vec![1, 2]);
    }

    #[test]
    fn rail_sharp_switchback_turn_is_forbidden_by_edge_based_dijkstra() {
        // Y-junction with a sharp acute V switchback: 1 -> 2 (north) and 2 -> 3 (south-southeast, acute < 30 deg -> cos < -0.8)
        let ways = vec![
            make_way(
                10,
                TransitMode::Rail,
                WayDir::Both,
                &[(1, [21.0000, 52.2000]), (2, [21.0000, 52.2020])],
            ),
            make_way(
                11,
                TransitMode::Rail,
                WayDir::Both,
                &[(2, [21.0000, 52.2020]), (3, [21.0003, 52.2000])],
            ),
        ];
        let proj = LocalProjection::from_center([21.0, 52.2]);
        let cfg = MatchConfig::default();
        let graph = TrackGraph::build(TransitMode::Rail, &ways, proj, &cfg);
        let mut ws = SearchWorkspace::new();

        let n1 = graph.osm_node_ids.iter().position(|&id| id == 1).unwrap() as u32;
        let n3 = graph.osm_node_ids.iter().position(|&id| id == 3).unwrap() as u32;
        let res = ws.shortest_path_nodes(
            &graph,
            n1,
            None,
            n3,
            1000.0,
            cfg.modes.get(TransitMode::Rail),
            &cfg.routing,
        );
        assert!(
            res.is_none(),
            "impossible acute rail switchback turn must be forbidden"
        );
    }
}
