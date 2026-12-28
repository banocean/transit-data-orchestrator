pub mod defaults;
pub mod hooks;
pub mod names;
pub mod overrides;
pub mod spec;

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
pub use transit_registry::platforms::PlatformModes;
pub use transit_registry::stops::StopPlacement;
pub use transit_registry::TransitMode;

use crate::error::{MatcherError, MatcherResult};

pub use hooks::{
    DefaultFeedHooks, DefaultRegionHooks, FeedHooks, OsmLookupView, RegionHooks,
    StopCandidateContext, StopCandidateKind, StopPlacementMatch, StopPlacementReason,
    StopResolveContext,
};
pub use names::NamePolicy;
pub use overrides::{
    CrossFeedRules, FeedOverrides, OsmOverrides, RouteSelector, StopRef, StopSelector,
};
pub use spec::{Catalog, CountrySpec, FeedProfile, RegionSpec, feed_priority};

/// All supported transit modes in deterministic canonical order.
pub const ALL_TRANSIT_MODES: [TransitMode; 10] = [
    TransitMode::Tram,
    TransitMode::Subway,
    TransitMode::Rail,
    TransitMode::Bus,
    TransitMode::Ferry,
    TransitMode::CableTram,
    TransitMode::AerialLift,
    TransitMode::Funicular,
    TransitMode::Trolleybus,
    TransitMode::Monorail,
];

/// Non-road transit modes (excludes `Bus` and `Trolleybus`) for rail/fixed-guideway capture and filtering.
pub const NON_ROAD_TRANSIT_MODES: [TransitMode; 8] = [
    TransitMode::Tram,
    TransitMode::Subway,
    TransitMode::Rail,
    TransitMode::Ferry,
    TransitMode::CableTram,
    TransitMode::AerialLift,
    TransitMode::Funicular,
    TransitMode::Monorail,
];

/// Controls how a matched GTFS stop is linked to OSM platforms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlatformLinkStrategy {
    /// Link only to the single matched platform (default for bus/tram).
    SinglePlatform,
    /// When the GTFS stop has no `stop_code`/`platform_code`, link it to ALL
    /// mode-compatible platforms of its station (ideal for rail/subway feeds).
    AllStationPlatformsWhenUncoded,
    /// Always link to all mode-compatible platforms of its station.
    AllStationPlatforms,
}

/// Per-mode snapping, routing, and platform-linking rules used during GTFS-to-OSM matching.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModeSnapRule {
    /// Allowed OSM `railway=*` values for track ways (must be disjoint across modes).
    pub osm_railway_tags: Vec<String>,
    /// Allowed OSM `highway=*` values for road ways.
    pub osm_highway_tags: Vec<String>,
    /// Whether to allow `highway=pedestrian|track|road` ways carrying `bus=yes`/`psv=yes`.
    pub allow_bus_access_highways: bool,
    /// Bitfield of OSM platform modes that stops of this transit mode may link to.
    pub compatible_platform_modes: PlatformModes,
    /// Maximum distance (meters) from a GTFS shape point to snap onto an OSM way.
    pub max_path_snap_m: f64,
    /// Maximum distance (meters) to snap a GTFS stop onto its matched track/road.
    pub max_stop_snap_m: f64,
    /// Maximum distance (meters) to match a GTFS stop to an OSM stop_position/platform/station.
    pub max_stop_osm_feature_m: f64,
    /// Whether to enforce OSM `oneway` / `oneway:bus` / `oneway:psv` restrictions.
    pub respect_oneway: bool,
    /// Whether to forbid immediate U-turns between consecutive graph edges.
    pub forbid_uturns: bool,
    /// Maximum lateral offset (meters) for Bezier smoothing of polyline corners.
    pub bezier_max_offset_m: f64,
    /// Maximum leg length (meters) eligible for Bezier smoothing.
    pub bezier_max_leg_m: f64,
    /// Ordered preference list of OSM features to place a stop on.
    pub stop_placement: Vec<StopPlacement>,
    /// Strategy for linking GTFS stops to station platforms.
    pub platform_linking: PlatformLinkStrategy,
    /// If `true`, routes of this mode may fall back to smoothed raw GTFS polylines when no
    /// OSM track network exists (e.g. `Ferry` and `AerialLift`).
    pub allow_raw_gtfs_shape_fallback: bool,
}

