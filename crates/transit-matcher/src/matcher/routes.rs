use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use rayon::prelude::*;
use transit_registry::routes::{GtfsRouteRef, RouteRecord};
use transit_registry::{FeedId, SegmentId, TransitMode, TransitRegistryBuilder};

use crate::config::{FeedProfile, MatchConfig, ModeSnapRule};
use crate::fast_hash::FastHashMap;
use crate::geo::{smooth_path_bezier_points, subsample_shape};
use crate::gtfs::{GtfsData, GtfsRoutePattern};
use crate::osm::OsmData;

use super::graph::{MatchedShape, SearchWorkspace, TrackGraph, match_shape};

/// Zero-allocation 12-byte stack-inline neighbor counter for junction detection (`count != 2`).
#[derive(Debug, Clone, Copy, Default)]
struct NodeNeighbors {
    count: u8,
    first: u32,
    second: u32,
}

impl NodeNeighbors {
    fn insert(&mut self, neighbor: u32) {
        match self.count {
            0 => {
                self.first = neighbor;
                self.count = 1;
            }
            1 => {
                if self.first != neighbor {
                    self.second = neighbor;
                    self.count = 2;
                }
            }
            2 if self.first != neighbor && self.second != neighbor => {
                self.count = 3;
            }
            _ => {}
        }
    }

    fn is_junction(&self) -> bool {
        self.count != 2
    }
}

/// Deferred canonical route waiting for final stop consolidation in [`super::MatchSession::finish`].
#[derive(Debug, Clone)]
pub struct PendingRoute {
    pub feed_id: FeedId,
    pub feed_name: String,
    pub feed_priority: u8,
    pub mode: TransitMode,
    pub display_name: String,
    pub headsign: String,
    pub osm_names: Vec<String>,
    pub snap_failures: usize,
    pub route_gaps: usize,
    pub gtfs_ref: GtfsRouteRef,
    pub segments: Vec<SegmentId>,
}

#[derive(Debug, Clone, Default)]
pub struct RouteMatchSummary {
    pub matched_patterns: usize,
    pub failed_patterns: usize,
    pub unique_shapes_matched: usize,
    pub total_snap_failures: usize,
    pub total_route_gaps: usize,
}

/// Builds a dense CSR [`TrackGraph`] for every [`TransitMode`] present in `osm.mode_ways`.
pub fn build_mode_graphs(osm: &OsmData, config: &MatchConfig) -> FastHashMap<TransitMode, TrackGraph> {
    let entries: Vec<(TransitMode, &Vec<crate::osm::OsmTrackWay>)> = osm
        .mode_ways
        .iter()
        .filter(|(_, ways)| !ways.is_empty())
        .map(|(&mode, ways)| (mode, ways))
        .collect();

    entries
        .into_par_iter()
        .map(|(mode, ways)| (mode, TrackGraph::build(mode, ways, osm.projection, config)))
        .collect()
}

/// Resolves the [`TrackGraph`] for `mode`, mapping `Trolleybus -> Bus` and `CableTram -> Tram`
/// when no mode-specific track graph was built.
pub fn graph_for_mode(
    graphs: &FastHashMap<TransitMode, TrackGraph>,
    mode: TransitMode,
) -> Option<&TrackGraph> {
    if let Some(g) = graphs.get(&mode) {
        return Some(g);
    }
    match mode {
        TransitMode::Trolleybus => graphs.get(&TransitMode::Bus),
        TransitMode::CableTram => graphs.get(&TransitMode::Tram),
        _ => None,
    }
}

/// Deterministic negative synthetic OSM node ID for raw GTFS passthrough junctions (`Ferry`, `AerialLift`)
/// so they never collide with positive OpenStreetMap node IDs.
fn synthetic_gtfs_node_id(mode: TransitMode, pt: [f64; 2]) -> i64 {
    let mut hasher = crate::fast_hash::FxHasher::default();
    mode.as_str().hash(&mut hasher);
    ((pt[0] * 1e6).round() as i64).hash(&mut hasher);
    ((pt[1] * 1e6).round() as i64).hash(&mut hasher);
    let raw = (hasher.finish() & 0x7FFF_FFFF_FFFF_FFFF) as i64;
    -(raw.max(1))
}

