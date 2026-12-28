use std::fmt;

use transit_registry::stops::StopPlacement;
use transit_registry::{OsmId, TransitMode};

use super::{MatchConfig, NamePolicy};

/// Identifies which stage, override, or hook produced a [`StopPlacementMatch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopPlacementReason {
    CascadeOsmStationExact,
    CascadeOsmPlatformCenter,
    CascadeOsmPlatformNameAndCode,
    CascadeOsmStopNode,
    CascadeOsmStopNodeNameAndCode,
    CascadeOsmStopNodeCenteredOnPlatform,
    CascadeOsmWaySnap,
    CascadeGtfsOriginal,
    OverridePinStop,
    OverridePinStopPoint,
    OsmLookupByTag,
    OsmLookupByPlatformRef,
    OsmLookupById,
    Hook(&'static str),
    Unmatched,
}

impl fmt::Display for StopPlacementReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CascadeOsmStationExact => formatter.write_str("cascade:osm_station_exact"),
            Self::CascadeOsmPlatformCenter => formatter.write_str("cascade:osm_platform_center"),
            Self::CascadeOsmPlatformNameAndCode => {
                formatter.write_str("cascade:osm_platform_name_and_code")
            }
            Self::CascadeOsmStopNode => formatter.write_str("cascade:osm_stop_node"),
            Self::CascadeOsmStopNodeNameAndCode => {
                formatter.write_str("cascade:osm_stop_node_name_and_code")
            }
            Self::CascadeOsmStopNodeCenteredOnPlatform => {
                formatter.write_str("cascade:osm_stop_node_centered_on_platform")
            }
            Self::CascadeOsmWaySnap => formatter.write_str("cascade:osm_way_snap"),
            Self::CascadeGtfsOriginal => formatter.write_str("cascade:gtfs_original"),
            Self::OverridePinStop => formatter.write_str("override:pin_stop"),
            Self::OverridePinStopPoint => formatter.write_str("override:pin_stop_point"),
            Self::OsmLookupByTag => formatter.write_str("osm_lookup:tag"),
            Self::OsmLookupByPlatformRef => formatter.write_str("osm_lookup:platform_ref"),
            Self::OsmLookupById => formatter.write_str("osm_lookup:id"),
            Self::Hook(name) => write!(formatter, "hook:{name}"),
            Self::Unmatched => formatter.write_str("unmatched"),
        }
    }
}

/// Result of placing a GTFS stop onto an OSM feature.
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
    pub reason: StopPlacementReason,
    /// When `true`, suppresses `AllStationPlatforms*` expansion so the stop stays linked solely
    /// to `osm_platform_id`.
    pub pin_single_platform: bool,
}

/// Read-only OSM lookup interface exposed to [`FeedHooks::resolve_stop_override`].
pub trait OsmLookupView {
    /// Looks up a stop node or platform by an exact OSM tag key/value within `max_distance_m`.
    fn find_by_tag(
        &self,
        point: [f64; 2],
        mode: TransitMode,
        tag_key: &str,
        tag_value: &str,
        max_distance_m: f64,
        config: &MatchConfig,
    ) -> Option<StopPlacementMatch>;

    /// Looks up a mode-compatible OSM platform whose `ref`, `local_ref`, or `name` matches
    /// `ref_or_name` (case-insensitive) within `max_distance_m`.
    fn find_platform_by_ref_or_name(
        &self,
        point: [f64; 2],
        mode: TransitMode,
        ref_or_name: &str,
        max_distance_m: f64,
        config: &MatchConfig,
    ) -> Option<StopPlacementMatch>;

    /// Resolves a specific [`OsmId`] (station node, stop node, or way/relation platform)
    /// into a [`StopPlacementMatch`].
    fn resolve_osm_id(&self, point: [f64; 2], osm_id: OsmId) -> Option<StopPlacementMatch>;
}

/// Context passed to [`FeedHooks::resolve_stop_override`].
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

/// Context passed to [`FeedHooks::adjust_candidate_score`] for custom tie-breaking.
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

/// Raw GTFS route fields passed to [`FeedHooks::classify_route_mode`].
#[derive(Debug, Clone)]
pub struct RawRouteInfo<'a> {
    pub route_id: &'a str,
    pub agency_id: &'a str,
    pub route_short_name: &'a str,
    pub route_long_name: &'a str,
    pub route_type: i32,
}

/// Mutable GTFS stop fields passed to [`FeedHooks::adjust_gtfs_stop`].
#[derive(Debug)]
pub struct MutableGtfsStop<'a> {
    pub stop_id: &'a str,
    pub stop_name: &'a mut String,
    pub stop_code: &'a mut String,
    pub platform_code: &'a mut String,
    pub parent_station: &'a mut String,
    pub stop_lat: &'a mut f64,
    pub stop_lng: &'a mut f64,
}

/// Operator-specific matching hooks for feeds with custom classification, naming, or OSM lookup logic.
///
/// Evaluated after [`crate::config::CrossFeedRules`] and [`crate::config::FeedOverrides`],
/// and before the default [`MatchConfig`] + [`NamePolicy`] pipeline.
pub trait FeedHooks: Send + Sync {
    /// Identifier for this hook implementation (displayed by `config show`).
    fn name(&self) -> &'static str;

    /// Descriptions of the active custom rules implemented by this hook.
    fn rules(&self) -> &[&'static str];

    /// Custom GTFS `route_type` / agency / short-name classification.
    /// Returning `Some(mode)` overrides `config.gtfs_route_mode`; returning `None` falls through.
    fn classify_route_mode(
        &self,
        _route: &RawRouteInfo<'_>,
        _config: &MatchConfig,
    ) -> Option<Option<TransitMode>> {
        None
    }

    /// In-place adjustment or filtering of a GTFS stop before matching. Return `false` to drop it.
    fn adjust_gtfs_stop(&self, _stop: &mut MutableGtfsStop<'_>, _mode: TransitMode) -> bool {
        true
    }

    /// Custom stop-group key override. Returning `None` falls through to [`NamePolicy::stop_group_key`].
    fn stop_group_key_override(
        &self,
        _clean_name: &str,
        _parent_station: Option<&str>,
        _names: &NamePolicy,
        _config: &MatchConfig,
    ) -> Option<String> {
        None
    }

    /// Custom stop-to-OSM resolution. Returning `None` falls through to the standard placement cascade.
    fn resolve_stop_override(
        &self,
        _context: &StopResolveContext<'_>,
    ) -> Option<StopPlacementMatch> {
        None
    }

    /// Custom score adjustment (meters; lower is better) for spatial OSM candidates.
    fn adjust_candidate_score(&self, _context: &StopCandidateContext<'_>, base_score: f64) -> f64 {
        base_score
    }

    /// Optional route shape repair or filtering before map-matching. Return `None` to keep `raw_points`.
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

    /// Scores a candidate OSM station anchor for a platform, passage, or exit (lower is better).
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