/// Fixed-layout container holding a [`ModeSnapRule`] for every [`TransitMode`].
///
/// Direct struct fields provide compile-time completeness, zero map hashing in hot loops,
/// and immediate IDE autocomplete (e.g. `config.modes.rail.max_stop_osm_feature_m = 250.0`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModeRules {
    pub tram: ModeSnapRule,
    pub subway: ModeSnapRule,
    pub rail: ModeSnapRule,
    pub bus: ModeSnapRule,
    pub ferry: ModeSnapRule,
    pub cable_tram: ModeSnapRule,
    pub aerial_lift: ModeSnapRule,
    pub funicular: ModeSnapRule,
    pub trolleybus: ModeSnapRule,
    pub monorail: ModeSnapRule,
}

impl ModeRules {
    #[inline]
    pub fn get(&self, mode: TransitMode) -> &ModeSnapRule {
        match mode {
            TransitMode::Tram => &self.tram,
            TransitMode::Subway => &self.subway,
            TransitMode::Rail => &self.rail,
            TransitMode::Bus => &self.bus,
            TransitMode::Ferry => &self.ferry,
            TransitMode::CableTram => &self.cable_tram,
            TransitMode::AerialLift => &self.aerial_lift,
            TransitMode::Funicular => &self.funicular,
            TransitMode::Trolleybus => &self.trolleybus,
            TransitMode::Monorail => &self.monorail,
        }
    }

    #[inline]
    pub fn get_mut(&mut self, mode: TransitMode) -> &mut ModeSnapRule {
        match mode {
            TransitMode::Tram => &mut self.tram,
            TransitMode::Subway => &mut self.subway,
            TransitMode::Rail => &mut self.rail,
            TransitMode::Bus => &mut self.bus,
            TransitMode::Ferry => &mut self.ferry,
            TransitMode::CableTram => &mut self.cable_tram,
            TransitMode::AerialLift => &mut self.aerial_lift,
            TransitMode::Funicular => &mut self.funicular,
            TransitMode::Trolleybus => &mut self.trolleybus,
            TransitMode::Monorail => &mut self.monorail,
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (TransitMode, &ModeSnapRule)> {
        ALL_TRANSIT_MODES
            .into_iter()
            .map(|mode| (mode, self.get(mode)))
    }
}

/// Routing and map-matching parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutingConfig {
    /// Maximum candidate OSM nodes evaluated per shape sample.
    pub candidate_limit: usize,
    /// Maximum R-Tree edge neighbors inspected when building candidate nodes.
    pub rtree_candidate_scan_limit: usize,
    /// Score penalty (meters) for snapping opposite to a strict one-way edge.
    pub wrong_way_penalty_m: f64,
    /// Score penalty (meters) for snapping opposite to a preferred-direction rail edge.
    pub prefer_wrong_way_penalty_m: f64,
    /// Score bonus (meters) proportional to `|dot(heading, edge)|` for well-aligned edges.
    pub heading_alignment_bonus_m: f64,
    /// Reverse-edge weight multiplier for `WayDir::PreferForward` / `PreferBackward`.
    pub preferred_dir_reverse_factor: f64,
    /// Cosine threshold below which a rail turn is forbidden as an impossible reversal (default `-0.5`).
    pub rail_sharp_turn_cos: f64,
    /// Cosine threshold below which a road turn incurs `road_sharp_turn_penalty_m` (default `-0.75`).
    pub road_sharp_turn_cos: f64,
    /// Penalty (meters) added to sharp U-turns on road graphs.
    pub road_sharp_turn_penalty_m: f64,
    /// Multiplier on straight-line distance for shortest-path search budget.
    pub path_budget_factor: f64,
    /// Constant base margin (meters) added to shortest-path search budget.
    pub path_budget_base_m: f64,
    /// Floor (meters) for shortest-path search budget.
    pub path_budget_min_m: f64,
    /// Whether to run Viterbi HMM sequence decoding over top-K candidates per sample.
    pub use_viterbi_hmm: bool,
    /// HMM emission standard deviation (meters) controlling sensitivity to snap offset.
    pub hmm_emission_sigma_m: f64,
    /// HMM transition scale beta (meters) penalizing `|route_distance - straight_distance|`.
    pub hmm_transition_beta_m: f64,
}

/// Stop-to-OSM candidate matching and scoring options.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StopMatchOptions {
    /// Match GTFS `(stop_name + stop_code/platform_code)` against OSM stop `name` + `ref`/`local_ref`
    /// before falling back to spatial snapping.
    pub match_by_name_and_code: bool,
    /// Radius (m) within which to search for a `(name + code)` matched OSM stop/platform.
    pub name_and_code_radius_m: f64,
    /// Check OSM `public_transport=stop_area` relations for explicit stop -> platform links.
    pub prefer_stop_area_links: bool,
    /// When a stop matches an OSM stop node and a platform is underneath/adjacent,
    /// move the stop to the center of that platform instead of keeping it on the edge.
    pub center_matched_stop_on_platform: bool,
    /// Max distance (m) from a matched OSM stop node to its underlying/adjacent platform.
    pub node_to_platform_radius_m: f64,
    /// Score bonus (meters) when an OSM station node's normalized name matches the GTFS stop name.
    pub exact_station_name_bonus_m: f64,
    /// Score bonus (meters) when an OSM platform's normalized name matches the GTFS stop name.
    pub exact_platform_name_bonus_m: f64,
    /// Score bonus (meters) preferring area polygon platforms over linear platforms.
    pub polygon_platform_bonus_m: f64,
}