/// Deterministic negative synthetic chain fingerprint over ALL points of a raw GTFS polyline
/// so distinct routes sharing the same endpoints (or loop ferries from the same harbor) never collide.
fn synthetic_gtfs_shape_id(mode: TransitMode, pts: &[[f64; 2]]) -> i64 {
    let mut hasher = crate::fast_hash::FxHasher::default();
    b"raw_shape".hash(&mut hasher);
    mode.as_str().hash(&mut hasher);
    pts.len().hash(&mut hasher);
    for pt in pts {
        ((pt[0] * 1e6).round() as i64).hash(&mut hasher);
        ((pt[1] * 1e6).round() as i64).hash(&mut hasher);
    }
    let raw = (hasher.finish() & 0x7FFF_FFFF_FFFF_FFFF) as i64;
    -(raw.max(1))
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ShapeDedupKey {
    feed_idx: usize,
    mode: TransitMode,
    points_q6: Vec<(i32, i32)>,
}

fn quantize_points(pts: &[[f64; 2]]) -> Vec<(i32, i32)> {
    pts.iter()
        .map(|pt| ((pt[0] * 1e6).round() as i32, (pt[1] * 1e6).round() as i32))
        .collect()
}

struct UniqueShapeJob<'a> {
    feed_index: usize,
    mode: TransitMode,
    points: &'a [[f64; 2]],
}

struct GraphJunctions {
    neighbors: Vec<NodeNeighbors>,
    is_endpoint: Vec<bool>,
}

type GraphJunctionMap = FastHashMap<TransitMode, GraphJunctions>;

fn deduplicate_shape_jobs<'a>(
    feeds: &'a [(FeedId, &FeedProfile, &'a GtfsData)],
    graphs: &FastHashMap<TransitMode, TrackGraph>,
) -> (Vec<UniqueShapeJob<'a>>, Vec<Vec<Option<usize>>>) {
    let mut unique_jobs: Vec<UniqueShapeJob<'a>> = Vec::new();
    let mut dedup_map: HashMap<ShapeDedupKey, usize> = HashMap::new();
    let mut pattern_job_indices: Vec<Vec<Option<usize>>> = Vec::with_capacity(feeds.len());

    for (feed_index, &(_, _profile, gtfs)) in feeds.iter().enumerate() {
        let mut feed_pattern_jobs = Vec::with_capacity(gtfs.patterns.len());
        for pattern in &gtfs.patterns {
            if pattern.force_raw_gtfs_shape || graph_for_mode(graphs, pattern.mode).is_none() {
                feed_pattern_jobs.push(None);
                continue;
            }
            let key = ShapeDedupKey {
                feed_idx: feed_index,
                mode: pattern.mode,
                points_q6: quantize_points(&pattern.points),
            };
            let job_index = *dedup_map.entry(key).or_insert_with(|| {
                let id = unique_jobs.len();
                unique_jobs.push(UniqueShapeJob {
                    feed_index,
                    mode: pattern.mode,
                    points: &pattern.points,
                });
                id
            });
            feed_pattern_jobs.push(Some(job_index));
        }
        pattern_job_indices.push(feed_pattern_jobs);
    }

    (unique_jobs, pattern_job_indices)
}

