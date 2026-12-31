pub mod search;
pub mod viterbi;

use rstar::{AABB, PointDistance, RTree, RTreeObject};
use transit_registry::{TransitMode, WayDir};

use crate::config::MatchConfig;
use crate::fast_hash::FastHashMap;
use crate::geo::{LocalProjection, distance_meters, project_point_to_segment_xy};
use crate::osm::OsmTrackWay;

pub use search::SearchWorkspace;
pub use viterbi::{MatchedShape, match_shape};

pub(super) const DENSE_EDGE_LIMIT: usize = 1_500_000;
pub(super) const NO_EDGE: u32 = u32::MAX;

/// Compact directed half-edge in CSR layout.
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
        let (_, distance) = project_point_to_segment_xy(*point, self.from_xy, self.to_xy);
        distance * distance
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
    pub is_passthrough: Vec<bool>,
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

        let est_way_nodes: usize = ways.iter().map(|w| w.node_ids.len()).sum();
        let est_unique_nodes = est_way_nodes.min(est_way_nodes * 3 / 4 + 64);
        let est_segments = est_way_nodes.saturating_sub(ways.len());

        let mut osm_to_dense: FastHashMap<i64, u32> =
            FastHashMap::with_capacity_and_hasher(est_unique_nodes, Default::default());
        let mut osm_node_ids: Vec<i64> = Vec::with_capacity(est_unique_nodes);
        let mut coords_wgs84: Vec<[f64; 2]> = Vec::with_capacity(est_unique_nodes);
        let mut coords_xy: Vec<[f64; 2]> = Vec::with_capacity(est_unique_nodes);

        let mut way_names: Vec<Option<String>> = Vec::with_capacity(ways.len());
        let mut way_osm_ids: Vec<i64> = Vec::with_capacity(ways.len());
        let mut raw_edges: Vec<GraphEdge> = Vec::with_capacity(est_segments * 2);
        let mut rtree_items: Vec<EdgeRTreeItem> = Vec::with_capacity(est_segments);

        let intern_node = |osm_id: i64,
                           wgs84: [f64; 2],
                           map: &mut FastHashMap<i64, u32>,
                           ids: &mut Vec<i64>,
                           wgs_list: &mut Vec<[f64; 2]>,
                           xy_list: &mut Vec<[f64; 2]>|
         -> u32 {
            if let Some(&index) = map.get(&osm_id) {
                return index;
            }
            let index = ids.len() as u32;
            ids.push(osm_id);
            wgs_list.push(wgs84);
            xy_list.push(projection.project(wgs84));
            map.insert(osm_id, index);
            index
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
                .map(|(&node_id, &point)| {
                    intern_node(
                        node_id,
                        point,
                        &mut osm_to_dense,
                        &mut osm_node_ids,
                        &mut coords_wgs84,
                        &mut coords_xy,
                    )
                })
                .collect();

            for pair in dense_nodes.windows(2) {
                let (from_node, to_node) = (pair[0], pair[1]);
                if from_node == to_node {
                    continue;
                }
                let from_xy = coords_xy[from_node as usize];
                let to_xy = coords_xy[to_node as usize];
                let dx = to_xy[0] - from_xy[0];
                let dy = to_xy[1] - from_xy[1];
                let projected_length = (dx * dx + dy * dy).sqrt();
                let true_length =
                    distance_meters(coords_wgs84[from_node as usize], coords_wgs84[to_node as usize]);
                if projected_length < 1e-3 || true_length < 1e-3 {
                    continue;
                }
                let length_f32 = true_length as f32;
                let dir_ux = (dx / projected_length) as f32;
                let dir_uy = (dy / projected_length) as f32;

                rtree_items.push(EdgeRTreeItem {
                    from: from_node,
                    to: to_node,
                    from_xy,
                    to_xy,
                    dir: way.dir,
                    way_idx,
                });

                let make_forward = |cost: f32| GraphEdge {
                    from: from_node,
                    to: to_node,
                    length_m: length_f32,
                    cost_m: cost,
                    dir_ux,
                    dir_uy,
                    way_idx,
                };
                let make_backward = |cost: f32| GraphEdge {
                    from: to_node,
                    to: from_node,
                    length_m: length_f32,
                    cost_m: cost,
                    dir_ux: -dir_ux,
                    dir_uy: -dir_uy,
                    way_idx,
                };

                match way.dir {
                    WayDir::Both => {
                        raw_edges.push(make_forward(length_f32));
                        raw_edges.push(make_backward(length_f32));
                    }
                    WayDir::Forward => {
                        raw_edges.push(make_forward(length_f32));
                        if !rule.respect_oneway {
                            raw_edges.push(make_backward(length_f32));
                        }
                    }
                    WayDir::Backward => {
                        raw_edges.push(make_backward(length_f32));
                        if !rule.respect_oneway {
                            raw_edges.push(make_forward(length_f32));
                        }
                    }
                    WayDir::PreferForward => {
                        raw_edges.push(make_forward(length_f32));
                        raw_edges.push(make_backward(length_f32 * reverse_factor));
                    }
                    WayDir::PreferBackward => {
                        raw_edges.push(make_backward(length_f32));
                        raw_edges.push(make_forward(length_f32 * reverse_factor));
                    }
                }
            }
        }

        let node_count = osm_node_ids.len();
        let mut counts = vec![0u32; node_count];
        let mut in_counts = vec![0u32; node_count];
        #[derive(Clone, Copy, Default)]
        struct NeighborTrack {
            count: u8,
            n0: u32,
            n1: u32,
        }
        impl NeighborTrack {
            #[inline]
            fn add(&mut self, neighbor: u32) {
                match self.count {
                    0 => {
                        self.n0 = neighbor;
                        self.count = 1;
                    }
                    1 => {
                        if self.n0 != neighbor {
                            self.n1 = neighbor;
                            self.count = 2;
                        }
                    }
                    2 if self.n0 != neighbor && self.n1 != neighbor => {
                        self.count = 3;
                    }
                    _ => {}
                }
            }
        }
        let mut neighbor_tracks = vec![NeighborTrack::default(); node_count];
        for edge in &raw_edges {
            counts[edge.from as usize] += 1;
            in_counts[edge.to as usize] += 1;
            neighbor_tracks[edge.from as usize].add(edge.to);
            neighbor_tracks[edge.to as usize].add(edge.from);
        }
        let is_passthrough: Vec<bool> = (0..node_count)
            .map(|i| {
                neighbor_tracks[i].count == 2
                    && ((counts[i] == 2 && in_counts[i] == 2)
                        || (counts[i] == 1 && in_counts[i] == 1))
            })
            .collect();
        let mut adj_offsets = Vec::with_capacity(node_count + 1);
        let mut offset = 0u32;
        adj_offsets.push(0);
        for count in &counts {
            offset += *count;
            adj_offsets.push(offset);
        }
        let mut cursor = adj_offsets[..node_count].to_vec();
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
        for edge in raw_edges {
            let slot = cursor[edge.from as usize] as usize;
            edges[slot] = edge;
            cursor[edge.from as usize] += 1;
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
            is_passthrough,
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

    /// Finds the name of a way connecting consecutive dense nodes `from_node -> to_node`.
    pub fn edge_way_name(&self, from_node: u32, to_node: u32) -> Option<&str> {
        for index in self.outgoing_range(from_node) {
            let edge = &self.edges[index];
            if edge.to == to_node {
                return self.way_names[edge.way_idx as usize].as_deref();
            }
        }
        None
    }

    /// Snaps an arbitrary WGS84 coordinate onto the nearest graph edge within `max_distance_m`.
    pub fn snap_point(&self, point: [f64; 2], max_distance_m: f64) -> Option<WaySnapHit> {
        let point_xy = self.projection.project(point);
        let search_radius = max_distance_m * self.projection.search_radius_factor(point[1]);
        let max_squared = search_radius * search_radius;
        let mut best: Option<WaySnapHit> = None;
        for (item, distance_squared) in self
            .edge_rtree
            .nearest_neighbor_iter_with_distance_2(&point_xy)
            .take(8)
        {
            if distance_squared > max_squared {
                break;
            }
            let (projected_xy, _) =
                project_point_to_segment_xy(point_xy, item.from_xy, item.to_xy);
            let projected_wgs84 = self.projection.unproject(projected_xy);
            let true_distance = distance_meters(point, projected_wgs84);
            if true_distance <= max_distance_m
                && best
                    .as_ref()
                    .is_none_or(|current| true_distance < current.distance_m)
            {
                best = Some(WaySnapHit {
                    point: projected_wgs84,
                    osm_edge: [
                        self.osm_node_ids[item.from as usize],
                        self.osm_node_ids[item.to as usize],
                    ],
                    distance_m: true_distance,
                    way_name: self.way_names[item.way_idx as usize].clone(),
                });
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::BoundingBox;

    fn make_way(
        way_id: i64,
        mode: TransitMode,
        dir: WayDir,
        nodes: &[(i64, [f64; 2])],
    ) -> OsmTrackWay {
        OsmTrackWay {
            way_id,
            mode,
            dir,
            name: Some(format!("Way {way_id}")),
            track_ref: None,
            node_ids: nodes.iter().map(|(id, _)| *id).collect(),
            coords: nodes.iter().map(|(_, coord)| *coord).collect(),
        }
    }

    #[test]
    fn viterbi_hmm_picks_coherent_parallel_corridor_and_splits_gaps_cleanly() {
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
        let projection = LocalProjection::from_bounding_box(BoundingBox {
            min_lng: 20.99,
            min_lat: 52.19,
            max_lng: 21.01,
            max_lat: 52.21,
        });
        let config = MatchConfig::default();
        let graph = TrackGraph::build(TransitMode::Tram, &ways, projection, &config);
        let mut workspace = SearchWorkspace::new();

        let shape = vec![
            [21.00002, 52.2000],
            [21.00002, 52.2010],
            [21.00002, 52.2020],
            [21.00002, 52.2060],
            [21.00002, 52.2070],
            [21.00002, 52.2080],
        ];
        let matched = match_shape(&graph, TransitMode::Tram, &shape, &config, &mut workspace);
        assert_eq!(matched.route_gaps, 1);
        assert_eq!(matched.chains.len(), 2);
        for chain in &matched.chains {
            let osm_chain: Vec<i64> = chain
                .iter()
                .map(|&node| graph.osm_node_ids[node as usize])
                .collect();
            assert!(!(osm_chain.contains(&3) && osm_chain.contains(&10)));
        }
    }

    #[test]
    fn long_single_osm_edge_over_500m_matches_without_false_gap() {
        let ways = vec![make_way(
            99,
            TransitMode::Bus,
            WayDir::Forward,
            &[(1, [21.0000, 52.2000]), (2, [21.0000, 52.2082])],
        )];
        let projection = LocalProjection::from_center([21.0000, 52.2040]);
        let config = MatchConfig::default();
        let graph = TrackGraph::build(TransitMode::Bus, &ways, projection, &config);
        let mut workspace = SearchWorkspace::new();

        let shape: Vec<[f64; 2]> = (0..=10)
            .map(|step| [21.00002, 52.2000 + (step as f64) * 0.00082])
            .collect();
        let matched = match_shape(&graph, TransitMode::Bus, &shape, &config, &mut workspace);
        assert_eq!(matched.route_gaps, 0);
        assert_eq!(matched.chains.len(), 1);
        let osm_chain: Vec<i64> = matched.chains[0]
            .iter()
            .map(|&node| graph.osm_node_ids[node as usize])
            .collect();
        assert_eq!(osm_chain, vec![1, 2]);
    }

    #[test]
    fn rail_sharp_switchback_turn_is_forbidden_by_edge_based_dijkstra() {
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
        let projection = LocalProjection::from_center([21.0, 52.2]);
        let config = MatchConfig::default();
        let graph = TrackGraph::build(TransitMode::Rail, &ways, projection, &config);
        let mut workspace = SearchWorkspace::new();

        let node_1 = graph.osm_node_ids.iter().position(|&id| id == 1).unwrap() as u32;
        let node_3 = graph.osm_node_ids.iter().position(|&id| id == 3).unwrap() as u32;
        let result = workspace.shortest_path_nodes(
            &graph,
            node_1,
            None,
            node_3,
            1000.0,
            config.modes.get(TransitMode::Rail),
            &config.routing,
        );
        assert!(result.is_none());
    }
}