/// Controls canonical stop deduplication and related-stop grouping.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StopMergeConfig {
    /// Merge stops that resolve to the same shared OSM station/platform anchor.
    pub merge_same_platform: bool,
    /// Radius (m) within which same-name, non-conflicting-code stops may merge.
    pub merge_same_name_radius_m: f64,
    /// Radius (m) within which sibling stops sharing a group key are linked as related stops.
    pub related_stop_link_radius_m: f64,
    /// Also link stops that share an explicit GTFS `parent_station` within the same feed.
    pub use_gtfs_parent_station: bool,
    /// Mode groups whose stops may merge into a single canonical stop (e.g. surface street modes
    /// sharing bays/platforms). Stops of identical mode can always merge.
    pub mergeable_mode_groups: Vec<Vec<TransitMode>>,
}

impl StopMergeConfig {
    /// Returns `true` if stops of `left` and `right` modes are allowed to merge into one
    /// canonical stop.
    pub fn modes_can_merge(&self, left: TransitMode, right: TransitMode) -> bool {
        if left == right {
            return true;
        }
        self.mergeable_mode_groups
            .iter()
            .any(|group| group.contains(&left) && group.contains(&right))
    }
}

/// Radii controlling OSM station anatomy extraction and association.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StationAnatomyConfig {
    pub passage_radius_m: f64,
    pub station_track_radius_m: f64,
    pub station_name_radius_m: f64,
    pub max_osm_name_lookup_m: f64,
    /// Max distance (m) from an untagged `railway=platform` to tram tracks to reclassify it as `TRAM`.
    pub untagged_tram_platform_radius_m: f64,
}

