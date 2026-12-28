mod cascade;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use transit_registry::stops::StopPlacement;
use transit_registry::{OsmId, TransitMode};

use crate::config::FeedProfile;
use crate::config::hooks::{
    OsmLookupView, StopPlacementMatch, StopPlacementReason, StopResolveContext,
};
use crate::fast_hash::FastHashMap;
use crate::geo::distance_meters;
use crate::gtfs::{GtfsData, GtfsStopEntry};
use crate::osm::OsmData;

use super::graph::TrackGraph;
use super::routes::graph_for_mode;
use cascade::{is_station_level_mode, try_platform_center, try_station_exact, try_stop_node};

/// A single evaluated OSM candidate captured during `transit-matcher explain`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExplainCandidate {
    pub stage: String,
    pub osm_id: Option<OsmId>,
    pub osm_name: Option<String>,
    pub osm_ref: Option<String>,
    pub raw_distance_m: f64,
    pub base_score_m: f64,
    pub final_score_m: f64,
    pub accepted: bool,
    pub note: String,
}

/// Complete trace produced by `explain_single_stop` showing why a stop matched a specific OSM feature.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StopExplainTrace {
    pub feed_id: String,
    pub gtfs_stop_id: String,
    pub raw_name: String,
    pub clean_name: String,
    pub clean_code: Option<String>,
    pub group_key: String,
    pub mode: TransitMode,
    pub gtfs_point: [f64; 2],
    pub chosen_placement: Option<StopPlacement>,
    pub chosen_point: Option<[f64; 2]>,
    pub chosen_osm_id: Option<OsmId>,
    pub chosen_platform_id: Option<OsmId>,
    pub chosen_station_name: Option<String>,
    pub chosen_reason: String,
    pub snap_distance_m: Option<f64>,
    pub candidates: Vec<ExplainCandidate>,
}

/// Output of resolving a single GTFS `(stop_id, mode)` against region OSM data.
#[derive(Debug, Clone)]
pub struct ResolvedStop {
    pub gtfs_stop_id: String,
    pub raw_name: String,
    pub clean_name: String,
    pub clean_code: Option<String>,
    pub normalized_name: String,
    pub group_key: String,
    pub parent_station: Option<String>,
    pub mode: TransitMode,
    pub gtfs_point: [f64; 2],
    pub point: [f64; 2],
    pub placement: StopPlacement,
    pub osm_id: Option<OsmId>,
    pub osm_platform_id: Option<OsmId>,
    pub osm_name: Option<String>,
    pub osm_edge: [i64; 2],
    pub osm_way_name: Option<String>,
    pub station_name: Option<String>,
    pub level: Option<String>,
    pub layer: Option<i8>,
    pub snap_distance_m: f64,
    pub reason: StopPlacementReason,
    pub pin_single_platform: bool,
}

