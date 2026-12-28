use transit_registry::stops::StopPlacement;
use transit_registry::{OsmId, TransitMode};

use super::{MatchConfig, NamePolicy};

/// Named result of placing a GTFS stop onto an OSM feature (replaces the old 8-tuple).
#[derive(Debug, Clone)]
pub struct StopPlacementMatch {
    pub point: [f64; 2],
    pub placement: StopPlacement,
    pub osm_id: Option<OsmId>,
    pub osm_platform_id: Option<OsmId>,
    pub osm_name: Option<String>,
    pub level: Option<String>,
    pub layer: Option<i8>,
    pub snap_distance_m: f64,
    pub reason: &'static str,
    /// When `true`, suppresses `AllStationPlatforms*` expansion so the stop stays linked solely
    /// to `osm_platform_id` (used for explicit platform-level stops like `"Warszawa Zachodnia (Peron 9)"`).
    pub pin_single_platform: bool,
}

/// Stable read-only OSM lookup facade exposed to [`FeedHooks::resolve_stop_override`]
/// without leaking internal R-Tree layouts.
pub trait OsmLookupView {
    /// Looks up a stop node or platform by an exact OSM tag key/value (e.g. `("ref:HSL", "H0238")`
    /// or `("gtfs:stop_id", "701301")`) within `max_dist_m` of `point`.
    fn find_by_tag(
        &self,
        point: [f64; 2],
        mode: TransitMode,
        tag_key: &str,
        tag_value: &str,
        max_dist_m: f64,
        config: &MatchConfig,
    ) -> Option<StopPlacementMatch>;

    /// Looks up a mode-compatible OSM platform whose `ref`, `local_ref`, or `name` matches
    /// `ref_or_name` (case-insensitive) within `max_dist_m` of `point`.
    fn find_platform_by_ref_or_name(
        &self,
        point: [f64; 2],
        mode: TransitMode,
        ref_or_name: &str,
        max_dist_m: f64,
        config: &MatchConfig,
    ) -> Option<StopPlacementMatch>;

    /// Resolves a specific typed [`OsmId`] (station node, stop node, or way/relation platform)
    /// directly into a [`StopPlacementMatch`].
    fn resolve_osm_id(&self, point: [f64; 2], osm_id: OsmId) -> Option<StopPlacementMatch>;
}

/// Context passed into [`FeedHooks::resolve_stop_override`].
pub struct StopResolveContext<'a> {
    pub feed_id: &'a str,
    pub gtfs_stop_id: &'a str,
    pub raw_name: &'a str,
    pub clean_name: &'a str,
    pub clean_code: Option<&'a str>,
    pub parent_station: Option<&'a str>,
    pub mode: TransitMode,
    pub gtfs_point: [f64; 2],
    pub config: &'a MatchConfig,
    pub names: &'a NamePolicy,
    pub osm: &'a dyn OsmLookupView,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopCandidateKind {
    StationNode,
    Platform,
    StopNode,
}

/// Context passed into [`FeedHooks::adjust_candidate_score`] for custom tie-breaking.
pub struct StopCandidateContext<'a> {
    pub kind: StopCandidateKind,
    pub osm_id: OsmId,
    pub osm_name: Option<&'a str>,
    pub osm_ref: Option<&'a str>,
    pub gtfs_stop_id: &'a str,
    pub clean_name: &'a str,
    pub clean_code: Option<&'a str>,
    pub mode: TransitMode,
    pub distance_m: f64,
}

/// Minimal raw route metadata exposed to [`FeedHooks::classify_route_mode`].
#[derive(Debug, Clone)]
pub struct RawRouteInfo<'a> {
    pub route_id: &'a str,
    pub agency_id: &'a str,
    pub route_short_name: &'a str,
    pub route_long_name: &'a str,
    pub route_type: i32,
}

/// Minimal raw stop metadata exposed to [`FeedHooks::adjust_gtfs_stop`].
#[derive(Debug)]
pub struct MutableGtfsStop<'a> {
    pub stop_id: &'a str,
    pub stop_name: &'a mut String,
    pub stop_code: &'a mut String,
    pub platform_code: &'a mut String,
    pub parent_station: &'a mut String,
    pub stop_lat: &'a mut f64,
    pub stop_lon: &'a mut f64,
}