/// Controls GTFS stop name / code extraction hygiene (language-independent toggles).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StopNameOptions {
    /// When both `stop_code` and `platform_code` are empty in GTFS and `stop_name` ends
    /// with an embedded numeric code token, extract it as `stop_code` and strip it from `display_name`.
    pub strip_extracted_trailing_code: bool,
    /// Minimum digit count for an unpadded trailing number to be treated as an embedded
    /// stop code when `stop_code`/`platform_code` are empty. Zero-padded codes (`"01"`) are always recognized.
    pub trailing_code_min_digits: usize,
    /// When GTFS already provides `stop_code` or `platform_code`, strip a trailing token
    /// from `display_name` only if it matches that code (case-insensitive).
    pub strip_redundant_code_suffix: bool,
    /// When computing stop-group keys, strip trailing zero-padded 2-digit bay codes (e.g. `"01"`, `"02"`)
    /// without mutating `display_name`.
    pub strip_group_bay_code: bool,
    /// Preserve original display casing on `stop_code` (e.g. `"H2527"`, `"2A"`) while still
    /// comparing codes case-insensitively during matching and merging.
    pub preserve_code_display_casing: bool,
}

/// Complete, fully inspectable matching configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatchConfig {
    /// Transit modes enabled for GTFS ingestion and OSM extraction.
    pub included_modes: BTreeSet<TransitMode>,
    pub sample_step_m: f64,
    pub bbox_margin_deg: f64,
    pub modes: ModeRules,
    pub routing: RoutingConfig,
    pub stop_matching: StopMatchOptions,
    pub stop_merging: StopMergeConfig,
    pub station_anatomy: StationAnatomyConfig,
    pub stop_names: StopNameOptions,
}

impl MatchConfig {
    /// Returns `true` if `mode` is enabled in `included_modes`.
    pub fn includes_mode(&self, mode: TransitMode) -> bool {
        self.included_modes.contains(&mode)
    }

    /// Returns `true` if any road-based mode (`Bus` or `Trolleybus`) is enabled.
    pub fn includes_road_modes(&self) -> bool {
        self.includes_mode(TransitMode::Bus) || self.includes_mode(TransitMode::Trolleybus)
    }

    /// Adds the given transit modes to `included_modes`.
    pub fn include_modes(&mut self, modes: impl IntoIterator<Item = TransitMode>) {
        self.included_modes.extend(modes);
    }

    /// Replaces `included_modes` with the provided set of transit modes.
    pub fn set_included_modes(&mut self, modes: impl IntoIterator<Item = TransitMode>) {
        self.included_modes = modes.into_iter().collect();
    }

    /// Retains only modes that are present in the provided allowlist.
    pub fn retain_modes(&mut self, allowed_modes: &[TransitMode]) {
        self.included_modes
            .retain(|mode| allowed_modes.contains(mode));
    }
    /// Excludes `OsmPlatformCenter` snapping for the given modes (keeping stops on exact OSM
    /// station/stop nodes while still linking compatible platforms via `platform_linking`).
    pub fn exclude_platform_snapping(&mut self, modes: &[TransitMode]) {
        for &mode in modes {
            self.modes
                .get_mut(mode)
                .stop_placement
                .retain(|&placement| placement != StopPlacement::OsmPlatformCenter);
        }
    }

    /// Pins the given modes to exact OSM station nodes first (`OsmStationExact -> OsmStopNode -> OsmWaySnap`)
    /// and links all compatible platforms of the matched station (unless overridden by `pin_single_platform`).
    pub fn pin_modes_to_station_node(&mut self, modes: &[TransitMode]) {
        for &mode in modes {
            let rule = self.modes.get_mut(mode);
            rule.stop_placement = vec![
                StopPlacement::OsmStationExact,
                StopPlacement::OsmStopNode,
                StopPlacement::OsmWaySnap,
            ];
            rule.platform_linking = PlatformLinkStrategy::AllStationPlatforms;
        }
    }

    /// Configures the given modes to center stops on OSM platforms (`OsmPlatformCenter -> OsmStopNode -> OsmWaySnap`).
    pub fn use_platform_centers(&mut self, modes: &[TransitMode]) {
        for &mode in modes {
            self.modes.get_mut(mode).stop_placement = vec![
                StopPlacement::OsmPlatformCenter,
                StopPlacement::OsmStopNode,
                StopPlacement::OsmWaySnap,
            ];
        }
    }

