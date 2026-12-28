use rstar::AABB;
use transit_registry::platforms::PlatformModes;
use transit_registry::stops::StopPlacement;
use transit_registry::{OsmId, TransitMode};

use crate::config::{MatchConfig, OsmLookupView, StopPlacementMatch, StopPlacementReason};
use crate::geo::{distance_meters, point_to_shape_distance_meters};

use super::types::{OsmData, OsmFeatureRef};

impl OsmData {
    fn feature_to_match(
        &self,
        feature_ref: OsmFeatureRef,
        gtfs_point: [f64; 2],
        reason: StopPlacementReason,
    ) -> StopPlacementMatch {
        match feature_ref {
            OsmFeatureRef::StationNode(index) => {
                let station = &self.station_nodes[index];
                StopPlacementMatch {
                    point: station.point,
                    placement: StopPlacement::OsmStationExact,
                    osm_id: Some(station.osm_id),
                    osm_platform_id: None,
                    osm_name: Some(station.name.clone()),
                    level: station.level.clone(),
                    layer: station.layer,
                    snap_distance_m: distance_meters(gtfs_point, station.point),
                    reason,
                    pin_single_platform: false,
                }
            }
            OsmFeatureRef::Platform(index) => {
                let platform = &self.platforms[index];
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
                    snap_distance_m: point_to_shape_distance_meters(gtfs_point, &platform.geometry),
                    reason,
                    pin_single_platform: false,
                }
            }
            OsmFeatureRef::StopNode(index) => {
                let stop_node = &self.stop_nodes[index];
                StopPlacementMatch {
                    point: stop_node.point,
                    placement: StopPlacement::OsmStopNode,
                    osm_id: Some(stop_node.osm_id),
                    osm_platform_id: None,
                    osm_name: stop_node.name.clone(),
                    level: stop_node.level.clone(),
                    layer: stop_node.layer,
                    snap_distance_m: distance_meters(gtfs_point, stop_node.point),
                    reason,
                    pin_single_platform: false,
                }
            }
        }
    }

    fn feature_modes(&self, feature_ref: OsmFeatureRef) -> PlatformModes {
        match feature_ref {
            OsmFeatureRef::StationNode(index) => self.station_nodes[index].modes,
            OsmFeatureRef::Platform(index) => self.platforms[index].tags.platform_modes,
            OsmFeatureRef::StopNode(index) => self.stop_nodes[index].modes,
        }
    }
}

impl OsmLookupView for OsmData {
    fn find_by_tag(
        &self,
        point: [f64; 2],
        mode: TransitMode,
        tag_key: &str,
        tag_value: &str,
        max_distance_m: f64,
        config: &MatchConfig,
    ) -> Option<StopPlacementMatch> {
        let candidates = self
            .tag_index
            .get(&(tag_key.to_string(), tag_value.trim().to_ascii_lowercase()))?;
        let mut best: Option<(f64, StopPlacementMatch)> = None;
        for &feature_ref in candidates {
            let feature_modes = self.feature_modes(feature_ref);
            if !feature_modes.is_empty() && !config.mode_accepts_platform(mode, feature_modes) {
                continue;
            }
            let candidate =
                self.feature_to_match(feature_ref, point, StopPlacementReason::OsmLookupByTag);
            if candidate.snap_distance_m <= max_distance_m
                && best
                    .as_ref()
                    .is_none_or(|(best_distance, _)| candidate.snap_distance_m < *best_distance)
            {
                best = Some((candidate.snap_distance_m, candidate));
            }
        }
        best.map(|(_, matched)| matched)
    }

    fn find_platform_by_ref_or_name(
        &self,
        point: [f64; 2],
        mode: TransitMode,
        ref_or_name: &str,
        max_distance_m: f64,
        config: &MatchConfig,
    ) -> Option<StopPlacementMatch> {
        let target = ref_or_name.trim().to_ascii_lowercase();
        if target.is_empty() {
            return None;
        }
        let query_xy = self.projection.project(point);
        let pad_x = max_distance_m * self.projection.search_radius_factor(point[1]);
        let search_envelope = AABB::from_corners(
            [query_xy[0] - pad_x, query_xy[1] - max_distance_m],
            [query_xy[0] + pad_x, query_xy[1] + max_distance_m],
        );

        let mut best: Option<(f64, usize)> = None;
        for entry in self
            .platform_rtree
            .locate_in_envelope_intersecting(&search_envelope)
        {
            let platform = &self.platforms[entry.index];
            if !config.mode_accepts_platform(mode, platform.tags.platform_modes) {
                continue;
            }
            let matches_ref = platform
                .tags
                .ref_code
                .as_deref()
                .is_some_and(|code| code.trim().eq_ignore_ascii_case(&target));
            let matches_name = platform
                .tags
                .name
                .as_deref()
                .is_some_and(|name| name.trim().eq_ignore_ascii_case(&target));
            if !matches_ref && !matches_name {
                continue;
            }
            let distance = point_to_shape_distance_meters(point, &platform.geometry);
            if distance <= max_distance_m
                && best.is_none_or(|(best_distance, _)| distance < best_distance)
            {
                best = Some((distance, entry.index));
            }
        }
        best.map(|(_, index)| {
            self.feature_to_match(
                OsmFeatureRef::Platform(index),
                point,
                StopPlacementReason::OsmLookupByPlatformRef,
            )
        })
    }

    fn resolve_osm_id(&self, point: [f64; 2], osm_id: OsmId) -> Option<StopPlacementMatch> {
        let &feature_ref = self.osm_id_index.get(&osm_id)?;
        Some(self.feature_to_match(feature_ref, point, StopPlacementReason::OsmLookupById))
    }
}
