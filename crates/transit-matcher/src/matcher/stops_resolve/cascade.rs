use rstar::AABB;
use transit_registry::stops::StopPlacement;
use transit_registry::{OsmId, ShapeGeom, TransitMode};

use crate::config::hooks::{
    StopCandidateContext, StopCandidateKind, StopPlacementMatch, StopPlacementReason,
};
use crate::config::names::codes_conflict;
use crate::config::{FeedProfile, MatchConfig, NamePolicy};
use crate::geo::{distance_meters, point_to_shape_distance_meters};
use crate::gtfs::GtfsStopEntry;
use crate::osm::OsmData;

use super::ExplainCandidate;

pub(super) fn is_station_level_mode(mode: TransitMode) -> bool {
    matches!(
        mode,
        TransitMode::Rail
            | TransitMode::Subway
            | TransitMode::Ferry
            | TransitMode::AerialLift
            | TransitMode::Funicular
            | TransitMode::Monorail
    )
}

#[inline]
fn normalized_osm_name(
    raw: Option<&str>,
    pre_normalized: &str,
    same_policy: bool,
    feed_names: &NamePolicy,
) -> String {
    if same_policy {
        pre_normalized.to_string()
    } else {
        raw.map(|text| feed_names.normalize_stop_name(text))
            .unwrap_or_default()
    }
}

#[inline]
fn normalized_osm_station_name(
    raw: &str,
    pre_normalized: &str,
    same_policy: bool,
    feed_names: &NamePolicy,
) -> String {
    if same_policy {
        pre_normalized.to_string()
    } else {
        feed_names.normalize_station_name(raw)
    }
}

fn find_linked_or_nearby_platform(
    osm: &OsmData,
    node_osm_id: OsmId,
    node_point: [f64; 2],
    mode: TransitMode,
    config: &MatchConfig,
) -> Option<usize> {
    let max_stop_area_radius = config.stop_matching.node_to_platform_radius_m.max(80.0);
    if config.stop_matching.prefer_stop_area_links
        && let Some(members) = osm.stop_area_links.get(&node_osm_id)
    {
        let mut best_linked: Option<(f64, usize)> = None;
        for &member in members {
            if let Some(&crate::osm::OsmFeatureRef::Platform(platform_index)) =
                osm.osm_id_index.get(&member)
            {
                let platform = &osm.platforms[platform_index];
                if config.mode_accepts_platform(mode, platform.tags.platform_modes) {
                    let distance_m = point_to_shape_distance_meters(node_point, &platform.geometry);
                    if distance_m <= max_stop_area_radius
                        && best_linked.is_none_or(|(best_distance, _)| distance_m < best_distance)
                    {
                        best_linked = Some((distance_m, platform_index));
                    }
                }
            }
        }
        if let Some((_, platform_index)) = best_linked {
            return Some(platform_index);
        }
    }

    let radius = config.stop_matching.node_to_platform_radius_m;
    let pad_x = radius * osm.projection.search_radius_factor(node_point[1]);
    let point_xy = osm.projection.project(node_point);
    let envelope = AABB::from_corners(
        [point_xy[0] - pad_x, point_xy[1] - radius],
        [point_xy[0] + pad_x, point_xy[1] + radius],
    );
    let mut best: Option<(f64, usize)> = None;
    for entry in osm.platform_rtree.locate_in_envelope_intersecting(&envelope) {
        let platform = &osm.platforms[entry.index];
        if !config.mode_accepts_platform(mode, platform.tags.platform_modes) {
            continue;
        }
        let distance_m = point_to_shape_distance_meters(node_point, &platform.geometry);
        if distance_m <= radius && best.is_none_or(|(best_distance, _)| distance_m < best_distance)
        {
            best = Some((distance_m, entry.index));
        }
    }
    best.map(|(_, index)| index)
}

