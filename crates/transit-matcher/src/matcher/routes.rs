use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use rayon::prelude::*;
use transit_registry::routes::{GtfsRouteRef, RouteRecord};
use transit_registry::{FeedId, SegmentId, TransitMode, TransitRegistryBuilder};

use crate::config::{FeedProfile, MatchConfig};
use crate::fast_hash::FastHashMap;
use crate::geo::{smooth_path_bezier_points, subsample_shape};
use crate::gtfs::GtfsData;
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
    #[inline]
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

    #[inline]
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

    // 1. Deduplicate shapes across patterns that need OSM map-matching.
    struct UniqueShapeJob<'a> {
        feed_idx: usize,
        mode: TransitMode,
        points: &'a [[f64; 2]],
    }

    let mut unique_jobs: Vec<UniqueShapeJob<'_>> = Vec::new();
    let mut dedup_map: HashMap<ShapeDedupKey, usize> = HashMap::new();
    let mut pattern_job_idx: Vec<Vec<Option<usize>>> = Vec::with_capacity(feeds.len());

    for (feed_idx, &(_, _profile, gtfs)) in feeds.iter().enumerate() {
        let mut pat_map = Vec::with_capacity(gtfs.patterns.len());
        for pat in &gtfs.patterns {
            if pat.force_raw_gtfs_shape || graph_for_mode(graphs, pat.mode).is_none() {
                pat_map.push(None);
                continue;
            }
            let key = ShapeDedupKey {
                feed_idx,
                mode: pat.mode,
                points_q6: quantize_points(&pat.points),
            };
            let job_idx = *dedup_map.entry(key).or_insert_with(|| {
                let id = unique_jobs.len();
                unique_jobs.push(UniqueShapeJob {
                    feed_idx,
                    mode: pat.mode,
                    points: &pat.points,
                });
                id
            });
            pat_map.push(Some(job_idx));
        }
        pattern_job_idx.push(pat_map);
    }

    summary.unique_shapes_matched = unique_jobs.len();

    // 2. Match every unique shape once in parallel using thread-local SearchWorkspaces.
    let matched_jobs: Vec<MatchedShape> = unique_jobs
        .par_iter()
        .map_init(SearchWorkspace::new, |ws, job| {
            let Some(graph) = graph_for_mode(graphs, job.mode) else {
                return MatchedShape::default();
            };
            let config = &feeds[job.feed_idx].1.config;
            match_shape(graph, job.mode, job.points, config, ws)
        })
        .collect();

    // 3. Zero-alloc inline `NodeNeighbors` junction detection per backing graph mode!
    let mut graph_junctions: FastHashMap<TransitMode, (Vec<NodeNeighbors>, Vec<bool>)> =
        FastHashMap::default();
    for (&g_mode, graph) in graphs {
        graph_junctions.insert(
            g_mode,
            (
                vec![NodeNeighbors::default(); graph.node_count()],
                vec![false; graph.node_count()],
            ),
        );
    }

    for (job, matched) in unique_jobs.iter().zip(&matched_jobs) {
        let Some(graph) = graph_for_mode(graphs, job.mode) else {
            continue;
        };
        let Some((neighbors, is_endpoint)) = graph_junctions.get_mut(&graph.mode) else {
            continue;
        };
        for chain in &matched.chains {
            if chain.len() < 2 {
                continue;
            }
            is_endpoint[chain[0] as usize] = true;
            is_endpoint[*chain.last().unwrap() as usize] = true;
            for pair in chain.windows(2) {
                let (u, v) = (pair[0], pair[1]);
                neighbors[u as usize].insert(v);
                neighbors[v as usize].insert(u);
            }
        }
    }

    // Cache way names per inserted SegmentId so routes reusing an existing segment
    // STILL receive complete `osm_names`!
    let mut segment_way_names_cache: FastHashMap<SegmentId, Vec<String>> = FastHashMap::default();

    // 4. Materialize deduplicated TrackSegments and PendingRoutes.
    for (feed_idx, &(feed_id, profile, gtfs)) in feeds.iter().enumerate() {
        for (pat_idx, pat) in gtfs.patterns.iter().enumerate() {
            let rule = profile.config.modes.get(pat.mode);
            let display_name = if !pat.route_short_name.is_empty() {
                pat.route_short_name.clone()
            } else if !pat.route_long_name.is_empty() {
                pat.route_long_name.clone()
            } else {
                pat.route_id.clone()
            };

            let mut segment_ids: Vec<SegmentId> = Vec::new();
            let mut osm_names: Vec<String> = Vec::new();
            let mut snap_failures = 0usize;
            let mut route_gaps = 0usize;

            if let Some(job_idx) = pattern_job_idx[feed_idx][pat_idx] {
                let matched = &matched_jobs[job_idx];
                snap_failures = matched.snap_failures;
                route_gaps = matched.route_gaps;
                if let Some(graph) = graph_for_mode(graphs, pat.mode) {
                    let (neighbors, is_endpoint) = &graph_junctions[&graph.mode];

                    for chain in &matched.chains {
                        if chain.len() < 2 {
                            continue;
                        }
                        let mut seg_start = 0usize;
                        for i in 1..chain.len() {
                            let node = chain[i];
                            let split_here = i == chain.len() - 1
                                || is_endpoint[node as usize]
                                || neighbors[node as usize].is_junction();
                            if !split_here {
                                continue;
                            }
                            let sub = &chain[seg_start..=i];
                            if sub.len() >= 2 {
                                let osm_chain: Vec<i64> = sub
                                    .iter()
                                    .map(|&u| graph.osm_node_ids[u as usize])
                                    .collect();
                                let seg_id = if let Some(existing) =
                                    builder.routes.segment_by_chain(pat.mode, &osm_chain)
                                {
                                    if let Some(cached) = segment_way_names_cache.get(&existing) {
                                        for wn in cached {
                                            if !osm_names.contains(wn) {
                                                osm_names.push(wn.clone());
                                            }
                                        }
                                    } else {
                                        for pair in sub.windows(2) {
                                            if let Some(wn) = graph.edge_way_name(pair[0], pair[1])
                                                && !osm_names.iter().any(|s| s == wn)
                                            {
                                                osm_names.push(wn.to_string());
                                            }
                                        }
                                    }
                                    existing
                                } else {
                                    let first_u = sub[0];
                                    let last_u = *sub.last().unwrap();
                                    let from_j = builder.routes.get_or_insert_junction(
                                        graph.osm_node_ids[first_u as usize],
                                        graph.coords_wgs84[first_u as usize],
                                    );
                                    let to_j = builder.routes.get_or_insert_junction(
                                        graph.osm_node_ids[last_u as usize],
                                        graph.coords_wgs84[last_u as usize],
                                    );
                                    let raw_coords: Vec<[f64; 2]> = sub
                                        .iter()
                                        .map(|&u| graph.coords_wgs84[u as usize])
                                        .collect();
                                    let bezier = smooth_path_bezier_points(
                                        &raw_coords,
                                        rule.bezier_max_offset_m,
                                        rule.bezier_max_leg_m,
                                    );
                                    let mut seg_way_names = Vec::new();
                                    for pair in sub.windows(2) {
                                        if let Some(wn) = graph.edge_way_name(pair[0], pair[1])
                                            && !seg_way_names.iter().any(|s: &String| s == wn)
                                        {
                                            seg_way_names.push(wn.to_string());
                                        }
                                    }
                                    for wn in &seg_way_names {
                                        if !osm_names.contains(wn) {
                                            osm_names.push(wn.clone());
                                        }
                                    }
                                    let id = builder.routes.insert_segment(
                                        pat.mode,
                                        from_j,
                                        to_j,
                                        osm_chain,
                                        bezier,
                                        seg_way_names.clone(),
                                    );
                                    segment_way_names_cache.insert(id, seg_way_names);
                                    id
                                };
                                if segment_ids.last() != Some(&seg_id) {
                                    segment_ids.push(seg_id);
                                }
                            }
                            seg_start = i;
                        }
                    }
                }
            }

            // Ferry / AerialLift / explicit raw-shape override / fallback when no OSM track matched!
            if segment_ids.is_empty()
                && (pat.force_raw_gtfs_shape || rule.allow_raw_gtfs_shape_fallback)
                && pat.points.len() >= 2
            {
                let subsampled = subsample_shape(&pat.points, profile.config.sample_step_m);
                let bezier = smooth_path_bezier_points(
                    &subsampled,
                    rule.bezier_max_offset_m,
                    rule.bezier_max_leg_m,
                );
                if bezier.len() >= 2 {
                    let start_pt = bezier[0];
                    let end_pt = *bezier.last().unwrap();
                    let start_id = synthetic_gtfs_node_id(pat.mode, start_pt);
                    let shape_mid_id = synthetic_gtfs_shape_id(pat.mode, &bezier);
                    let end_id = synthetic_gtfs_node_id(pat.mode, end_pt);
                    let synthetic_chain = vec![start_id, shape_mid_id, end_id];
                    let seg_id = if let Some(existing) =
                        builder.routes.segment_by_chain(pat.mode, &synthetic_chain)
                    {
                        existing
                    } else {
                        let from_j = builder.routes.get_or_insert_junction(start_id, start_pt);
                        let to_j = builder.routes.get_or_insert_junction(end_id, end_pt);
                        builder.routes.insert_segment(
                            pat.mode,
                            from_j,
                            to_j,
                            synthetic_chain,
                            bezier,
                            Vec::new(),
                        )
                    };
                    segment_ids.push(seg_id);
                }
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
                mode: pat.mode,
                display_name,
                headsign: pat.headsign.clone(),
                osm_names,
                snap_failures,
                route_gaps,
                gtfs_ref: GtfsRouteRef {
                    feed: feed_id,
                    gtfs_route_id: pat.route_id.clone(),
                    gtfs_shape_id: pat.shape_id.clone(),
                    route_short_name: pat.route_short_name.clone(),
                    headsign: pat.headsign.clone(),
                    ordered_gtfs_stop_ids: pat.ordered_stop_ids.clone(),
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
