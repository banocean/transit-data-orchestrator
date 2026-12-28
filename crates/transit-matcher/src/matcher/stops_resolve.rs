use rayon::prelude::*;
use rstar::AABB;
use serde::{Deserialize, Serialize};
use transit_registry::stops::StopPlacement;
use transit_registry::{OsmId, ShapeGeom, TransitMode};

use crate::config::hooks::{
    OsmLookupView, StopCandidateContext, StopCandidateKind, StopPlacementMatch, StopResolveContext,
};
use crate::config::names::codes_conflict;
use crate::config::{FeedProfile, MatchConfig, NamePolicy};
use crate::geo::{dist_m, point_to_shape_dist_m};
use crate::gtfs::{GtfsData, GtfsStopEntry};
use crate::osm::OsmData;

use super::graph::TrackGraph;
use super::routes::graph_for_mode;
use crate::fast_hash::FastHashMap;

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

/// Complete trace produced by `explain_stop` showing why a stop matched a specific OSM feature.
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
    pub reason: &'static str,
    pub pin_single_platform: bool,
}

fn is_station_level_mode(mode: TransitMode) -> bool {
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
        raw.map(|s| feed_names.normalize_stop_name(s))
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
    let max_stop_area_r = config.stop_matching.node_to_platform_radius_m.max(80.0);
    if config.stop_matching.prefer_stop_area_links
        && let Some(members) = osm.stop_area_links.get(&node_osm_id)
    {
        let mut best_linked: Option<(f64, usize)> = None;
        for &member in members {
            if let Some(&crate::osm::OsmFeatureRef::Platform(pidx)) = osm.osm_id_index.get(&member) {
                let plat = &osm.platforms[pidx];
                if config.mode_accepts_platform(mode, plat.tags.platform_modes) {
                    let d = point_to_shape_dist_m(node_point, &plat.geometry);
                    if d <= max_stop_area_r && best_linked.is_none_or(|(bd, _)| d < bd) {
                        best_linked = Some((d, pidx));
                    }
                }
            }
        }
        if let Some((_, pidx)) = best_linked {
            return Some(pidx);
        }
    }

    let r = config.stop_matching.node_to_platform_radius_m;
    let pad_x = r * osm.projection.search_radius_factor(node_point[1]);
    let pt_xy = osm.projection.project(node_point);
    let env = AABB::from_corners([pt_xy[0] - pad_x, pt_xy[1] - r], [pt_xy[0] + pad_x, pt_xy[1] + r]);
    let mut best: Option<(f64, usize)> = None;
    for entry in osm.platform_rtree.locate_in_envelope_intersecting(&env) {
        let plat = &osm.platforms[entry.index];
        if !config.mode_accepts_platform(mode, plat.tags.platform_modes) {
            continue;
        }
        let d = point_to_shape_dist_m(node_point, &plat.geometry);
        if d <= r && best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, entry.index));
        }
    }
    best.map(|(_, idx)| idx)
}