pub(super) fn try_station_exact(
    feed: &FeedProfile,
    stop: &GtfsStopEntry,
    stop_normalized_station: &str,
    osm: &OsmData,
    same_policy: bool,
    mut trace: Option<&mut Vec<ExplainCandidate>>,
) -> Option<StopPlacementMatch> {
    let config = &feed.config;
    let rule = config.modes.get(stop.mode);
    let max_radius = rule.max_stop_osm_feature_m;
    let search_radius = max_radius * osm.projection.search_radius_factor(stop.point[1]);
    let max_squared = search_radius * search_radius;
    let query_xy = osm.projection.project(stop.point);

    let mut best: Option<(f64, usize, f64)> = None;
    for (entry, distance_squared) in osm
        .station_node_rtree
        .nearest_neighbor_iter_with_distance_2(&query_xy)
    {
        if distance_squared > max_squared {
            break;
        }
        let station = &osm.station_nodes[entry.index];
        let distance_m = distance_meters(stop.point, station.point);
        if distance_m > max_radius {
            continue;
        }
        let mode_compatible =
            station.modes.is_empty() || config.mode_accepts_platform(stop.mode, station.modes);
        if !mode_compatible {
            if let Some(entries) = trace.as_deref_mut() {
                entries.push(ExplainCandidate {
                    stage: "osm_station_exact".into(),
                    osm_id: Some(station.osm_id),
                    osm_name: Some(station.name.clone()),
                    osm_ref: None,
                    raw_distance_m: distance_m,
                    base_score_m: distance_m,
                    final_score_m: f64::INFINITY,
                    accepted: false,
                    note: format!("mode mismatch (station modes={})", station.modes),
                });
            }
            continue;
        }
        let station_normalized = normalized_osm_station_name(
            &station.name,
            &station.normalized_name,
            same_policy,
            &feed.names,
        );
        let name_match =
            !stop_normalized_station.is_empty() && station_normalized == stop_normalized_station;
        let base_score = distance_m
            - if name_match {
                config.stop_matching.exact_station_name_bonus_m
            } else {
                0.0
            };
        let candidate_context = StopCandidateContext {
            kind: StopCandidateKind::StationNode,
            osm_id: station.osm_id,
            osm_name: Some(&station.name),
            osm_ref: None,
            gtfs_stop_id: &stop.stop_id,
            clean_name: &stop.clean_name,
            clean_code: stop.clean_code.as_deref(),
            mode: stop.mode,
            distance_m,
        };
        let score = feed
            .hooks
            .adjust_candidate_score(&candidate_context, base_score);
        if let Some(entries) = trace.as_deref_mut() {
            entries.push(ExplainCandidate {
                stage: "osm_station_exact".into(),
                osm_id: Some(station.osm_id),
                osm_name: Some(station.name.clone()),
                osm_ref: None,
                raw_distance_m: distance_m,
                base_score_m: base_score,
                final_score_m: score,
                accepted: true,
                note: if name_match {
                    "exact station name bonus".into()
                } else {
                    "spatial station candidate".into()
                },
            });
        }
        if best.is_none_or(|(best_score, _, _)| score < best_score) {
            best = Some((score, entry.index, distance_m));
        }
    }

    best.map(|(_, index, distance_m)| {
        let station = &osm.station_nodes[index];
        StopPlacementMatch {
            point: station.point,
            placement: StopPlacement::OsmStationExact,
            osm_id: Some(station.osm_id),
            osm_platform_id: None,
            osm_name: Some(station.name.clone()),
            level: station.level.clone(),
            layer: station.layer,
            snap_distance_m: distance_m,
            reason: StopPlacementReason::CascadeOsmStationExact,
            pin_single_platform: false,
        }
    })
}