    /// Maps standard and extended GTFS `route_type` codes to [`TransitMode`], returning `None`
    /// if the resolved mode is not enabled in `included_modes`.
    pub fn gtfs_route_mode(&self, route_type: i32) -> Option<TransitMode> {
        let mode = match route_type {
            0 | 900..=999 => TransitMode::Tram,
            1 | 400..=404 | 406..=499 => TransitMode::Subway,
            2 | 100..=199 => TransitMode::Rail,
            3 | 200..=299 | 700..=799 => TransitMode::Bus,
            4 | 1000..=1099 | 1200 => TransitMode::Ferry,
            5 => TransitMode::CableTram,
            6 | 1300..=1399 => TransitMode::AerialLift,
            7 | 1400 => TransitMode::Funicular,
            11 | 800 => TransitMode::Trolleybus,
            12 | 405 => TransitMode::Monorail,
            _ => return None,
        };
        self.includes_mode(mode).then_some(mode)
    }

    /// Resolves an OSM `railway=*` tag value to its owning [`TransitMode`].
    pub fn osm_railway_mode(&self, railway: &str) -> Option<TransitMode> {
        self.modes
            .iter()
            .find(|(_, rule)| rule.osm_railway_tags.iter().any(|tag| tag == railway))
            .map(|(mode, _)| mode)
    }

    /// Returns `true` if an OSM `highway=*` way belongs to the road/bus graph.
    pub fn osm_highway_matches_bus(&self, highway: &str, bus_access: bool) -> bool {
        if !self.includes_road_modes() {
            return false;
        }
        let rule = &self.modes.bus;
        rule.osm_highway_tags.iter().any(|tag| tag == highway)
            || (rule.allow_bus_access_highways
                && bus_access
                && matches!(highway, "pedestrian" | "track" | "road"))
    }

    /// Returns `true` if `mode` may snap to or link with a platform/stop having `platform_modes`.
    pub fn mode_accepts_platform(&self, mode: TransitMode, platform_modes: PlatformModes) -> bool {
        self.modes
            .get(mode)
            .compatible_platform_modes
            .intersects(platform_modes)
    }