/// Resolves a single GTFS stop following precedence:
/// `FeedOverrides` -> `FeedHooks` -> `MatchConfig` placement cascade.
pub fn resolve_single_stop(
    feed: &FeedProfile,
    stop: &GtfsStopEntry,
    osm: &OsmData,
    graph: Option<&TrackGraph>,
    mut trace: Option<&mut Vec<ExplainCandidate>>,
) -> Option<ResolvedStop> {
    let config = &feed.config;
    let rule = config.modes.get(stop.mode);
    let same_policy = feed.names.name == osm.station_names_policy;
    let stop_normalized_name = feed.names.normalize_stop_name(&stop.clean_name);
    let stop_normalized_station = feed.names.normalize_station_name(&stop.clean_name);
    let group_key = feed
        .hooks
        .stop_group_key_override(
            &stop.clean_name,
            stop.parent_station.as_deref(),
            &feed.names,
            config,
        )
        .unwrap_or_else(|| feed.names.stop_group_key(&stop.clean_name, &config.stop_names));

    let mut osm_edge = [0i64; 2];
    let mut osm_way_name: Option<String> = None;

    let mut placement_match =
        try_override_placement(feed, stop, osm, trace.as_deref_mut());

    if placement_match.is_none() {
        placement_match = try_hook_placement(feed, stop, osm, trace.as_deref_mut());
    }

    if placement_match.is_none() {
        for &stage in &rule.stop_placement {
            let found = match stage {
                StopPlacement::OsmStationExact => try_station_exact(
                    feed,
                    stop,
                    &stop_normalized_station,
                    osm,
                    same_policy,
                    trace.as_deref_mut(),
                ),
                StopPlacement::OsmPlatformCenter => try_platform_center(
                    feed,
                    stop,
                    &stop_normalized_name,
                    osm,
                    same_policy,
                    trace.as_deref_mut(),
                ),
                StopPlacement::OsmStopNode => try_stop_node(
                    feed,
                    stop,
                    &stop_normalized_name,
                    osm,
                    same_policy,
                    trace.as_deref_mut(),
                ),
                StopPlacement::OsmWaySnap => graph
                    .and_then(|track_graph| track_graph.snap_point(stop.point, rule.max_stop_snap_m))
                    .map(|hit| {
                        osm_edge = hit.osm_edge;
                        osm_way_name = hit.way_name.clone();
                        if let Some(entries) = trace.as_deref_mut() {
                            entries.push(ExplainCandidate {
                                stage: "osm_way_snap".into(),
                                osm_id: Some(OsmId::Node(hit.osm_edge[0])),
                                osm_name: hit.way_name.clone(),
                                osm_ref: None,
                                raw_distance_m: hit.distance_m,
                                base_score_m: hit.distance_m,
                                final_score_m: hit.distance_m,
                                accepted: true,
                                note: "snapped onto track/road edge".into(),
                            });
                        }
                        StopPlacementMatch {
                            point: hit.point,
                            placement: StopPlacement::OsmWaySnap,
                            osm_id: None,
                            osm_platform_id: None,
                            osm_name: None,
                            level: None,
                            layer: None,
                            snap_distance_m: hit.distance_m,
                            reason: StopPlacementReason::CascadeOsmWaySnap,
                            pin_single_platform: false,
                        }
                    }),
                StopPlacement::GtfsOriginal => Some(StopPlacementMatch {
                    point: stop.point,
                    placement: StopPlacement::GtfsOriginal,
                    osm_id: None,
                    osm_platform_id: None,
                    osm_name: None,
                    level: None,
                    layer: None,
                    snap_distance_m: 0.0,
                    reason: StopPlacementReason::CascadeGtfsOriginal,
                    pin_single_platform: false,
                }),
            };
            if found.is_some() {
                placement_match = found;
                break;
            }
        }
    }

    let matched = placement_match?;
    let station_name = resolve_station_name(stop, &matched, osm, config);

    if osm_edge == [0, 0]
        && let Some(track_graph) = graph
        && let Some(hit) = track_graph.snap_point(matched.point, rule.max_stop_snap_m.min(35.0))
    {
        osm_edge = hit.osm_edge;
        if osm_way_name.is_none() {
            osm_way_name = hit.way_name;
        }
    }

    Some(ResolvedStop {
        gtfs_stop_id: stop.stop_id.clone(),
        raw_name: stop.raw_name.clone(),
        clean_name: stop.clean_name.clone(),
        clean_code: stop.clean_code.clone(),
        normalized_name: stop_normalized_name,
        group_key,
        parent_station: stop.parent_station.clone(),
        mode: stop.mode,
        gtfs_point: stop.point,
        point: matched.point,
        placement: matched.placement,
        osm_id: matched.osm_id,
        osm_platform_id: matched.osm_platform_id,
        osm_name: matched.osm_name,
        osm_edge,
        osm_way_name,
        station_name,
        level: matched.level,
        layer: matched.layer,
        snap_distance_m: matched.snap_distance_m,
        reason: matched.reason,
        pin_single_platform: matched.pin_single_platform,
    })
}