/// Slim, focused Rust escape hatch for operator-specific quirks that cannot be expressed
/// with [`MatchConfig`], [`NamePolicy`], or [`crate::config::FeedOverrides`].
///
/// Precedence contract:
/// 1. `CrossFeedRules` & `FeedOverrides` (exact one-off pins/skips)
/// 2. `FeedHooks` (custom Rust logic)
/// 3. `MatchConfig` + `NamePolicy` (standard engine)
///
/// `name()` and `rules()` are intentionally **required** so every custom hook self-documents
/// in `transit-matcher config show` and `config diff`.
pub trait FeedHooks: Send + Sync {
    /// Unique identifier for this hook implementation (printed by CLI).
    fn name(&self) -> &'static str;

    /// Required list of human-readable descriptions of every active custom rule.
    fn rules(&self) -> &[&'static str];

    /// Optional custom GTFS `route_type` / agency / short-name classification.
    /// Returning `Some(opt_mode)` overrides `config.gtfs_route_mode`; returning `None` falls through.
    fn classify_route_mode(
        &self,
        _route: &RawRouteInfo<'_>,
        _config: &MatchConfig,
    ) -> Option<Option<TransitMode>> {
        None
    }

    /// Optional in-place cleanup/filtering of a GTFS stop before matching. Return `false` to drop it.
    fn adjust_gtfs_stop(&self, _stop: &mut MutableGtfsStop<'_>, _mode: TransitMode) -> bool {
        true
    }

    /// Optional custom stop-group key (e.g. Finnish genitive `'n'` stripping in Helsinki).
    /// Returning `None` falls through to [`NamePolicy::stop_group_key`].
    fn stop_group_key_override(
        &self,
        _clean_name: &str,
        _parent_station: Option<&str>,
        _names: &NamePolicy,
        _config: &MatchConfig,
    ) -> Option<String> {
        None
    }

    /// Optional custom stop-to-OSM resolution (e.g. matching agency tags like `ref:HSL`).
    /// Returning `None` falls through to the standard placement cascade.
    fn resolve_stop_override(&self, _ctx: &StopResolveContext<'_>) -> Option<StopPlacementMatch> {
        None
    }

    /// Optional custom score adjustment (meters; lower is better) for spatial OSM candidates.
    fn adjust_candidate_score(&self, _ctx: &StopCandidateContext<'_>, base_score: f64) -> f64 {
        base_score
    }

    /// Optional route shape repair/filtering before map-matching. Return `None` to keep `raw_points`.
    fn adjust_route_shape(
        &self,
        _route_id: &str,
        _route_short_name: &str,
        _mode: TransitMode,
        _raw_points: &[[f64; 2]],
    ) -> Option<Vec<[f64; 2]>> {
        None
    }
}

/// Country- or region-level hooks applied during shared OSM anatomy assembly.
pub trait RegionHooks: Send + Sync {
    fn name(&self) -> &'static str;
    fn rules(&self) -> &[&'static str];

    /// Scores a candidate OSM station anchor for a platform/passage/exit (lower is better).
    fn score_station_anchor(
        &self,
        _feature_name: Option<&str>,
        _anchor_name: &str,
        distance_m: f64,
    ) -> f64 {
        distance_m
    }
}

pub struct DefaultFeedHooks;

impl FeedHooks for DefaultFeedHooks {
    fn name(&self) -> &'static str {
        "default"
    }

    fn rules(&self) -> &[&'static str] {
        &[]
    }
}

pub struct DefaultRegionHooks;

impl RegionHooks for DefaultRegionHooks {
    fn name(&self) -> &'static str {
        "default"
    }

    fn rules(&self) -> &[&'static str] {
        &[]
    }
}

pub static DEFAULT_FEED_HOOKS: DefaultFeedHooks = DefaultFeedHooks;
pub static DEFAULT_REGION_HOOKS: DefaultRegionHooks = DefaultRegionHooks;