    /// Merges OSM extraction requirements across multiple feeds in a region so every feed's
    /// required modes and tags are loaded in a single pass.
    pub fn union_osm_requirements<'a>(configs: impl IntoIterator<Item = &'a MatchConfig>) -> Self {
        let mut iter = configs.into_iter();
        let Some(first) = iter.next() else {
            return Self::default();
        };
        let mut merged = first.clone();
        for config in iter {
            merged
                .included_modes
                .extend(config.included_modes.iter().copied());
            merged.bbox_margin_deg = merged.bbox_margin_deg.max(config.bbox_margin_deg);
            for mode in ALL_TRANSIT_MODES {
                let destination = merged.modes.get_mut(mode);
                let source = config.modes.get(mode);
                for tag in &source.osm_railway_tags {
                    if !destination.osm_railway_tags.contains(tag) {
                        destination.osm_railway_tags.push(tag.clone());
                    }
                }
                for tag in &source.osm_highway_tags {
                    if !destination.osm_highway_tags.contains(tag) {
                        destination.osm_highway_tags.push(tag.clone());
                    }
                }
                destination.allow_bus_access_highways |= source.allow_bus_access_highways;
                destination.compatible_platform_modes |= source.compatible_platform_modes;
            }
            merged.station_anatomy.passage_radius_m = merged
                .station_anatomy
                .passage_radius_m
                .max(config.station_anatomy.passage_radius_m);
            merged.station_anatomy.station_track_radius_m = merged
                .station_anatomy
                .station_track_radius_m
                .max(config.station_anatomy.station_track_radius_m);
            merged.station_anatomy.station_name_radius_m = merged
                .station_anatomy
                .station_name_radius_m
                .max(config.station_anatomy.station_name_radius_m);
            merged.station_anatomy.max_osm_name_lookup_m = merged
                .station_anatomy
                .max_osm_name_lookup_m
                .max(config.station_anatomy.max_osm_name_lookup_m);
        }
        merged
    }

    /// Validates invariants across all config fields, catching misconfigurations and tag collisions early.
    pub fn validate(&self, target: &str) -> MatcherResult<()> {
        let check_positive = |name: &str, value: f64| -> MatcherResult<()> {
            if !value.is_finite() || value <= 0.0 {
                return Err(MatcherError::config(
                    target,
                    format!("{name} must be finite and > 0 (got {value})"),
                ));
            }
            Ok(())
        };
        let check_non_negative = |name: &str, value: f64| -> MatcherResult<()> {
            if !value.is_finite() || value < 0.0 {
                return Err(MatcherError::config(
                    target,
                    format!("{name} must be finite and >= 0 (got {value})"),
                ));
            }
            Ok(())
        };

        check_positive("sample_step_m", self.sample_step_m)?;
        check_non_negative("bbox_margin_deg", self.bbox_margin_deg)?;
        check_positive("routing.path_budget_factor", self.routing.path_budget_factor)?;
        check_positive("routing.hmm_emission_sigma_m", self.routing.hmm_emission_sigma_m)?;
        check_positive("routing.hmm_transition_beta_m", self.routing.hmm_transition_beta_m)?;
        check_non_negative(
            "stop_matching.name_and_code_radius_m",
            self.stop_matching.name_and_code_radius_m,
        )?;
        check_non_negative(
            "stop_merging.merge_same_name_radius_m",
            self.stop_merging.merge_same_name_radius_m,
        )?;
        check_non_negative(
            "stop_merging.related_stop_link_radius_m",
            self.stop_merging.related_stop_link_radius_m,
        )?;
        check_positive(
            "station_anatomy.station_name_radius_m",
            self.station_anatomy.station_name_radius_m,
        )?;

        if self.routing.candidate_limit == 0 {
            return Err(MatcherError::config(
                target,
                "routing.candidate_limit must be >= 1",
            ));
        }
        if self.stop_names.trailing_code_min_digits == 0 {
            return Err(MatcherError::config(
                target,
                "stop_names.trailing_code_min_digits must be >= 1",
            ));
        }

        let mut railway_owners: std::collections::HashMap<&str, TransitMode> =
            std::collections::HashMap::new();
        for (mode, rule) in self.modes.iter() {
            if rule.stop_placement.is_empty() {
                return Err(MatcherError::config(
                    target,
                    format!("modes.{}.stop_placement must not be empty", mode.as_str()),
                ));
            }
            check_positive(
                &format!("modes.{}.max_path_snap_m", mode.as_str()),
                rule.max_path_snap_m,
            )?;
            check_positive(
                &format!("modes.{}.max_stop_snap_m", mode.as_str()),
                rule.max_stop_snap_m,
            )?;
            check_positive(
                &format!("modes.{}.max_stop_osm_feature_m", mode.as_str()),
                rule.max_stop_osm_feature_m,
            )?;
            for tag in &rule.osm_railway_tags {
                if let Some(previous_mode) = railway_owners.insert(tag.as_str(), mode) {
                    return Err(MatcherError::config(
                        target,
                        format!(
                            "duplicate OSM railway tag '{tag}' claimed by both '{}' and '{}' (causes mode shadowing)",
                            previous_mode.as_str(),
                            mode.as_str()
                        ),
                    ));
                }
            }
        }

        Ok(())
    }

    /// Computes a sorted list of `(field_path, default_value, current_value)` differences
    /// against `MatchConfig::default()` for CLI `config diff`.
    pub fn diff_from_default(&self) -> Vec<(String, serde_json::Value, serde_json::Value)> {
        let base = serde_json::to_value(Self::default()).expect("MatchConfig serializes");
        let current = serde_json::to_value(self).expect("MatchConfig serializes");
        let mut diffs = Vec::new();
        collect_json_diffs("", &base, &current, &mut diffs);
        diffs.sort_by(|left, right| left.0.cmp(&right.0));
        diffs
    }
}