fn try_override_placement(
    feed: &FeedProfile,
    stop: &GtfsStopEntry,
    osm: &OsmData,
    mut trace: Option<&mut Vec<ExplainCandidate>>,
) -> Option<StopPlacementMatch> {
    if let Some(pin_rule) = feed.overrides.match_pin_stop_rule(
        &stop.stop_id,
        &stop.raw_name,
        &stop.clean_name,
        stop.clean_code.as_deref(),
        stop.mode,
        stop.point,
    ) {
        let pinned_id = pin_rule.rule.osm_id;
        if let Some(mut matched) = osm.resolve_osm_id(stop.point, pinned_id) {
            pin_rule.record_hit();
            matched.reason = StopPlacementReason::OverridePinStop;
            matched.pin_single_platform = matched.osm_platform_id.is_some();
            if let Some(entries) = trace.as_deref_mut() {
                entries.push(ExplainCandidate {
                    stage: "override:pin_stop".into(),
                    osm_id: Some(pinned_id),
                    osm_name: matched.osm_name.clone(),
                    osm_ref: None,
                    raw_distance_m: matched.snap_distance_m,
                    base_score_m: 0.0,
                    final_score_m: 0.0,
                    accepted: true,
                    note: "matched FeedOverrides::pin_stop".into(),
                });
            }
            return Some(matched);
        }
        if let Some(entries) = trace.as_deref_mut() {
            entries.push(ExplainCandidate {
                stage: "override:pin_stop".into(),
                osm_id: Some(pinned_id),
                osm_name: None,
                osm_ref: None,
                raw_distance_m: f64::INFINITY,
                base_score_m: f64::INFINITY,
                final_score_m: f64::INFINITY,
                accepted: false,
                note: "pinned OsmId not found in OSM extract (will be reported stale)".into(),
            });
        }
        return None;
    }

    let pinned_point = feed.overrides.pin_stop_point_override(
        &stop.stop_id,
        &stop.raw_name,
        &stop.clean_name,
        stop.clean_code.as_deref(),
        stop.mode,
        stop.point,
    )?;
    let distance_m = distance_meters(stop.point, pinned_point);
    if let Some(entries) = trace {
        entries.push(ExplainCandidate {
            stage: "override:pin_stop_point".into(),
            osm_id: None,
            osm_name: None,
            osm_ref: None,
            raw_distance_m: distance_m,
            base_score_m: 0.0,
            final_score_m: 0.0,
            accepted: true,
            note: "matched FeedOverrides::pin_stop_point".into(),
        });
    }
    Some(StopPlacementMatch {
        point: pinned_point,
        placement: StopPlacement::GtfsOriginal,
        osm_id: None,
        osm_platform_id: None,
        osm_name: None,
        level: None,
        layer: None,
        snap_distance_m: distance_m,
        reason: StopPlacementReason::OverridePinStopPoint,
        pin_single_platform: false,
    })
}

fn try_hook_placement(
    feed: &FeedProfile,
    stop: &GtfsStopEntry,
    osm: &OsmData,
    trace: Option<&mut Vec<ExplainCandidate>>,
) -> Option<StopPlacementMatch> {
    let context = StopResolveContext {
        feed_id: &feed.id,
        gtfs_stop_id: &stop.stop_id,
        raw_name: &stop.raw_name,
        clean_name: &stop.clean_name,
        clean_code: stop.clean_code.as_deref(),
        parent_station: stop.parent_station.as_deref(),
        mode: stop.mode,
        gtfs_point: stop.point,
        config: &feed.config,
        names: &feed.names,
        osm,
    };
    let matched = feed.hooks.resolve_stop_override(&context)?;
    if let Some(entries) = trace {
        entries.push(ExplainCandidate {
            stage: format!("hook:{}", feed.hooks.name()),
            osm_id: matched.osm_id,
            osm_name: matched.osm_name.clone(),
            osm_ref: None,
            raw_distance_m: matched.snap_distance_m,
            base_score_m: matched.snap_distance_m,
            final_score_m: matched.snap_distance_m,
            accepted: true,
            note: matched.reason.to_string(),
        });
    }
    Some(matched)
}