fn try_station_exact(
    feed: &FeedProfile,
    stop: &GtfsStopEntry,
    stop_norm_station: &str,
    osm: &OsmData,
    same_policy: bool,
    mut trace: Option<&mut Vec<ExplainCandidate>>,
) -> Option<StopPlacementMatch> {
    let config = &feed.config;
    let rule = config.modes.get(stop.mode);
    let max_r = rule.max_stop_osm_feature_m;
    let search_r = max_r * osm.projection.search_radius_factor(stop.point[1]);
    let max_sq = search_r * search_r;
    let query_xy = osm.projection.project(stop.point);

    let mut best: Option<(f64, usize, f64)> = None;
    for (entry, dist_sq) in osm
        .station_node_rtree
        .nearest_neighbor_iter_with_distance_2(&query_xy)
    {
        if dist_sq > max_sq {
            break;
        }
        let st = &osm.station_nodes[entry.index];
        let d = dist_m(stop.point, st.point);
        if d > max_r {
            continue;
        }
        let mode_ok =
            st.modes.is_empty() || config.mode_accepts_platform(stop.mode, st.modes);
        if !mode_ok {
            if let Some(tr) = trace.as_deref_mut() {
                tr.push(ExplainCandidate {
                    stage: "osm_station_exact".into(),
                    osm_id: Some(st.osm_id),
                    osm_name: Some(st.name.clone()),
                    osm_ref: None,
                    raw_distance_m: d,
                    base_score_m: d,
                    final_score_m: f64::INFINITY,
                    accepted: false,
                    note: format!("mode mismatch (station modes={})", st.modes),
                });
            }
            continue;
        }
        let st_norm = normalized_osm_station_name(
            &st.name,
            &st.normalized_name,
            same_policy,
            &feed.names,
        );
        let name_match = !stop_norm_station.is_empty() && st_norm == stop_norm_station;
        let base_score = d
            - if name_match {
                config.stop_matching.exact_station_name_bonus_m
            } else {
                0.0
            };
        let cand_ctx = StopCandidateContext {
            kind: StopCandidateKind::StationNode,
            osm_id: st.osm_id,
            osm_name: Some(&st.name),
            osm_ref: None,
            gtfs_stop_id: &stop.stop_id,
            clean_name: &stop.clean_name,
            clean_code: stop.clean_code.as_deref(),
            mode: stop.mode,
            distance_m: d,
        };
        let score = feed.hooks.adjust_candidate_score(&cand_ctx, base_score);
        if let Some(tr) = trace.as_deref_mut() {
            tr.push(ExplainCandidate {
                stage: "osm_station_exact".into(),
                osm_id: Some(st.osm_id),
                osm_name: Some(st.name.clone()),
                osm_ref: None,
                raw_distance_m: d,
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
        if best.is_none_or(|(bs, _, _)| score < bs) {
            best = Some((score, entry.index, d));
        }
    }

    best.map(|(_, idx, d)| {
        let st = &osm.station_nodes[idx];
        StopPlacementMatch {
            point: st.point,
            placement: StopPlacement::OsmStationExact,
            osm_id: Some(st.osm_id),
            osm_platform_id: None,
            osm_name: Some(st.name.clone()),
            level: st.level.clone(),
            layer: st.layer,
            snap_distance_m: d,
            reason: "cascade:osm_station_exact",
            pin_single_platform: false,
        }
    })
}

fn try_platform_center(
    feed: &FeedProfile,
    stop: &GtfsStopEntry,
    stop_norm_name: &str,
    osm: &OsmData,
    same_policy: bool,
    mut trace: Option<&mut Vec<ExplainCandidate>>,
) -> Option<StopPlacementMatch> {
    let config = &feed.config;
    let rule = config.modes.get(stop.mode);
    let search_r = if config.stop_matching.match_by_name_and_code && stop.clean_code.is_some() {
        rule.max_stop_osm_feature_m
            .max(config.stop_matching.name_and_code_radius_m)
    } else {
        rule.max_stop_osm_feature_m
    };

    let pad_x = search_r * osm.projection.search_radius_factor(stop.point[1]);
    let query_xy = osm.projection.project(stop.point);
    let env = AABB::from_corners(
        [query_xy[0] - pad_x, query_xy[1] - search_r],
        [query_xy[0] + pad_x, query_xy[1] + search_r],
    );

    let mut best: Option<(f64, usize, f64, &'static str)> = None;
    for entry in osm.platform_rtree.locate_in_envelope_intersecting(&env) {
        let plat = &osm.platforms[entry.index];
        let d = point_to_shape_dist_m(stop.point, &plat.geometry);
        if d > search_r {
            continue;
        }
        if !config.mode_accepts_platform(stop.mode, plat.tags.platform_modes) {
            if let Some(tr) = trace.as_deref_mut() {
                tr.push(ExplainCandidate {
                    stage: "osm_platform_center".into(),
                    osm_id: Some(plat.osm_id),
                    osm_name: plat.tags.name.clone(),
                    osm_ref: plat.tags.ref_code.clone(),
                    raw_distance_m: d,
                    base_score_m: d,
                    final_score_m: f64::INFINITY,
                    accepted: false,
                    note: format!("mode mismatch (platform modes={})", plat.tags.platform_modes),
                });
            }
            continue;
        }

        let plat_norm = normalized_osm_name(
            plat.tags.name.as_deref(),
            &plat.normalized_name,
            same_policy,
            &feed.names,
        );
        let station_norm = if same_policy {
            plat.normalized_station_name.as_str()
        } else {
            ""
        };
        let name_match = !stop_norm_name.is_empty()
            && (plat_norm == stop_norm_name
                || (!station_norm.is_empty() && station_norm == stop_norm_name));

        let code_match = match (stop.clean_code.as_deref(), plat.tags.ref_code.as_deref()) {
            (Some(sc), Some(pr)) => !codes_conflict(Some(sc), Some(pr)),
            _ => false,
        };
        let code_conflict = codes_conflict(stop.clean_code.as_deref(), plat.tags.ref_code.as_deref());

        // Outside standard `max_stop_osm_feature_m`, only accept exact name+code matches!
        if d > rule.max_stop_osm_feature_m && !(name_match && code_match) {
            continue;
        }

        let mut base_score = d;
        let mut reason = "cascade:osm_platform_center";
        if code_match {
            base_score -= 25.0;
            if name_match {
                reason = "cascade:osm_platform_name_and_code";
            }
        } else if code_conflict {
            base_score += 40.0;
        }
        if name_match {
            base_score -= config.stop_matching.exact_platform_name_bonus_m;
        }
        if matches!(plat.geometry, ShapeGeom::Polygon(_)) {
            base_score -= config.stop_matching.polygon_platform_bonus_m;
        }

        let cand_ctx = StopCandidateContext {
            kind: StopCandidateKind::Platform,
            osm_id: plat.osm_id,
            osm_name: plat.tags.name.as_deref(),
            osm_ref: plat.tags.ref_code.as_deref(),
            gtfs_stop_id: &stop.stop_id,
            clean_name: &stop.clean_name,
            clean_code: stop.clean_code.as_deref(),
            mode: stop.mode,
            distance_m: d,
        };
        let score = feed.hooks.adjust_candidate_score(&cand_ctx, base_score);
        if let Some(tr) = trace.as_deref_mut() {
            tr.push(ExplainCandidate {
                stage: "osm_platform_center".into(),
                osm_id: Some(plat.osm_id),
                osm_name: plat.tags.name.clone(),
                osm_ref: plat.tags.ref_code.clone(),
                raw_distance_m: d,
                base_score_m: base_score,
                final_score_m: score,
                accepted: true,
                note: format!(
                    "name_match={name_match} code_match={code_match} code_conflict={code_conflict}"
                ),
            });
        }
        if best.is_none_or(|(bs, _, _, _)| score < bs) {
            best = Some((score, entry.index, d, reason));
        }
    }

    best.map(|(_, idx, d, reason)| {
        let plat = &osm.platforms[idx];
        StopPlacementMatch {
            point: plat.center,
            placement: StopPlacement::OsmPlatformCenter,
            osm_id: Some(plat.osm_id),
            osm_platform_id: Some(plat.osm_id),
            osm_name: plat.tags.name.clone().or_else(|| plat.station_name.clone()),
            level: plat.tags.level.clone(),
            layer: plat.tags.layer,
            snap_distance_m: d,
            reason,
            pin_single_platform: false,
        }
    })
}

fn try_stop_node(
    feed: &FeedProfile,
    stop: &GtfsStopEntry,
    stop_norm_name: &str,
    osm: &OsmData,
    same_policy: bool,
    mut trace: Option<&mut Vec<ExplainCandidate>>,
) -> Option<StopPlacementMatch> {
    let config = &feed.config;
    let rule = config.modes.get(stop.mode);
    let search_r = if config.stop_matching.match_by_name_and_code && stop.clean_code.is_some() {
        rule.max_stop_osm_feature_m
            .max(config.stop_matching.name_and_code_radius_m)
    } else {
        rule.max_stop_osm_feature_m
    };
    let padded_r = search_r * osm.projection.search_radius_factor(stop.point[1]);
    let search_sq = padded_r * padded_r;
    let query_xy = osm.projection.project(stop.point);

    let mut best: Option<(f64, usize, f64, &'static str)> = None;
    for (entry, dist_sq) in osm
        .stop_node_rtree
        .nearest_neighbor_iter_with_distance_2(&query_xy)
    {
        if dist_sq > search_sq {
            break;
        }
        let sn = &osm.stop_nodes[entry.index];
        let d = dist_m(stop.point, sn.point);
        if d > search_r {
            continue;
        }
        if !sn.modes.is_empty() && !config.mode_accepts_platform(stop.mode, sn.modes) {
            if let Some(tr) = trace.as_deref_mut() {
                tr.push(ExplainCandidate {
                    stage: "osm_stop_node".into(),
                    osm_id: Some(sn.osm_id),
                    osm_name: sn.name.clone(),
                    osm_ref: sn.ref_code.clone(),
                    raw_distance_m: d,
                    base_score_m: d,
                    final_score_m: f64::INFINITY,
                    accepted: false,
                    note: format!("mode mismatch (stop_node modes={})", sn.modes),
                });
            }
            continue;
        }

        let sn_norm = normalized_osm_name(
            sn.name.as_deref(),
            &sn.normalized_name,
            same_policy,
            &feed.names,
        );
        let name_match = !stop_norm_name.is_empty() && sn_norm == stop_norm_name;
        let code_match = match (stop.clean_code.as_deref(), sn.ref_code.as_deref()) {
            (Some(sc), Some(sr)) => !codes_conflict(Some(sc), Some(sr)),
            _ => false,
        };
        let code_conflict = codes_conflict(stop.clean_code.as_deref(), sn.ref_code.as_deref());

        if d > rule.max_stop_osm_feature_m && !(name_match && code_match) {
            continue;
        }

        let mut base_score = d;
        let mut reason = "cascade:osm_stop_node";
        if code_match {
            base_score -= 25.0;
            if name_match {
                reason = "cascade:osm_stop_node_name_and_code";
            }
        } else if code_conflict {
            base_score += 35.0;
        }
        if name_match {
            base_score -= config.stop_matching.exact_platform_name_bonus_m;
        }

        let cand_ctx = StopCandidateContext {
            kind: StopCandidateKind::StopNode,
            osm_id: sn.osm_id,
            osm_name: sn.name.as_deref(),
            osm_ref: sn.ref_code.as_deref(),
            gtfs_stop_id: &stop.stop_id,
            clean_name: &stop.clean_name,
            clean_code: stop.clean_code.as_deref(),
            mode: stop.mode,
            distance_m: d,
        };
        let score = feed.hooks.adjust_candidate_score(&cand_ctx, base_score);
        if let Some(tr) = trace.as_deref_mut() {
            tr.push(ExplainCandidate {
                stage: "osm_stop_node".into(),
                osm_id: Some(sn.osm_id),
                osm_name: sn.name.clone(),
                osm_ref: sn.ref_code.clone(),
                raw_distance_m: d,
                base_score_m: base_score,
                final_score_m: score,
                accepted: true,
                note: format!(
                    "name_match={name_match} code_match={code_match} code_conflict={code_conflict}"
                ),
            });
        }
        if best.is_none_or(|(bs, _, _, _)| score < bs) {
            best = Some((score, entry.index, d, reason));
        }
    }

    best.map(|(_, idx, d, reason)| {
        let sn = &osm.stop_nodes[idx];
        let linked_pidx = find_linked_or_nearby_platform(osm, sn.osm_id, sn.point, stop.mode, config);
        if let Some(pidx) = linked_pidx {
            let plat = &osm.platforms[pidx];
            let center_on_plat = config.stop_matching.center_matched_stop_on_platform
                && rule
                    .stop_placement
                    .contains(&StopPlacement::OsmPlatformCenter);
            if center_on_plat {
                return StopPlacementMatch {
                    point: plat.center,
                    placement: StopPlacement::OsmPlatformCenter,
                    osm_id: Some(sn.osm_id),
                    osm_platform_id: Some(plat.osm_id),
                    osm_name: sn
                        .name
                        .clone()
                        .or_else(|| plat.tags.name.clone())
                        .or_else(|| plat.station_name.clone()),
                    level: sn.level.clone().or_else(|| plat.tags.level.clone()),
                    layer: sn.layer.or(plat.tags.layer),
                    snap_distance_m: point_to_shape_dist_m(stop.point, &plat.geometry),
                    reason: "cascade:osm_stop_node_centered_on_platform",
                    pin_single_platform: false,
                };
            }
            return StopPlacementMatch {
                point: sn.point,
                placement: StopPlacement::OsmStopNode,
                osm_id: Some(sn.osm_id),
                osm_platform_id: Some(plat.osm_id),
                osm_name: sn.name.clone(),
                level: sn.level.clone(),
                layer: sn.layer,
                snap_distance_m: d,
                reason,
                pin_single_platform: false,
            };
        }
        StopPlacementMatch {
            point: sn.point,
            placement: StopPlacement::OsmStopNode,
            osm_id: Some(sn.osm_id),
            osm_platform_id: None,
            osm_name: sn.name.clone(),
            level: sn.level.clone(),
            layer: sn.layer,
            snap_distance_m: d,
            reason,
            pin_single_platform: false,
        }
    })
}

/// Resolves a single GTFS stop strictly following precedence:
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
    let stop_norm_name = feed.names.normalize_stop_name(&stop.clean_name);
    let stop_norm_station = feed.names.normalize_station_name(&stop.clean_name);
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

    // 1. FeedOverrides::pin_stop / pin_stop_point
    let mut placement_match: Option<StopPlacementMatch> = None;
    if let Some(pin_rule) = feed.overrides.match_pin_stop_rule(
        &stop.stop_id,
        &stop.raw_name,
        &stop.clean_name,
        stop.clean_code.as_deref(),
        stop.mode,
        stop.point,
    ) {
        let pinned_id = pin_rule.rule.osm_id;
        if let Some(mut m) = osm.resolve_osm_id(stop.point, pinned_id) {
            pin_rule.record_hit();
            m.reason = "override:pin_stop";
            m.pin_single_platform = m.osm_platform_id.is_some();
            if let Some(tr) = trace.as_deref_mut() {
                tr.push(ExplainCandidate {
                    stage: "override:pin_stop".into(),
                    osm_id: Some(pinned_id),
                    osm_name: m.osm_name.clone(),
                    osm_ref: None,
                    raw_distance_m: m.snap_distance_m,
                    base_score_m: 0.0,
                    final_score_m: 0.0,
                    accepted: true,
                    note: "matched FeedOverrides::pin_stop".into(),
                });
            }
            placement_match = Some(m);
        } else if let Some(tr) = trace.as_deref_mut() {
            tr.push(ExplainCandidate {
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
    } else if let Some(pinned_pt) = feed.overrides.pin_stop_point_override(
        &stop.stop_id,
        &stop.raw_name,
        &stop.clean_name,
        stop.clean_code.as_deref(),
        stop.mode,
        stop.point,
    ) {
        let d = dist_m(stop.point, pinned_pt);
        if let Some(tr) = trace.as_deref_mut() {
            tr.push(ExplainCandidate {
                stage: "override:pin_stop_point".into(),
                osm_id: None,
                osm_name: None,
                osm_ref: None,
                raw_distance_m: d,
                base_score_m: 0.0,
                final_score_m: 0.0,
                accepted: true,
                note: "matched FeedOverrides::pin_stop_point".into(),
            });
        }
        placement_match = Some(StopPlacementMatch {
            point: pinned_pt,
            placement: StopPlacement::GtfsOriginal,
            osm_id: None,
            osm_platform_id: None,
            osm_name: None,
            level: None,
            layer: None,
            snap_distance_m: d,
            reason: "override:pin_stop_point",
            pin_single_platform: false,
        });
    }

    // 2. FeedHooks::resolve_stop_override
    if placement_match.is_none() {
        let ctx = StopResolveContext {
            feed_id: &feed.id,
            gtfs_stop_id: &stop.stop_id,
            raw_name: &stop.raw_name,
            clean_name: &stop.clean_name,
            clean_code: stop.clean_code.as_deref(),
            parent_station: stop.parent_station.as_deref(),
            mode: stop.mode,
            gtfs_point: stop.point,
            config,
            names: &feed.names,
            osm,
        };
        if let Some(m) = feed.hooks.resolve_stop_override(&ctx) {
            if let Some(tr) = trace.as_deref_mut() {
                tr.push(ExplainCandidate {
                    stage: format!("hook:{}", feed.hooks.name()),
                    osm_id: m.osm_id,
                    osm_name: m.osm_name.clone(),
                    osm_ref: None,
                    raw_distance_m: m.snap_distance_m,
                    base_score_m: m.snap_distance_m,
                    final_score_m: m.snap_distance_m,
                    accepted: true,
                    note: m.reason.to_string(),
                });
            }
            placement_match = Some(m);
        }
    }

    // 3. MatchConfig placement cascade
    if placement_match.is_none() {
        for &stage in &rule.stop_placement {
            let found = match stage {
                StopPlacement::OsmStationExact => try_station_exact(
                    feed,
                    stop,
                    &stop_norm_station,
                    osm,
                    same_policy,
                    trace.as_deref_mut(),
                ),
                StopPlacement::OsmPlatformCenter => try_platform_center(
                    feed,
                    stop,
                    &stop_norm_name,
                    osm,
                    same_policy,
                    trace.as_deref_mut(),
                ),
                StopPlacement::OsmStopNode => try_stop_node(
                    feed,
                    stop,
                    &stop_norm_name,
                    osm,
                    same_policy,
                    trace.as_deref_mut(),
                ),
                StopPlacement::OsmWaySnap => graph
                    .and_then(|g| g.snap_point(stop.point, rule.max_stop_snap_m))
                    .map(|hit| {
                        osm_edge = hit.osm_edge;
                        osm_way_name = hit.way_name.clone();
                        if let Some(tr) = trace.as_deref_mut() {
                            tr.push(ExplainCandidate {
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
                            reason: "cascade:osm_way_snap",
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
                    reason: "cascade:gtfs_original",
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

    // Determine parent station name ONLY for station-level modes or explicit OsmStationExact placements
    // (prevents street bus stops from hijacking nearby train/metro station IDs!).
    let station_name = if is_station_level_mode(stop.mode)
        || matched.placement == StopPlacement::OsmStationExact
    {
        if let Some(pid) = matched.osm_platform_id
            && let Some(&crate::osm::OsmFeatureRef::Platform(pidx)) = osm.osm_id_index.get(&pid)
            && let Some(ref sname) = osm.platforms[pidx].station_name
        {
            Some(sname.clone())
        } else if matched.placement == StopPlacement::OsmStationExact {
            matched.osm_name.clone()
        } else {
            // Find nearest mode-compatible OSM station node within station_name_radius_m.
            let r = config.station_anatomy.station_name_radius_m;
            let padded = r * osm.projection.search_radius_factor(matched.point[1]);
            let r_sq = padded * padded;
            let pt_xy = osm.projection.project(matched.point);
            osm.station_node_rtree
                .nearest_neighbor_iter_with_distance_2(&pt_xy)
                .take_while(|&(_, d_sq)| d_sq <= r_sq)
                .map(|(e, _)| &osm.station_nodes[e.index])
                .find(|st| {
                    dist_m(matched.point, st.point) <= r
                        && (st.modes.is_empty() || config.mode_accepts_platform(stop.mode, st.modes))
                })
                .map(|st| st.name.clone())
        }
    } else {
        None
    };

    // If not already snapped onto an edge, optionally capture nearest road/track way name for metadata.
    if osm_edge == [0, 0]
        && let Some(g) = graph
        && let Some(hit) = g.snap_point(matched.point, rule.max_stop_snap_m.min(35.0))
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
        normalized_name: stop_norm_name,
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
            Some(r) => resolved.push(r),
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
    let group_key = resolved.as_ref().map(|r| r.group_key.clone()).unwrap_or_else(|| {
        feed.hooks
            .stop_group_key_override(
                &stop.clean_name,
                stop.parent_station.as_deref(),
                &feed.names,
                &feed.config,
            )
            .unwrap_or_else(|| feed.names.stop_group_key(&stop.clean_name, &feed.config.stop_names))
    });

    match resolved {
        Some(r) => StopExplainTrace {
            feed_id: feed.id.clone(),
            gtfs_stop_id: stop.stop_id.clone(),
            raw_name: stop.raw_name.clone(),
            clean_name: stop.clean_name.clone(),
            clean_code: stop.clean_code.clone(),
            group_key,
            mode: stop.mode,
            gtfs_point: stop.point,
            chosen_placement: Some(r.placement),
            chosen_point: Some(r.point),
            chosen_osm_id: r.osm_id,
            chosen_platform_id: r.osm_platform_id,
            chosen_station_name: r.station_name,
            chosen_reason: r.reason.to_string(),
            snap_distance_m: Some(r.snap_distance_m),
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
            chosen_reason: "unmatched".into(),
            snap_distance_m: None,
            candidates,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::hooks::DEFAULT_REGION_HOOKS;
    use crate::config::{OsmOverrides, StopSelector};
    use crate::geo::BBox;
    use crate::osm::assemble::assemble_osm_data;
    use crate::osm::pbf::{CompactCoord, ExtractedOsm, RawPlatformWay, RawStationNode};
    use transit_registry::platforms::{PlatformModes, PlatformTags};

    #[test]
    fn strict_precedence_overrides_beat_hooks_and_bus_never_hijacks_station_id() {
        let mut extracted = ExtractedOsm::default();
        let insert_pt = |map: &mut FastHashMap<i64, (i32, i32)>, id: i64, lng: f64, lat: f64| {
            let cc = CompactCoord::from_wgs84(id, lng, lat);
            map.insert(id, (cc.lng_e7, cc.lat_e7));
        };
        insert_pt(&mut extracted.coords, 1, 21.0100, 52.2300);
        insert_pt(&mut extracted.coords, 2, 21.0102, 52.2300);
        insert_pt(&mut extracted.coords, 3, 21.0102, 52.2302);
        insert_pt(&mut extracted.coords, 4, 21.0100, 52.2302);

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

        let bbox = BBox {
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
            &NamePolicy::polish(),
            &DEFAULT_REGION_HOOKS,
        );

        let mut feed = FeedProfile::new("warsaw_wtp").with_names(NamePolicy::polish());
        let bus_stop = GtfsStopEntry {
            stop_id: "701301".into(),
            raw_name: "Centrum 01".into(),
            clean_name: "Centrum".into(),
            clean_code: Some("01".into()),
            parent_station: None,
            point: [21.0101, 52.2301],
            mode: TransitMode::Bus,
        };
        let res = resolve_single_stop(&feed, &bus_stop, &osm, None, None).unwrap();
        assert_eq!(res.osm_platform_id, Some(OsmId::Way(200)));
        assert_eq!(
            res.station_name, None,
            "street bus stop must NOT hijack nearby subway station_id"
        );

        // Now add a FeedOverrides::pin_stop_point -> must override standard cascade!
        let pinned = [21.0150, 52.2350];
        feed.overrides
            .pin_stop_point(StopSelector::id("701301"), pinned);
        let res2 = resolve_single_stop(&feed, &bus_stop, &osm, None, None).unwrap();
        assert_eq!(res2.point, pinned);
        assert_eq!(res2.reason, "override:pin_stop_point");
    }
}