fn collect_json_diffs(
    prefix: &str,
    base: &serde_json::Value,
    current: &serde_json::Value,
    diffs: &mut Vec<(String, serde_json::Value, serde_json::Value)>,
) {
    if base == current {
        return;
    }
    match (base, current) {
        (serde_json::Value::Object(base_map), serde_json::Value::Object(current_map)) => {
            for (key, current_value) in current_map {
                let path = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                match base_map.get(key) {
                    Some(base_value) => collect_json_diffs(&path, base_value, current_value, diffs),
                    None => diffs.push((path, serde_json::Value::Null, current_value.clone())),
                }
            }
        }
        _ => diffs.push((prefix.to_string(), base.clone(), current.clone())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_validates_and_has_disjoint_railway_tags() {
        let config = MatchConfig::default();
        config
            .validate("default")
            .expect("default config must validate");
        assert_eq!(config.osm_railway_mode("rail"), Some(TransitMode::Rail));
        assert_eq!(
            config.osm_railway_mode("monorail"),
            Some(TransitMode::Monorail)
        );
        assert_eq!(
            config.osm_railway_mode("funicular"),
            Some(TransitMode::Funicular)
        );
        assert_eq!(config.osm_railway_mode("tram"), Some(TransitMode::Tram));
        assert_eq!(config.osm_railway_mode("subway"), Some(TransitMode::Subway));
    }

    #[test]
    fn validate_catches_duplicate_railway_tags_and_invalid_bounds() {
        let mut config = MatchConfig::default();
        config.modes.rail.osm_railway_tags.push("monorail".into());
        let error = config.validate("dup_test").unwrap_err();
        assert!(error.to_string().contains("duplicate OSM railway tag"));

        let bad_step = MatchConfig {
            sample_step_m: 0.0,
            ..Default::default()
        };
        assert!(bad_step.validate("zero_step").is_err());

        let mut bad_nan = MatchConfig::default();
        bad_nan.routing.hmm_emission_sigma_m = f64::NAN;
        assert!(bad_nan.validate("nan_sigma").is_err());

        let mut empty_placement = MatchConfig::default();
        empty_placement.modes.bus.stop_placement.clear();
        assert!(empty_placement.validate("empty_placement").is_err());
    }

    #[test]
    fn gtfs_route_mode_maps_standard_and_extended_modes() {
        let config = MatchConfig::default();
        assert_eq!(config.gtfs_route_mode(0), Some(TransitMode::Tram));
        assert_eq!(config.gtfs_route_mode(1), Some(TransitMode::Subway));
        assert_eq!(config.gtfs_route_mode(2), Some(TransitMode::Rail));
        assert_eq!(config.gtfs_route_mode(109), Some(TransitMode::Rail));
        assert_eq!(config.gtfs_route_mode(3), Some(TransitMode::Bus));
        assert_eq!(config.gtfs_route_mode(4), Some(TransitMode::Ferry));
        assert_eq!(config.gtfs_route_mode(5), Some(TransitMode::CableTram));
        assert_eq!(config.gtfs_route_mode(6), Some(TransitMode::AerialLift));
        assert_eq!(config.gtfs_route_mode(7), Some(TransitMode::Funicular));
        assert_eq!(config.gtfs_route_mode(11), Some(TransitMode::Trolleybus));
        assert_eq!(config.gtfs_route_mode(12), Some(TransitMode::Monorail));
        assert_eq!(config.gtfs_route_mode(405), Some(TransitMode::Monorail));

        let mut rail_only = MatchConfig::default();
        rail_only.set_included_modes(NON_ROAD_TRANSIT_MODES);
        assert_eq!(rail_only.gtfs_route_mode(3), None);
        assert_eq!(rail_only.gtfs_route_mode(11), None);
        assert_eq!(rail_only.gtfs_route_mode(2), Some(TransitMode::Rail));
    }

    #[test]
    fn diff_from_default_reports_only_changed_fields() {
        let mut config = MatchConfig::default();
        assert!(config.diff_from_default().is_empty());
        config.modes.rail.max_stop_osm_feature_m = 250.0;
        let diffs = config.diff_from_default();
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].0, "modes.rail.max_stop_osm_feature_m");
    }
}