fn resolve_station_name(
    stop: &GtfsStopEntry,
    matched: &StopPlacementMatch,
    osm: &OsmData,
    config: &crate::config::MatchConfig,
) -> Option<String> {
    if !is_station_level_mode(stop.mode) && matched.placement != StopPlacement::OsmStationExact {
        return None;
    }
    if let Some(platform_id) = matched.osm_platform_id
        && let Some(&crate::osm::OsmFeatureRef::Platform(platform_index)) =
            osm.osm_id_index.get(&platform_id)
        && let Some(ref station_name) = osm.platforms[platform_index].station_name
    {
        return Some(station_name.clone());
    }
    if matched.placement == StopPlacement::OsmStationExact {
        return matched.osm_name.clone();
    }
    let radius = config.station_anatomy.station_name_radius_m;
    let padded = radius * osm.projection.search_radius_factor(matched.point[1]);
    let radius_squared = padded * padded;
    let point_xy = osm.projection.project(matched.point);
    osm.station_node_rtree
        .nearest_neighbor_iter_with_distance_2(&point_xy)
        .take_while(|&(_, distance_squared)| distance_squared <= radius_squared)
        .map(|(entry, _)| &osm.station_nodes[entry.index])
        .find(|station| {
            distance_meters(matched.point, station.point) <= radius
                && (station.modes.is_empty()
                    || config.mode_accepts_platform(stop.mode, station.modes))
        })
        .map(|station| station.name.clone())
}

/// Resolves all GTFS stops for a feed in parallel using Rayon.
pub fn resolve_feed_stops_parallel(
    feed: &FeedProfile,
    gtfs: &GtfsData,
    osm: &OsmData,
    graphs: &FastHashMap<TransitMode, TrackGraph>,
) -> (Vec<ResolvedStop>, usize) {
    let results: Vec<Option<ResolvedStop>> = gtfs
        .stops
        .par_iter()
        .map(|stop| {
            let graph = graph_for_mode(graphs, stop.mode);
            resolve_single_stop(feed, stop, osm, graph, None)
        })
        .collect();

    let mut resolved = Vec::with_capacity(results.len());
    let mut failed = 0usize;
    for item in results {
        match item {
            Some(stop) => resolved.push(stop),
            None => failed += 1,
        }
    }
    (resolved, failed)
}

/// Produces a detailed candidate-by-candidate explanation for `transit-matcher explain`.
pub fn explain_single_stop(
    feed: &FeedProfile,
    stop: &GtfsStopEntry,
    osm: &OsmData,
    graphs: &FastHashMap<TransitMode, TrackGraph>,
) -> StopExplainTrace {
    let mut candidates = Vec::new();
    let graph = graph_for_mode(graphs, stop.mode);
    let resolved = resolve_single_stop(feed, stop, osm, graph, Some(&mut candidates));
    let group_key = resolved
        .as_ref()
        .map(|resolved_stop| resolved_stop.group_key.clone())
        .unwrap_or_else(|| {
            feed.hooks
                .stop_group_key_override(
                    &stop.clean_name,
                    stop.parent_station.as_deref(),
                    &feed.names,
                    &feed.config,
                )
                .unwrap_or_else(|| {
                    feed.names
                        .stop_group_key(&stop.clean_name, &feed.config.stop_names)
                })
        });

    match resolved {
        Some(resolved_stop) => StopExplainTrace {
            feed_id: feed.id.clone(),
            gtfs_stop_id: stop.stop_id.clone(),
            raw_name: stop.raw_name.clone(),
            clean_name: stop.clean_name.clone(),
            clean_code: stop.clean_code.clone(),
            group_key,
            mode: stop.mode,
            gtfs_point: stop.point,
            chosen_placement: Some(resolved_stop.placement),
            chosen_point: Some(resolved_stop.point),
            chosen_osm_id: resolved_stop.osm_id,
            chosen_platform_id: resolved_stop.osm_platform_id,
            chosen_station_name: resolved_stop.station_name,
            chosen_reason: resolved_stop.reason.to_string(),
            snap_distance_m: Some(resolved_stop.snap_distance_m),
            candidates,
        },
        None => StopExplainTrace {
            feed_id: feed.id.clone(),
            gtfs_stop_id: stop.stop_id.clone(),
            raw_name: stop.raw_name.clone(),
            clean_name: stop.clean_name.clone(),
            clean_code: stop.clean_code.clone(),
            group_key,
            mode: stop.mode,
            gtfs_point: stop.point,
            chosen_placement: None,
            chosen_point: None,
            chosen_osm_id: None,
            chosen_platform_id: None,
            chosen_station_name: None,
            chosen_reason: StopPlacementReason::Unmatched.to_string(),
            snap_distance_m: None,
            candidates,
        },
    }
}