pub(super) fn try_platform_center(
    feed: &FeedProfile,
    stop: &GtfsStopEntry,
    stop_normalized_name: &str,
    osm: &OsmData,
    same_policy: bool,
    mut trace: Option<&mut Vec<ExplainCandidate>>,
) -> Option<StopPlacementMatch> {
    let config = &feed.config;
    let rule = config.modes.get(stop.mode);
    let search_radius = if config.stop_matching.match_by_name_and_code && stop.clean_code.is_some()
    {
        rule.max_stop_osm_feature_m
            .max(config.stop_matching.name_and_code_radius_m)
    } else {
        rule.max_stop_osm_feature_m
    };

    let pad_x = search_radius * osm.projection.search_radius_factor(stop.point[1]);
    let query_xy = osm.projection.project(stop.point);
    let envelope = AABB::from_corners(
        [query_xy[0] - pad_x, query_xy[1] - search_radius],
        [query_xy[0] + pad_x, query_xy[1] + search_radius],
    );

    let mut best: Option<(f64, usize, f64, StopPlacementReason)> = None;
    for entry in osm.platform_rtree.locate_in_envelope_intersecting(&envelope) {
        let platform = &osm.platforms[entry.index];
        let distance_m = point_to_shape_distance_meters(stop.point, &platform.geometry);
        if distance_m > search_radius {
            continue;
        }
        if !config.mode_accepts_platform(stop.mode, platform.tags.platform_modes) {
            if let Some(entries) = trace.as_deref_mut() {
                entries.push(ExplainCandidate {
                    stage: "osm_platform_center".into(),
                    osm_id: Some(platform.osm_id),
                    osm_name: platform.tags.name.clone(),
                    osm_ref: platform.tags.ref_code.clone(),
                    raw_distance_m: distance_m,
                    base_score_m: distance_m,
                    final_score_m: f64::INFINITY,
                    accepted: false,
                    note: format!(
                        "mode mismatch (platform modes={})",
                        platform.tags.platform_modes
                    ),
                });
            }
            continue;
        }

        let platform_normalized = normalized_osm_name(
            platform.tags.name.as_deref(),
            &platform.normalized_name,
            same_policy,
            &feed.names,
        );
        let station_normalized = if same_policy {
            platform.normalized_station_name.as_str()
        } else {
            ""
        };
        let name_match = !stop_normalized_name.is_empty()
            && (platform_normalized == stop_normalized_name
                || (!station_normalized.is_empty() && station_normalized == stop_normalized_name));

        let code_match = match (stop.clean_code.as_deref(), platform.tags.ref_code.as_deref()) {
            (Some(stop_code), Some(platform_ref)) => {
                !codes_conflict(Some(stop_code), Some(platform_ref))
            }
            _ => false,
        };
        let code_conflict =
            codes_conflict(stop.clean_code.as_deref(), platform.tags.ref_code.as_deref());

        if distance_m > rule.max_stop_osm_feature_m && !(name_match && code_match) {
            continue;
        }

        let mut base_score = distance_m;
        let mut reason = StopPlacementReason::CascadeOsmPlatformCenter;
        if code_match {
            base_score -= 25.0;
            if name_match {
                reason = StopPlacementReason::CascadeOsmPlatformNameAndCode;
            }
        } else if code_conflict {
            base_score += 40.0;
        }
        if name_match {
            base_score -= config.stop_matching.exact_platform_name_bonus_m;
        }
        if matches!(platform.geometry, ShapeGeom::Polygon(_)) {
            base_score -= config.stop_matching.polygon_platform_bonus_m;
        }

        let candidate_context = StopCandidateContext {
            kind: StopCandidateKind::Platform,
            osm_id: platform.osm_id,
            osm_name: platform.tags.name.as_deref(),
            osm_ref: platform.tags.ref_code.as_deref(),
            gtfs_stop_id: &stop.stop_id,
            clean_name: &stop.clean_name,
            clean_code: stop.clean_code.as_deref(),
            mode: stop.mode,
            distance_m,
        };
        let score = feed
            .hooks
            .adjust_candidate_score(&candidate_context, base_score);
        if let Some(entries) = trace.as_deref_mut() {
            entries.push(ExplainCandidate {
                stage: "osm_platform_center".into(),
                osm_id: Some(platform.osm_id),
                osm_name: platform.tags.name.clone(),
                osm_ref: platform.tags.ref_code.clone(),
                raw_distance_m: distance_m,
                base_score_m: base_score,
                final_score_m: score,
                accepted: true,
                note: format!(
                    "name_match={name_match} code_match={code_match} code_conflict={code_conflict}"
                ),
            });
        }
        if best.is_none_or(|(best_score, _, _, _)| score < best_score) {
            best = Some((score, entry.index, distance_m, reason));
        }
    }

    best.map(|(_, index, distance_m, reason)| {
        let platform = &osm.platforms[index];
        StopPlacementMatch {
            point: platform.center,
            placement: StopPlacement::OsmPlatformCenter,
            osm_id: Some(platform.osm_id),
            osm_platform_id: Some(platform.osm_id),
            osm_name: platform
                .tags
                .name
                .clone()
                .or_else(|| platform.station_name.clone()),
            level: platform.tags.level.clone(),
            layer: platform.tags.layer,
            snap_distance_m: distance_m,
            reason,
            pin_single_platform: false,
        }
    })
}

