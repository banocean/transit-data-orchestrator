pub mod graph;
pub mod routes;
pub mod stops_merge;
pub mod stops_resolve;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use transit_registry::platforms::PlatformRecord;
use transit_registry::{FeedId, OsmId, PlatformId, StationId, TransitMode, TransitRegistryBuilder};

use crate::config::{CrossFeedRules, FeedProfile, MatchConfig, NamePolicy};
use crate::fast_hash::{FastHashMap, FastHashSet};
use crate::gtfs::GtfsData;
use crate::osm::OsmData;

use routes::{PendingRoute, build_mode_graphs, commit_pending_routes, match_region_routes};
use stops_merge::{FeedMergeRules, PendingStop, consolidate_and_link_stops};
use stops_resolve::resolve_feed_stops_parallel;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FeedIngestMetrics {
    pub feed_id: String,
    pub routes_matched: usize,
    pub routes_failed: usize,
    pub stops_resolved: usize,
    pub stops_failed: usize,
    pub placement_counts: BTreeMap<String, usize>,
    pub snap_distance_p50_m: f64,
    pub snap_distance_p95_m: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RegionIngestMetrics {
    pub matched_patterns: usize,
    pub failed_patterns: usize,
    pub unique_shapes_matched: usize,
    pub resolved_stops: usize,
    pub failed_stops: usize,
    pub total_snap_failures: usize,
    pub total_route_gaps: usize,
    pub feed_metrics: Vec<FeedIngestMetrics>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MatchSessionStats {
    pub matched_patterns: usize,
    pub failed_routes: usize,
    pub resolved_stops: usize,
    pub failed_stops: usize,
    pub total_snap_failures: usize,
    pub total_route_gaps: usize,
}

/// Multi-region map-matching session that processes each region's OSM network independently
/// (dropping OSM memory immediately after ingestion) and consolidates stops & routes
/// deterministically in [`MatchSession::finish`].
#[derive(Default)]
pub struct MatchSession {
    pending_stops: Vec<PendingStop>,
    pending_routes: Vec<PendingRoute>,
    feed_merge_rules: Vec<FeedMergeRules>,
    seen_buildings: FastHashSet<i64>,
    seen_passages: FastHashSet<i64>,
    seen_exits: FastHashSet<i64>,
    seen_station_tracks: FastHashSet<(TransitMode, i64)>,
    stats: MatchSessionStats,
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

impl MatchSession {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a region's OSM stations, buildings, passages, exits, platforms, and tracks into
    /// `builder` (deduplicating across overlapping regions), returning
    /// `(osm_id -> PlatformId, normalized_station_name -> StationId)`.
    fn ingest_osm_anatomy(
        &mut self,
        osm: &OsmData,
        station_names: &NamePolicy,
        builder: &mut TransitRegistryBuilder,
    ) -> (FastHashMap<OsmId, PlatformId>, FastHashMap<String, StationId>) {
        let mut platform_map: FastHashMap<OsmId, PlatformId> = FastHashMap::default();
        let mut station_map: FastHashMap<String, StationId> = FastHashMap::default();

        // 1. Stations from station nodes
        for st in &osm.station_nodes {
            let norm = station_names.normalize_station_name(&st.name);
            let sid = builder.stations.get_or_create(&st.name, &norm, st.point);
            if !norm.is_empty() {
                station_map.entry(norm).or_insert(sid);
            }
        }

        // 2. Buildings (deduplicated across overlapping regions!)
        for bldg in &osm.buildings {
            if !self.seen_buildings.insert(bldg.osm_id) {
                continue;
            }
            let idx = builder.stations.buildings.len();
            let center = crate::geo::shape_center(&bldg.geometry);
            let sid = bldg.name.as_deref().map(|name| {
                let norm = station_names.normalize_station_name(name);
                let id = builder.stations.get_or_create(name, &norm, center);
                if !norm.is_empty() {
                    station_map.entry(norm).or_insert(id);
                }
                id
            });
            builder.stations.buildings.push(bldg.clone());
            if let Some(id) = sid {
                builder.stations.link_building(id, idx);
            }
        }

        // 3. Platforms (deduplicated by typed OsmId across overlapping regions!)
        for plat in &osm.platforms {
            let station_id = plat.station_name.as_deref().map(|sname| {
                let norm = station_names.normalize_station_name(sname);
                let sid = builder.stations.get_or_create(sname, &norm, plat.center);
                if !norm.is_empty() {
                    station_map.entry(norm).or_insert(sid);
                }
                sid
            });

            let pid = if let Some(existing) = builder.platforms.id_by_osm_id(plat.osm_id) {
                if let Some(sid) = station_id {
                    builder.platforms.link_station(existing, sid);
                    builder.stations.link_platform(sid, existing);
                }
                existing
            } else {
                let (raw_id, from_relation) = match plat.osm_id {
                    OsmId::Way(id) => (id, false),
                    OsmId::Relation(id) => (id, true),
                    OsmId::Node(id) => (id, false),
                };
                let id = builder.platforms.insert(PlatformRecord {
                    id: PlatformId(0),
                    osm_id: raw_id,
                    from_relation,
                    geometry: plat.geometry.clone(),
                    center: plat.center,
                    inner_holes: plat.inner_holes,
                    tags: plat.tags.clone(),
                    station_name: plat.station_name.clone(),
                    station_id,
                    track_refs: plat.track_refs.clone(),
                    track_way_ids: plat.track_way_ids.clone(),
                });
                if let Some(sid) = station_id {
                    builder.stations.link_platform(sid, id);
                }
                id
            };
            platform_map.entry(plat.osm_id).or_insert(pid);
        }

        // 4. Passages (deduplicated across overlapping regions!)
        for passage in &osm.passages {
            if !self.seen_passages.insert(passage.osm_id) {
                continue;
            }
            let idx = builder.stations.passages.len();
            let center = crate::geo::shape_center(&passage.geometry);
            let sid = passage.station_name.as_deref().map(|sname| {
                let norm = station_names.normalize_station_name(sname);
                builder.stations.get_or_create(sname, &norm, center)
            });
            builder.stations.passages.push(passage.clone());
            if let Some(id) = sid {
                builder.stations.link_passage(id, idx);
            }
        }

        // 5. Exits (deduplicated across overlapping regions!)
        for exit in &osm.exits {
            if !self.seen_exits.insert(exit.osm_id) {
                continue;
            }
            let idx = builder.stations.exits.len();
            let sid = exit.station_name.as_deref().map(|sname| {
                let norm = station_names.normalize_station_name(sname);
                builder.stations.get_or_create(sname, &norm, exit.point)
            });
            builder.stations.exits.push(exit.clone());
            if let Some(id) = sid {
                builder.stations.link_exit(id, idx);
            }
        }

        // 6. Station tracks (deduplicated by `(mode, osm_way_id)` across overlapping regions!)
        for track in &osm.station_tracks {
            if self.seen_station_tracks.insert((track.mode, track.osm_way_id)) {
                builder.stations.station_tracks.push(track.clone());
            }
        }

        (platform_map, station_map)
    }

    /// Ingests one geographic region: builds mode track graphs, matches routes, resolves stops in
    /// parallel, and immediately drops the heavy `OsmData` upon return.
    pub fn ingest_region(
        &mut self,
        feeds: &[(FeedId, &FeedProfile, &GtfsData)],
        osm: OsmData,
        effective_osm_config: &MatchConfig,
        station_names: &NamePolicy,
        builder: &mut TransitRegistryBuilder,
    ) -> RegionIngestMetrics {
        let (platform_map, _station_map) =
            self.ingest_osm_anatomy(&osm, station_names, builder);

        let graphs = build_mode_graphs(&osm, effective_osm_config);
        let (region_routes, route_summary) = match_region_routes(feeds, &graphs, builder);

        // Count matched vs failed routes per feed.
        let mut feed_matched_routes: FastHashMap<FeedId, usize> = FastHashMap::default();
        for pr in &region_routes {
            *feed_matched_routes.entry(pr.feed_id).or_insert(0) += 1;
        }
        self.pending_routes.extend(region_routes);

        let mut region_resolved_stops = 0usize;
        let mut region_failed_stops = 0usize;
        let mut feed_metrics = Vec::with_capacity(feeds.len());

        for &(feed_id, profile, gtfs) in feeds {
            if !profile.overrides.forbid_stop_merges.is_empty()
                || !profile.overrides.force_stop_merges.is_empty()
            {
                self.feed_merge_rules.push(FeedMergeRules {
                    feed_id,
                    forbid_stop_merges: profile.overrides.forbid_stop_merges.clone(),
                    force_stop_merges: profile.overrides.force_stop_merges.clone(),
                });
            }

            let (resolved_list, failed_count) =
                resolve_feed_stops_parallel(profile, gtfs, &osm, &graphs);

            let mut placement_counts: BTreeMap<String, usize> = BTreeMap::new();
            let mut snap_dists: Vec<f64> = Vec::with_capacity(resolved_list.len());

            for resolved in resolved_list {
                let placement_label = format!("{:?}", resolved.placement);
                *placement_counts.entry(placement_label).or_insert(0) += 1;
                snap_dists.push(resolved.snap_distance_m);

                let platform_id = resolved
                    .osm_platform_id
                    .and_then(|oid| platform_map.get(&oid).copied());
                let station_id = resolved.station_name.as_deref().map(|sname| {
                    let norm = station_names.normalize_station_name(sname);
                    builder
                        .stations
                        .find_near(&norm, resolved.point, 450.0)
                        .unwrap_or_else(|| {
                            builder.stations.get_or_create(sname, &norm, resolved.point)
                        })
                });
                let rule = profile.config.modes.get(resolved.mode);

                self.pending_stops.push(PendingStop {
                    feed_id,
                    feed_name: profile.id.clone(),
                    feed_priority: profile.priority,
                    names: profile.names.clone(),
                    merge_cfg: profile.config.stop_merging.clone(),
                    platform_linking: rule.platform_linking,
                    compatible_platform_modes: rule.compatible_platform_modes,
                    platform_id,
                    station_id,
                    resolved,
                });
                region_resolved_stops += 1;
            }
            region_failed_stops += failed_count;

            snap_dists.sort_unstable_by(f64::total_cmp);
            let routes_matched = feed_matched_routes.get(&feed_id).copied().unwrap_or(0);
            let routes_failed = gtfs.patterns.len().saturating_sub(routes_matched);
            feed_metrics.push(FeedIngestMetrics {
                feed_id: profile.id.clone(),
                routes_matched,
                routes_failed,
                stops_resolved: snap_dists.len(),
                stops_failed: failed_count,
                placement_counts,
                snap_distance_p50_m: percentile(&snap_dists, 0.50),
                snap_distance_p95_m: percentile(&snap_dists, 0.95),
            });
        }

        self.stats.matched_patterns += route_summary.matched_patterns;
        self.stats.failed_routes += route_summary.failed_patterns;
        self.stats.resolved_stops += region_resolved_stops;
        self.stats.failed_stops += region_failed_stops;
        self.stats.total_snap_failures += route_summary.total_snap_failures;
        self.stats.total_route_gaps += route_summary.total_route_gaps;

        RegionIngestMetrics {
            matched_patterns: route_summary.matched_patterns,
            failed_patterns: route_summary.failed_patterns,
            unique_shapes_matched: route_summary.unique_shapes_matched,
            resolved_stops: region_resolved_stops,
            failed_stops: region_failed_stops,
            total_snap_failures: route_summary.total_snap_failures,
            total_route_gaps: route_summary.total_route_gaps,
            feed_metrics,
        }
    }

    /// Deterministically consolidates all pending stops across all regions, links transfer hubs,
    /// and commits all pending routes into `builder`.
    pub fn finish(
        self,
        cross_feed: &CrossFeedRules,
        builder: &mut TransitRegistryBuilder,
    ) -> MatchSessionStats {
        let mode_stop_lookup = consolidate_and_link_stops(
            self.pending_stops,
            &self.feed_merge_rules,
            cross_feed,
            builder,
        );
        commit_pending_routes(self.pending_routes, &mode_stop_lookup, builder);
        self.stats
    }
}