#[cfg(test)]
mod tests {
    use transit_registry::platforms::{PlatformModes, PlatformTags};

    use super::*;
    use crate::config::hooks::DEFAULT_REGION_HOOKS;
    use crate::config::{MatchConfig, OsmOverrides, StopSelector};
    use crate::geo::BoundingBox;
    use crate::osm::assemble::assemble_osm_data;
    use crate::osm::pbf::{CompactCoord, ExtractedOsm, RawPlatformWay, RawStationNode};
    use crate::profiles::names;

    #[test]
    fn strict_precedence_overrides_beat_hooks_and_bus_never_hijacks_station_id() {
        let mut extracted = ExtractedOsm::default();
        let insert_point = |map: &mut FastHashMap<i64, (i32, i32)>, id: i64, lng: f64, lat: f64| {
            let coord = CompactCoord::from_wgs84(id, lng, lat);
            map.insert(id, (coord.lng_e7, coord.lat_e7));
        };
        insert_point(&mut extracted.coords, 1, 21.0100, 52.2300);
        insert_point(&mut extracted.coords, 2, 21.0102, 52.2300);
        insert_point(&mut extracted.coords, 3, 21.0102, 52.2302);
        insert_point(&mut extracted.coords, 4, 21.0100, 52.2302);

        extracted.station_nodes.push(RawStationNode {
            osm_id: OsmId::Node(100),
            point: [21.0101, 52.2301],
            name: "Centrum".into(),
            level: None,
            layer: None,
            modes: PlatformModes::SUBWAY,
            extra_tags: vec![],
        });
        extracted.platform_ways.push(RawPlatformWay {
            osm_id: OsmId::Way(200),
            node_ids: vec![1, 2, 3, 4, 1],
            is_area: true,
            tags: PlatformTags {
                name: Some("Centrum 01".into()),
                ref_code: Some("01".into()),
                level: None,
                layer: None,
                location: None,
                covered: None,
                wheelchair: None,
                tactile_paving: None,
                surface: None,
                platform_modes: PlatformModes::BUS,
            },
            explicit_mode: true,
            extra_tags: vec![],
        });

        let bbox = BoundingBox {
            min_lng: 21.00,
            min_lat: 52.22,
            max_lng: 21.02,
            max_lat: 52.24,
        };
        let osm = assemble_osm_data(
            extracted,
            bbox,
            &MatchConfig::default(),
            &OsmOverrides::default(),
            &names::polish(),
            &DEFAULT_REGION_HOOKS,
        );

        let mut feed = FeedProfile::new("warsaw_wtp").with_names(names::polish());
        let bus_stop = GtfsStopEntry {
            stop_id: "701301".into(),
            raw_name: "Centrum 01".into(),
            clean_name: "Centrum".into(),
            clean_code: Some("01".into()),
            parent_station: None,
            point: [21.0101, 52.2301],
            mode: TransitMode::Bus,
        };
        let resolved = resolve_single_stop(&feed, &bus_stop, &osm, None, None).unwrap();
        assert_eq!(resolved.osm_platform_id, Some(OsmId::Way(200)));
        assert_eq!(resolved.station_name, None);

        let pinned = [21.0150, 52.2350];
        feed.overrides
            .pin_stop_point(StopSelector::id("701301"), pinned);
        let overridden = resolve_single_stop(&feed, &bus_stop, &osm, None, None).unwrap();
        assert_eq!(overridden.point, pinned);
        assert_eq!(overridden.reason, StopPlacementReason::OverridePinStopPoint);
    }
}