pub(super) fn try_stop_node(
    feed: &FeedProfile,
    stop: &GtfsStopEntry,
    stop_normalized_name: &str,
    osm: &OsmData,
    same_policy: bool,
    mut trace: Option<&mut Vec<ExplainCandidate>>,
) -> Option<StopPlacementMatch> {
    let config = &feed.config;
    let rule = config.modes.get(stop.mode);
    let search_radius = if config.stop_matching.match_by_name_and_code && stop.clean_code.is_some()
    {
        rule.max_stop_osm_feature_m
            .max(config.stop_matching.name_and_code_radius_m)
    } else {
        rule.max_stop_osm_feature_m
    };
    let padded_radius = search_radius * osm.projection.search_radius_factor(stop.point[1]);
    let search_squared = padded_radius * padded_radius;
    let query_xy = osm.projection.project(stop.point);

    let mut best: Option<(f64, usize, f64, StopPlacementReason)> = None;
    for (entry, distance_squared) in osm
        .stop_node_rtree
        .nearest_neighbor_iter_with_distance_2(&query_xy)
    {
        if distance_squared > search_squared {
            break;
        }
        let stop_node = &osm.stop_nodes[entry.index];
        let distance_m = distance_meters(stop.point, stop_node.point);
        if distance_m > search_radius {
            continue;
        }
        if !stop_node.modes.is_empty() && !config.mode_accepts_platform(stop.mode, stop_node.modes)
        {
            if let Some(entries) = trace.as_deref_mut() {
                entries.push(ExplainCandidate {
                    stage: "osm_stop_node".into(),
                    osm_id: Some(stop_node.osm_id),
                    osm_name: stop_node.name.clone(),
                    osm_ref: stop_node.ref_code.clone(),
                    raw_distance_m: distance_m,
                    base_score_m: distance_m,
                    final_score_m: f64::INFINITY,
                    accepted: false,
                    note: format!("mode mismatch (stop_node modes={})", stop_node.modes),
                });
            }
            continue;
        }

        let stop_node_normalized = normalized_osm_name(
            stop_node.name.as_deref(),
            &stop_node.normalized_name,
            same_policy,
            &feed.names,
        );
        let name_match =
            !stop_normalized_name.is_empty() && stop_node_normalized == stop_normalized_name;
        let code_match = match (stop.clean_code.as_deref(), stop_node.ref_code.as_deref()) {
            (Some(stop_code), Some(stop_ref)) => !codes_conflict(Some(stop_code), Some(stop_ref)),
            _ => false,
        };
        let code_conflict =
            codes_conflict(stop.clean_code.as_deref(), stop_node.ref_code.as_deref());

        if distance_m > rule.max_stop_osm_feature_m && !(name_match && code_match) {
            continue;
        }

        let mut base_score = distance_m;
        let mut reason = StopPlacementReason::CascadeOsmStopNode;
        if code_match {
            base_score -= 25.0;
            if name_match {
                reason = StopPlacementReason::CascadeOsmStopNodeNameAndCode;
            }
        } else if code_conflict {
            base_score += 35.0;
        }
        if name_match {
            base_score -= config.stop_matching.exact_platform_name_bonus_m;
        }

        let candidate_context = StopCandidateContext {
            kind: StopCandidateKind::StopNode,
            osm_id: stop_node.osm_id,
            osm_name: stop_node.name.as_deref(),
            osm_ref: stop_node.ref_code.as_deref(),
            gtfs_stop_id: &stop.stop_id,
            clean_name: &stop.clean_name,
            clean_code: stop.clean_code.as_deref(),
            mode: stop.mode,
            distance_m,
        };
        let score = feed
            .hooks
            .adjust_candidate_score(&candidate_context, base_score);
        if let Some(entries) = trace.as_deref_mut() {
            entries.push(ExplainCandidate {
                stage: "osm_stop_node".into(),
                osm_id: Some(stop_node.osm_id),
                osm_name: stop_node.name.clone(),
                osm_ref: stop_node.ref_code.clone(),
                raw_distance_m: distance_m,
                base_score_m: base_score,
                final_score_m: score,
                accepted: true,
                note: format!(
                    "name_match={name_match} code_match={code_match} code_conflict={code_conflict}"
                ),
            });
        }
        if best.is_none_or(|(best_score, _, _, _)| score < best_score) {
            best = Some((score, entry.index, distance_m, reason));
        }
    }

    best.map(|(_, index, distance_m, reason)| {
        let stop_node = &osm.stop_nodes[index];
        let linked_platform_index =
            find_linked_or_nearby_platform(osm, stop_node.osm_id, stop_node.point, stop.mode, config);
        if let Some(platform_index) = linked_platform_index {
            let platform = &osm.platforms[platform_index];
            let center_on_platform = config.stop_matching.center_matched_stop_on_platform
                && rule
                    .stop_placement
                    .contains(&StopPlacement::OsmPlatformCenter);
            if center_on_platform {
                return StopPlacementMatch {
                    point: platform.center,
                    placement: StopPlacement::OsmPlatformCenter,
                    osm_id: Some(stop_node.osm_id),
                    osm_platform_id: Some(platform.osm_id),
                    osm_name: stop_node
                        .name
                        .clone()
                        .or_else(|| platform.tags.name.clone())
                        .or_else(|| platform.station_name.clone()),
                    level: stop_node
                        .level
                        .clone()
                        .or_else(|| platform.tags.level.clone()),
                    layer: stop_node.layer.or(platform.tags.layer),
                    snap_distance_m: point_to_shape_distance_meters(stop.point, &platform.geometry),
                    reason: StopPlacementReason::CascadeOsmStopNodeCenteredOnPlatform,
                    pin_single_platform: false,
                };
            }
            return StopPlacementMatch {
                point: stop_node.point,
                placement: StopPlacement::OsmStopNode,
                osm_id: Some(stop_node.osm_id),
                osm_platform_id: Some(platform.osm_id),
                osm_name: stop_node.name.clone(),
                level: stop_node.level.clone(),
                layer: stop_node.layer,
                snap_distance_m: distance_m,
                reason,
                pin_single_platform: false,
            };
        }
        StopPlacementMatch {
            point: stop_node.point,
            placement: StopPlacement::OsmStopNode,
            osm_id: Some(stop_node.osm_id),
            osm_platform_id: None,
            osm_name: stop_node.name.clone(),
            level: stop_node.level.clone(),
            layer: stop_node.layer,
            snap_distance_m: distance_m,
            reason,
            pin_single_platform: false,
        }
    })
}