fn detect_graph_junctions(
    graphs: &FastHashMap<TransitMode, TrackGraph>,
    unique_jobs: &[UniqueShapeJob<'_>],
    matched_jobs: &[MatchedShape],
) -> GraphJunctionMap {
    let mut graph_junctions: GraphJunctionMap = FastHashMap::default();
    for (&graph_mode, graph) in graphs {
        graph_junctions.insert(
            graph_mode,
            GraphJunctions {
                neighbors: vec![NodeNeighbors::default(); graph.node_count()],
                is_endpoint: vec![false; graph.node_count()],
            },
        );
    }

    for (job, matched) in unique_jobs.iter().zip(matched_jobs) {
        let Some(graph) = graph_for_mode(graphs, job.mode) else {
            continue;
        };
        let Some(junctions) = graph_junctions.get_mut(&graph.mode) else {
            continue;
        };
        for chain in &matched.chains {
            if chain.len() < 2 {
                continue;
            }
            junctions.is_endpoint[chain[0] as usize] = true;
            junctions.is_endpoint[*chain.last().unwrap() as usize] = true;
            for pair in chain.windows(2) {
                let (from_node, to_node) = (pair[0], pair[1]);
                junctions.neighbors[from_node as usize].insert(to_node);
                junctions.neighbors[to_node as usize].insert(from_node);
            }
        }
    }

    graph_junctions
}

fn collect_edge_way_names(graph: &TrackGraph, nodes: &[u32], out_names: &mut Vec<String>) {
    for pair in nodes.windows(2) {
        if let Some(way_name) = graph.edge_way_name(pair[0], pair[1])
            && !out_names.iter().any(|existing| existing == way_name)
        {
            out_names.push(way_name.to_string());
        }
    }
}

fn materialize_matched_segments(
    mode: TransitMode,
    rule: &ModeSnapRule,
    matched: &MatchedShape,
    graph: &TrackGraph,
    junctions: &GraphJunctions,
    segment_way_names_cache: &mut FastHashMap<SegmentId, Vec<String>>,
    builder: &mut TransitRegistryBuilder,
) -> (Vec<SegmentId>, Vec<String>) {
    let mut segment_ids: Vec<SegmentId> = Vec::new();
    let mut osm_names: Vec<String> = Vec::new();

    for chain in &matched.chains {
        if chain.len() < 2 {
            continue;
        }
        let mut segment_start = 0usize;
        for index in 1..chain.len() {
            let node = chain[index];
            let split_here = index == chain.len() - 1
                || junctions.is_endpoint[node as usize]
                || junctions.neighbors[node as usize].is_junction();
            if !split_here {
                continue;
            }
            let sub_chain = &chain[segment_start..=index];
            if sub_chain.len() >= 2 {
                let osm_chain: Vec<i64> = sub_chain
                    .iter()
                    .map(|&node_id| graph.osm_node_ids[node_id as usize])
                    .collect();
                let segment_id = if let Some(existing) =
                    builder.routes.segment_by_chain(mode, &osm_chain)
                {
                    if let Some(cached_names) = segment_way_names_cache.get(&existing) {
                        for way_name in cached_names {
                            if !osm_names.contains(way_name) {
                                osm_names.push(way_name.clone());
                            }
                        }
                    } else {
                        collect_edge_way_names(graph, sub_chain, &mut osm_names);
                    }
                    existing
                } else {
                    let first_node = sub_chain[0];
                    let last_node = *sub_chain.last().unwrap();
                    let from_junction = builder.routes.get_or_insert_junction(
                        graph.osm_node_ids[first_node as usize],
                        graph.coords_wgs84[first_node as usize],
                    );
                    let to_junction = builder.routes.get_or_insert_junction(
                        graph.osm_node_ids[last_node as usize],
                        graph.coords_wgs84[last_node as usize],
                    );
                    let raw_coords: Vec<[f64; 2]> = sub_chain
                        .iter()
                        .map(|&node_id| graph.coords_wgs84[node_id as usize])
                        .collect();
                    let bezier = smooth_path_bezier_points(
                        &raw_coords,
                        rule.bezier_max_offset_m,
                        rule.bezier_max_leg_m,
                    );
                    let mut segment_way_names = Vec::new();
                    collect_edge_way_names(graph, sub_chain, &mut segment_way_names);
                    for way_name in &segment_way_names {
                        if !osm_names.contains(way_name) {
                            osm_names.push(way_name.clone());
                        }
                    }
                    let id = builder.routes.insert_segment(
                        mode,
                        from_junction,
                        to_junction,
                        osm_chain,
                        bezier,
                        segment_way_names.clone(),
                    );
                    segment_way_names_cache.insert(id, segment_way_names);
                    id
                };
                if segment_ids.last() != Some(&segment_id) {
                    segment_ids.push(segment_id);
                }
            }
            segment_start = index;
        }
    }

    (segment_ids, osm_names)
}

fn build_raw_gtfs_fallback_segment(
    pattern: &GtfsRoutePattern,
    config: &MatchConfig,
    rule: &ModeSnapRule,
    builder: &mut TransitRegistryBuilder,
) -> Option<SegmentId> {
    if !(pattern.force_raw_gtfs_shape || rule.allow_raw_gtfs_shape_fallback)
        || pattern.points.len() < 2
    {
        return None;
    }

    let subsampled = subsample_shape(&pattern.points, config.sample_step_m);
    let bezier = smooth_path_bezier_points(
        &subsampled,
        rule.bezier_max_offset_m,
        rule.bezier_max_leg_m,
    );
    if bezier.len() < 2 {
        return None;
    }

    let start_point = bezier[0];
    let end_point = *bezier.last().unwrap();
    let start_id = synthetic_gtfs_node_id(pattern.mode, start_point);
    let shape_mid_id = synthetic_gtfs_shape_id(pattern.mode, &bezier);
    let end_id = synthetic_gtfs_node_id(pattern.mode, end_point);
    let synthetic_chain = vec![start_id, shape_mid_id, end_id];

    let segment_id =
        if let Some(existing) = builder.routes.segment_by_chain(pattern.mode, &synthetic_chain) {
            existing
        } else {
            let from_junction = builder
                .routes
                .get_or_insert_junction(start_id, start_point);
            let to_junction = builder.routes.get_or_insert_junction(end_id, end_point);
            builder.routes.insert_segment(
                pattern.mode,
                from_junction,
                to_junction,
                synthetic_chain,
                bezier,
                Vec::new(),
            )
        };

    Some(segment_id)
}

/// Map-matches all route patterns across a region's feeds using shape deduplication, parallel
/// Viterbi HMM matching, inline `NodeNeighbors` junction splitting, and raw-shape passthrough
/// for modes like `Ferry` / `AerialLift`.
pub fn match_region_routes(
    feeds: &[(FeedId, &FeedProfile, &GtfsData)],
    graphs: &FastHashMap<TransitMode, TrackGraph>,
    builder: &mut TransitRegistryBuilder,
) -> (Vec<PendingRoute>, RouteMatchSummary) {
    let mut summary = RouteMatchSummary::default();
    let mut pending_routes: Vec<PendingRoute> = Vec::new();

    let (unique_jobs, pattern_job_indices) = deduplicate_shape_jobs(feeds, graphs);
    summary.unique_shapes_matched = unique_jobs.len();

    let mut job_order: Vec<usize> = (0..unique_jobs.len()).collect();
    job_order.sort_unstable_by(|&a, &b| {
        unique_jobs[b]
            .points
            .len()
            .cmp(&unique_jobs[a].points.len())
            .then_with(|| a.cmp(&b))
    });

    let matched_unordered: Vec<(usize, MatchedShape)> = job_order
        .par_iter()
        .map_init(SearchWorkspace::new, |workspace, &job_idx| {
            let job = &unique_jobs[job_idx];
            let Some(graph) = graph_for_mode(graphs, job.mode) else {
                return (job_idx, MatchedShape::default());
            };
            let config = &feeds[job.feed_index].1.config;
            (job_idx, match_shape(graph, job.mode, job.points, config, workspace))
        })
        .collect();
    let mut matched_jobs: Vec<MatchedShape> = vec![MatchedShape::default(); unique_jobs.len()];
    for (job_idx, matched) in matched_unordered {
        matched_jobs[job_idx] = matched;
    }

    let graph_junctions = detect_graph_junctions(graphs, &unique_jobs, &matched_jobs);
    let mut segment_way_names_cache: FastHashMap<SegmentId, Vec<String>> = FastHashMap::default();

    for (feed_index, &(feed_id, profile, gtfs)) in feeds.iter().enumerate() {
        for (pattern_index, pattern) in gtfs.patterns.iter().enumerate() {
            let rule = profile.config.modes.get(pattern.mode);
            let display_name = if !pattern.route_short_name.is_empty() {
                pattern.route_short_name.clone()
            } else if !pattern.route_long_name.is_empty() {
                pattern.route_long_name.clone()
            } else {
                pattern.route_id.clone()
            };

            let mut segment_ids: Vec<SegmentId> = Vec::new();
            let mut osm_names: Vec<String> = Vec::new();
            let mut snap_failures = 0usize;
            let mut route_gaps = 0usize;

            if let Some(job_index) = pattern_job_indices[feed_index][pattern_index] {
                let matched = &matched_jobs[job_index];
                snap_failures = matched.snap_failures;
                route_gaps = matched.route_gaps;
                if let Some(graph) = graph_for_mode(graphs, pattern.mode) {
                    let junctions = &graph_junctions[&graph.mode];
                    (segment_ids, osm_names) = materialize_matched_segments(
                        pattern.mode,
                        rule,
                        matched,
                        graph,
                        junctions,
                        &mut segment_way_names_cache,
                        builder,
                    );
                }
            }

            if segment_ids.is_empty()
                && let Some(fallback_segment) =
                    build_raw_gtfs_fallback_segment(pattern, &profile.config, rule, builder)
            {
                segment_ids.push(fallback_segment);
            }

            summary.total_snap_failures += snap_failures;
            summary.total_route_gaps += route_gaps;

            if segment_ids.is_empty() {
                summary.failed_patterns += 1;
                continue;
            }
            summary.matched_patterns += 1;

            pending_routes.push(PendingRoute {
                feed_id,
                feed_name: profile.id.clone(),
                feed_priority: profile.priority,
                mode: pattern.mode,
                display_name,
                headsign: pattern.headsign.clone(),
                osm_names,
                snap_failures,
                route_gaps,
                gtfs_ref: GtfsRouteRef {
                    feed: feed_id,
                    gtfs_route_id: pattern.route_id.clone(),
                    gtfs_shape_id: pattern.shape_id.clone(),
                    route_short_name: pattern.route_short_name.clone(),
                    headsign: pattern.headsign.clone(),
                    ordered_gtfs_stop_ids: pattern.ordered_stop_ids.clone(),
                },
                segments: segment_ids,
            });
        }
    }

    (pending_routes, summary)
}

/// Commits all deferred [`PendingRoute`]s into `builder.routes` in deterministic priority order
/// once canonical stops are finalized, resolving each route's stops by `(feed_id, stop_id, mode)`.
pub fn commit_pending_routes(
    mut pending_routes: Vec<PendingRoute>,
    stop_lookup: &FastHashMap<(FeedId, String, TransitMode), transit_registry::CanonicalStopId>,
    builder: &mut TransitRegistryBuilder,
) {
    pending_routes.sort_by(|a, b| {
        a.feed_priority
            .cmp(&b.feed_priority)
            .then_with(|| a.feed_name.cmp(&b.feed_name))
            .then_with(|| a.gtfs_ref.gtfs_route_id.cmp(&b.gtfs_ref.gtfs_route_id))
            .then_with(|| a.gtfs_ref.gtfs_shape_id.cmp(&b.gtfs_ref.gtfs_shape_id))
            .then_with(|| a.mode.cmp(&b.mode))
    });

    for route in pending_routes {
        let mut stops = Vec::with_capacity(route.gtfs_ref.ordered_gtfs_stop_ids.len());
        for gtfs_stop_id in &route.gtfs_ref.ordered_gtfs_stop_ids {
            let resolved = stop_lookup
                .get(&(route.feed_id, gtfs_stop_id.clone(), route.mode))
                .copied()
                .or_else(|| builder.stops.id_by_gtfs(route.feed_id, gtfs_stop_id));
            if let Some(cid) = resolved
                && !stops.contains(&cid)
            {
                stops.push(cid);
            }
        }
        let record = RouteRecord {
            id: transit_registry::RouteId(0),
            mode: route.mode,
            display_name: route.display_name,
            headsign: route.headsign,
            osm_names: route.osm_names,
            snap_failures: route.snap_failures,
            route_gaps: route.route_gaps,
        };
        builder
            .routes
            .upsert_route(record, route.gtfs_ref, route.segments, stops);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_node_neighbors_detects_degree_two_vs_junction() {
        let mut nn = NodeNeighbors::default();
        assert!(nn.is_junction()); // degree 0
        nn.insert(10);
        assert!(nn.is_junction()); // degree 1 (endpoint)
        nn.insert(10); // duplicate must not bump count!
        assert!(nn.is_junction());
        nn.insert(20);
        assert!(!nn.is_junction()); // degree 2 (passthrough)
        nn.insert(20); // duplicate
        assert!(!nn.is_junction());
        nn.insert(30);
        assert!(nn.is_junction()); // degree >= 3 (branch/merge junction)
        assert_eq!(std::mem::size_of::<NodeNeighbors>(), 12);
    }
}
