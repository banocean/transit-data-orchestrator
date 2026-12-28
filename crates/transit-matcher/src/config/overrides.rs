use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::{Deserialize, Serialize};
use transit_registry::platforms::PlatformModes;
use transit_registry::{OsmId, TransitMode, WayDir};

use crate::geo::dist_m;

/// Lock-free hit counter attached to every override rule so stale overrides are reported
/// automatically after a build without contention inside parallel matching loops.
#[derive(Debug, Default)]
pub struct HitCounter(Arc<AtomicUsize>);

impl Clone for HitCounter {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl HitCounter {
    pub fn new() -> Self {
        Self(Arc::new(AtomicUsize::new(0)))
    }

    #[inline]
    pub fn record_hit(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn hits(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }

    pub fn reset(&self) {
        self.0.store(0, Ordering::Relaxed);
    }
}

/// Stable selector matching a GTFS stop even when an agency churns raw `stop_id`s nightly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum StopSelector {
    /// Exact GTFS `stop_id`.
    Id { id: String },
    /// Case-insensitive GTFS `stop_code` / `platform_code`.
    Code { code: String },
    /// Case-insensitive GTFS `stop_name` (exact trimmed match).
    Name { name: String },
    /// Case-insensitive GTFS `stop_name` combined with `TransitMode`.
    NameAndMode { name: String, mode: TransitMode },
    /// Case-insensitive GTFS `stop_name` within `radius_m` of a WGS84 anchor `[lng, lat]`.
    NameNear {
        name: String,
        near: [f64; 2],
        radius_m: f64,
    },
}

impl StopSelector {
    pub fn id(id: impl Into<String>) -> Self {
        Self::Id { id: id.into() }
    }

    pub fn code(code: impl Into<String>) -> Self {
        Self::Code { code: code.into() }
    }

    pub fn name(name: impl Into<String>) -> Self {
        Self::Name { name: name.into() }
    }

    pub fn name_mode(name: impl Into<String>, mode: TransitMode) -> Self {
        Self::NameAndMode {
            name: name.into(),
            mode,
        }
    }

    pub fn name_near(name: impl Into<String>, near: [f64; 2], radius_m: f64) -> Self {
        Self::NameNear {
            name: name.into(),
            near,
            radius_m,
        }
    }

    pub fn matches(
        &self,
        stop_id: &str,
        stop_name: &str,
        stop_code: Option<&str>,
        mode: TransitMode,
        point: [f64; 2],
    ) -> bool {
        match self {
            Self::Id { id } => stop_id == id,
            Self::Code { code } => stop_code.is_some_and(|c| c.trim().eq_ignore_ascii_case(code)),
            Self::Name { name } => stop_name.trim().eq_ignore_ascii_case(name),
            Self::NameAndMode {
                name,
                mode: target_mode,
            } => mode == *target_mode && stop_name.trim().eq_ignore_ascii_case(name),
            Self::NameNear {
                name,
                near,
                radius_m,
            } => stop_name.trim().eq_ignore_ascii_case(name) && dist_m(point, *near) <= *radius_m,
        }
    }
}

impl fmt::Display for StopSelector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Id { id } => write!(f, "stop_id={id:?}"),
            Self::Code { code } => write!(f, "stop_code={code:?}"),
            Self::Name { name } => write!(f, "stop_name={name:?}"),
            Self::NameAndMode { name, mode } => {
                write!(f, "stop_name={name:?} mode={}", mode.as_str())
            }
            Self::NameNear {
                name,
                near,
                radius_m,
            } => write!(
                f,
                "stop_name={name:?} near=[{:.5},{:.5}] r={radius_m:.0}m",
                near[0], near[1]
            ),
        }
    }
}

/// Stable selector matching a GTFS route or agency (survives nightly `route_id` / `shape_id` churn).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum RouteSelector {
    /// Exact GTFS `route_id`.
    Id { id: String },
    /// Case-insensitive `route_short_name`.
    ShortName { short_name: String },
    /// Case-insensitive `route_short_name` + `TransitMode`.
    ShortNameAndMode {
        short_name: String,
        mode: TransitMode,
    },
    /// Exact GTFS `agency_id` (case-insensitive).
    Agency { agency_id: String },
    /// Exact GTFS `shape_id`.
    ShapeId { shape_id: String },
}

impl RouteSelector {
    pub fn id(id: impl Into<String>) -> Self {
        Self::Id { id: id.into() }
    }

    pub fn short_name(short_name: impl Into<String>) -> Self {
        Self::ShortName {
            short_name: short_name.into(),
        }
    }

    pub fn short_name_mode(short_name: impl Into<String>, mode: TransitMode) -> Self {
        Self::ShortNameAndMode {
            short_name: short_name.into(),
            mode,
        }
    }

    pub fn agency(agency_id: impl Into<String>) -> Self {
        Self::Agency {
            agency_id: agency_id.into(),
        }
    }

    pub fn shape_id(shape_id: impl Into<String>) -> Self {
        Self::ShapeId {
            shape_id: shape_id.into(),
        }
    }

    pub fn matches_route(
        &self,
        route_id: &str,
        short_name: &str,
        agency_id: &str,
        mode: Option<TransitMode>,
    ) -> bool {
        match self {
            Self::Id { id } => route_id == id,
            Self::ShortName { short_name: target } => short_name.trim().eq_ignore_ascii_case(target),
            Self::ShortNameAndMode {
                short_name: target,
                mode: target_mode,
            } => mode == Some(*target_mode) && short_name.trim().eq_ignore_ascii_case(target),
            Self::Agency { agency_id: target } => {
                !agency_id.is_empty() && agency_id.trim().eq_ignore_ascii_case(target)
            }
            Self::ShapeId { .. } => false,
        }
    }

    pub fn matches_shape(&self, shape_id: &str) -> bool {
        matches!(self, Self::ShapeId { shape_id: target } if target == shape_id)
    }
}

impl fmt::Display for RouteSelector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Id { id } => write!(f, "route_id={id:?}"),
            Self::ShortName { short_name } => write!(f, "route_short_name={short_name:?}"),
            Self::ShortNameAndMode { short_name, mode } => {
                write!(f, "route_short_name={short_name:?} mode={}", mode.as_str())
            }
            Self::Agency { agency_id } => write!(f, "agency_id={agency_id:?}"),
            Self::ShapeId { shape_id } => write!(f, "shape_id={shape_id:?}"),
        }
    }
}

/// Identifies a stop in a specific feed for cross-feed rules.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StopRef {
    pub feed_id: String,
    pub selector: StopSelector,
}

impl StopRef {
    pub fn new(feed_id: impl Into<String>, selector: StopSelector) -> Self {
        Self {
            feed_id: feed_id.into(),
            selector,
        }
    }
}

impl fmt::Display for StopRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}({})", self.feed_id, self.selector)
    }
}

/// A tracked one-off override rule with a hit counter for automatic stale detection.
#[derive(Debug, Clone, Serialize)]
pub struct TrackedRule<T> {
    pub rule: T,
    #[serde(skip)]
    hits: HitCounter,
}

impl<T> TrackedRule<T> {
    pub fn new(rule: T) -> Self {
        Self {
            rule,
            hits: HitCounter::new(),
        }
    }

    #[inline]
    pub fn record_hit(&self) {
        self.hits.record_hit();
    }

    #[inline]
    pub fn hits(&self) -> usize {
        self.hits.hits()
    }

    pub fn reset(&self) {
        self.hits.reset();
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct StopPinRule {
    pub selector: StopSelector,
    pub osm_id: OsmId,
}

#[derive(Debug, Clone, Serialize)]
pub struct StopPointPinRule {
    pub selector: StopSelector,
    pub point: [f64; 2],
}

#[derive(Debug, Clone, Serialize)]
pub struct StopStringRule {
    pub selector: StopSelector,
    pub value: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RouteModeRule {
    pub selector: RouteSelector,
    pub mode: TransitMode,
}

#[derive(Debug, Clone, Serialize)]
pub struct StopPairRule {
    pub left: StopSelector,
    pub right: StopSelector,
}

/// Structured, self-documenting one-off overrides scoped to a single GTFS feed.
///
/// Every entry is tracked for stale-override detection and rendered by `transit-matcher config show`.
#[derive(Debug, Clone, Default, Serialize)]
pub struct FeedOverrides {
    pub pin_stops: Vec<TrackedRule<StopPinRule>>,
    pub pin_stop_points: Vec<TrackedRule<StopPointPinRule>>,
    pub override_stop_coords: Vec<TrackedRule<StopPointPinRule>>,
    pub override_stop_names: Vec<TrackedRule<StopStringRule>>,
    pub override_stop_codes: Vec<TrackedRule<StopStringRule>>,
    pub ignore_stops: Vec<TrackedRule<StopSelector>>,
    pub ignore_routes: Vec<TrackedRule<RouteSelector>>,
    pub override_route_modes: Vec<TrackedRule<RouteModeRule>>,
    pub ignore_shapes: Vec<TrackedRule<RouteSelector>>,
    pub raw_gtfs_shapes: Vec<TrackedRule<RouteSelector>>,
    pub forbid_stop_merges: Vec<TrackedRule<StopPairRule>>,
    pub force_stop_merges: Vec<TrackedRule<StopPairRule>>,
}

impl FeedOverrides {
    pub fn is_empty(&self) -> bool {
        self.pin_stops.is_empty()
            && self.pin_stop_points.is_empty()
            && self.override_stop_coords.is_empty()
            && self.override_stop_names.is_empty()
            && self.override_stop_codes.is_empty()
            && self.ignore_stops.is_empty()
            && self.ignore_routes.is_empty()
            && self.override_route_modes.is_empty()
            && self.ignore_shapes.is_empty()
            && self.raw_gtfs_shapes.is_empty()
            && self.forbid_stop_merges.is_empty()
            && self.force_stop_merges.is_empty()
    }

    pub fn pin_stop(&mut self, selector: StopSelector, osm_id: OsmId) -> &mut Self {
        self.pin_stops
            .push(TrackedRule::new(StopPinRule { selector, osm_id }));
        self
    }

    pub fn pin_stop_point(&mut self, selector: StopSelector, point: [f64; 2]) -> &mut Self {
        self.pin_stop_points
            .push(TrackedRule::new(StopPointPinRule { selector, point }));
        self
    }

    pub fn override_stop_coords(&mut self, selector: StopSelector, point: [f64; 2]) -> &mut Self {
        self.override_stop_coords
            .push(TrackedRule::new(StopPointPinRule { selector, point }));
        self
    }

    pub fn override_stop_name(
        &mut self,
        selector: StopSelector,
        name: impl Into<String>,
    ) -> &mut Self {
        self.override_stop_names
            .push(TrackedRule::new(StopStringRule {
                selector,
                value: name.into(),
            }));
        self
    }

    pub fn override_stop_code(
        &mut self,
        selector: StopSelector,
        code: impl Into<String>,
    ) -> &mut Self {
        self.override_stop_codes
            .push(TrackedRule::new(StopStringRule {
                selector,
                value: code.into(),
            }));
        self
    }

    pub fn ignore_stop(&mut self, selector: StopSelector) -> &mut Self {
        self.ignore_stops.push(TrackedRule::new(selector));
        self
    }

    pub fn ignore_route(&mut self, selector: RouteSelector) -> &mut Self {
        self.ignore_routes.push(TrackedRule::new(selector));
        self
    }

    pub fn ignore_agency(&mut self, agency_id: impl Into<String>) -> &mut Self {
        self.ignore_routes
            .push(TrackedRule::new(RouteSelector::agency(agency_id)));
        self
    }

    pub fn override_route_mode(&mut self, selector: RouteSelector, mode: TransitMode) -> &mut Self {
        self.override_route_modes
            .push(TrackedRule::new(RouteModeRule { selector, mode }));
        self
    }

    pub fn ignore_shape(&mut self, selector: RouteSelector) -> &mut Self {
        self.ignore_shapes.push(TrackedRule::new(selector));
        self
    }

    pub fn use_raw_gtfs_shape(&mut self, selector: RouteSelector) -> &mut Self {
        self.raw_gtfs_shapes.push(TrackedRule::new(selector));
        self
    }

    pub fn forbid_stop_merge(&mut self, left: StopSelector, right: StopSelector) -> &mut Self {
        self.forbid_stop_merges
            .push(TrackedRule::new(StopPairRule { left, right }));
        self
    }

    pub fn force_stop_merge(&mut self, left: StopSelector, right: StopSelector) -> &mut Self {
        self.force_stop_merges
            .push(TrackedRule::new(StopPairRule { left, right }));
        self
    }

    pub fn is_route_ignored(
        &self,
        route_id: &str,
        short_name: &str,
        agency_id: &str,
        mode: Option<TransitMode>,
    ) -> bool {
        if let Some(entry) = self
            .ignore_routes
            .iter()
            .find(|r| r.rule.matches_route(route_id, short_name, agency_id, mode))
        {
            entry.record_hit();
            return true;
        }
        false
    }

    pub fn route_mode_override(
        &self,
        route_id: &str,
        short_name: &str,
        agency_id: &str,
        default_mode: Option<TransitMode>,
    ) -> Option<TransitMode> {
        self.override_route_modes
            .iter()
            .find(|r| {
                r.rule
                    .selector
                    .matches_route(route_id, short_name, agency_id, default_mode)
            })
            .map(|r| {
                r.record_hit();
                r.rule.mode
            })
    }

    pub fn is_shape_ignored(
        &self,
        route_id: &str,
        short_name: &str,
        agency_id: &str,
        shape_id: &str,
        mode: Option<TransitMode>,
    ) -> bool {
        if let Some(entry) = self.ignore_shapes.iter().find(|r| {
            r.rule.matches_shape(shape_id)
                || r.rule.matches_route(route_id, short_name, agency_id, mode)
        }) {
            entry.record_hit();
            return true;
        }
        false
    }

    pub fn uses_raw_gtfs_shape(
        &self,
        route_id: &str,
        short_name: &str,
        agency_id: &str,
        shape_id: &str,
        mode: Option<TransitMode>,
    ) -> bool {
        if let Some(entry) = self.raw_gtfs_shapes.iter().find(|r| {
            r.rule.matches_shape(shape_id)
                || r.rule.matches_route(route_id, short_name, agency_id, mode)
        }) {
            entry.record_hit();
            return true;
        }
        false
    }

    pub fn is_stop_ignored(
        &self,
        stop_id: &str,
        stop_name: &str,
        stop_code: Option<&str>,
        mode: TransitMode,
        point: [f64; 2],
    ) -> bool {
        if let Some(entry) = self
            .ignore_stops
            .iter()
            .find(|r| r.rule.matches(stop_id, stop_name, stop_code, mode, point))
        {
            entry.record_hit();
            return true;
        }
        false
    }

    pub fn stop_coords_override(
        &self,
        stop_id: &str,
        stop_name: &str,
        stop_code: Option<&str>,
        mode: TransitMode,
        point: [f64; 2],
    ) -> Option<[f64; 2]> {
        self.override_stop_coords
            .iter()
            .find(|r| {
                r.rule
                    .selector
                    .matches(stop_id, stop_name, stop_code, mode, point)
            })
            .map(|r| {
                r.record_hit();
                r.rule.point
            })
    }

    pub fn stop_name_override(
        &self,
        stop_id: &str,
        stop_name: &str,
        stop_code: Option<&str>,
        mode: TransitMode,
        point: [f64; 2],
    ) -> Option<&str> {
        self.override_stop_names
            .iter()
            .find(|r| {
                r.rule
                    .selector
                    .matches(stop_id, stop_name, stop_code, mode, point)
            })
            .map(|r| {
                r.record_hit();
                r.rule.value.as_str()
            })
    }

    pub fn stop_code_override(
        &self,
        stop_id: &str,
        stop_name: &str,
        stop_code: Option<&str>,
        mode: TransitMode,
        point: [f64; 2],
    ) -> Option<&str> {
        self.override_stop_codes
            .iter()
            .find(|r| {
                r.rule
                    .selector
                    .matches(stop_id, stop_name, stop_code, mode, point)
            })
            .map(|r| {
                r.record_hit();
                r.rule.value.as_str()
            })
    }

    /// Finds a matching `pin_stop` rule WITHOUT recording a hit yet — callers should invoke
    /// `entry.record_hit()` only after the pinned `OsmId` actually resolves in OSM so deleted
    /// upstream OSM IDs are caught by stale-override detection.
    pub fn match_pin_stop_rule(
        &self,
        stop_id: &str,
        raw_name: &str,
        clean_name: &str,
        stop_code: Option<&str>,
        mode: TransitMode,
        point: [f64; 2],
    ) -> Option<&TrackedRule<StopPinRule>> {
        self.pin_stops.iter().find(|r| {
            r.rule
                .selector
                .matches(stop_id, raw_name, stop_code, mode, point)
                || r.rule
                    .selector
                    .matches(stop_id, clean_name, stop_code, mode, point)
        })
    }

    pub fn pin_stop_point_override(
        &self,
        stop_id: &str,
        raw_name: &str,
        clean_name: &str,
        stop_code: Option<&str>,
        mode: TransitMode,
        point: [f64; 2],
    ) -> Option<[f64; 2]> {
        self.pin_stop_points
            .iter()
            .find(|r| {
                r.rule
                    .selector
                    .matches(stop_id, raw_name, stop_code, mode, point)
                    || r.rule
                        .selector
                        .matches(stop_id, clean_name, stop_code, mode, point)
            })
            .map(|r| {
                r.record_hit();
                r.rule.point
            })
    }

    pub fn reset_hits(&self) {
        for r in &self.pin_stops {
            r.reset();
        }
        for r in &self.pin_stop_points {
            r.reset();
        }
        for r in &self.override_stop_coords {
            r.reset();
        }
        for r in &self.override_stop_names {
            r.reset();
        }
        for r in &self.override_stop_codes {
            r.reset();
        }
        for r in &self.ignore_stops {
            r.reset();
        }
        for r in &self.ignore_routes {
            r.reset();
        }
        for r in &self.override_route_modes {
            r.reset();
        }
        for r in &self.ignore_shapes {
            r.reset();
        }
        for r in &self.raw_gtfs_shapes {
            r.reset();
        }
        for r in &self.forbid_stop_merges {
            r.reset();
        }
        for r in &self.force_stop_merges {
            r.reset();
        }
    }

    /// Returns human-readable descriptions of every override that fired 0 times during a build.
    pub fn stale_descriptions(&self, feed_id: &str) -> Vec<String> {
        let mut stale = Vec::new();
        for r in &self.pin_stops {
            if r.hits() == 0 {
                stale.push(format!(
                    "{feed_id}: pin_stop({}, {:?})",
                    r.rule.selector, r.rule.osm_id
                ));
            }
        }
        for r in &self.pin_stop_points {
            if r.hits() == 0 {
                stale.push(format!(
                    "{feed_id}: pin_stop_point({}, {:?})",
                    r.rule.selector, r.rule.point
                ));
            }
        }
        for r in &self.override_stop_coords {
            if r.hits() == 0 {
                stale.push(format!(
                    "{feed_id}: override_stop_coords({}, {:?})",
                    r.rule.selector, r.rule.point
                ));
            }
        }
        for r in &self.override_stop_names {
            if r.hits() == 0 {
                stale.push(format!(
                    "{feed_id}: override_stop_name({}, {:?})",
                    r.rule.selector, r.rule.value
                ));
            }
        }
        for r in &self.override_stop_codes {
            if r.hits() == 0 {
                stale.push(format!(
                    "{feed_id}: override_stop_code({}, {:?})",
                    r.rule.selector, r.rule.value
                ));
            }
        }
        for r in &self.ignore_stops {
            if r.hits() == 0 {
                stale.push(format!("{feed_id}: ignore_stop({})", r.rule));
            }
        }
        for r in &self.ignore_routes {
            if r.hits() == 0 {
                stale.push(format!("{feed_id}: ignore_route({})", r.rule));
            }
        }
        for r in &self.override_route_modes {
            if r.hits() == 0 {
                stale.push(format!(
                    "{feed_id}: override_route_mode({}, {})",
                    r.rule.selector,
                    r.rule.mode.as_str()
                ));
            }
        }
        for r in &self.ignore_shapes {
            if r.hits() == 0 {
                stale.push(format!("{feed_id}: ignore_shape({})", r.rule));
            }
        }
        for r in &self.raw_gtfs_shapes {
            if r.hits() == 0 {
                stale.push(format!("{feed_id}: use_raw_gtfs_shape({})", r.rule));
            }
        }
        for r in &self.forbid_stop_merges {
            if r.hits() == 0 {
                stale.push(format!(
                    "{feed_id}: forbid_stop_merge({}, {})",
                    r.rule.left, r.rule.right
                ));
            }
        }
        for r in &self.force_stop_merges {
            if r.hits() == 0 {
                stale.push(format!(
                    "{feed_id}: force_stop_merge({}, {})",
                    r.rule.left, r.rule.right
                ));
            }
        }
        stale
    }

    /// Formats all configured overrides for `transit-matcher config show / diff`.
    pub fn describe_all(&self) -> Vec<String> {
        let mut out = Vec::new();
        for r in &self.pin_stops {
            out.push(format!("pin_stop({}, {:?})", r.rule.selector, r.rule.osm_id));
        }
        for r in &self.pin_stop_points {
            out.push(format!(
                "pin_stop_point({}, {:?})",
                r.rule.selector, r.rule.point
            ));
        }
        for r in &self.override_stop_coords {
            out.push(format!(
                "override_stop_coords({}, {:?})",
                r.rule.selector, r.rule.point
            ));
        }
        for r in &self.override_stop_names {
            out.push(format!(
                "override_stop_name({}, {:?})",
                r.rule.selector, r.rule.value
            ));
        }
        for r in &self.override_stop_codes {
            out.push(format!(
                "override_stop_code({}, {:?})",
                r.rule.selector, r.rule.value
            ));
        }
        for r in &self.ignore_stops {
            out.push(format!("ignore_stop({})", r.rule));
        }
        for r in &self.ignore_routes {
            out.push(format!("ignore_route({})", r.rule));
        }
        for r in &self.override_route_modes {
            out.push(format!(
                "override_route_mode({}, {})",
                r.rule.selector,
                r.rule.mode.as_str()
            ));
        }
        for r in &self.ignore_shapes {
            out.push(format!("ignore_shape({})", r.rule));
        }
        for r in &self.raw_gtfs_shapes {
            out.push(format!("use_raw_gtfs_shape({})", r.rule));
        }
        for r in &self.forbid_stop_merges {
            out.push(format!(
                "forbid_stop_merge({}, {})",
                r.rule.left, r.rule.right
            ));
        }
        for r in &self.force_stop_merges {
            out.push(format!(
                "force_stop_merge({}, {})",
                r.rule.left, r.rule.right
            ));
        }
        out
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct OsmWayDirOverride {
    pub way_id: i64,
    pub direction: WayDir,
}

#[derive(Debug, Clone, Serialize)]
pub struct OsmPlatformModesOverride {
    pub osm_id: OsmId,
    pub modes: PlatformModes,
}

#[derive(Debug, Clone, Serialize)]
pub struct OsmStationNameOverride {
    pub osm_id: OsmId,
    pub station_name: String,
}

/// Region-scoped overrides for fixing broken upstream OSM tags (e.g. missing `oneway:bus=no`).
#[derive(Debug, Clone, Default, Serialize)]
pub struct OsmOverrides {
    pub ignore_ways: Vec<TrackedRule<i64>>,
    pub way_directions: Vec<TrackedRule<OsmWayDirOverride>>,
    pub platform_modes: Vec<TrackedRule<OsmPlatformModesOverride>>,
    pub station_names: Vec<TrackedRule<OsmStationNameOverride>>,
}

impl OsmOverrides {
    pub fn is_empty(&self) -> bool {
        self.ignore_ways.is_empty()
            && self.way_directions.is_empty()
            && self.platform_modes.is_empty()
            && self.station_names.is_empty()
    }

    pub fn ignore_way(&mut self, way_id: i64) -> &mut Self {
        self.ignore_ways.push(TrackedRule::new(way_id));
        self
    }

    pub fn override_way_dir(&mut self, way_id: i64, direction: WayDir) -> &mut Self {
        self.way_directions
            .push(TrackedRule::new(OsmWayDirOverride { way_id, direction }));
        self
    }

    pub fn override_platform_modes(&mut self, osm_id: OsmId, modes: PlatformModes) -> &mut Self {
        self.platform_modes
            .push(TrackedRule::new(OsmPlatformModesOverride { osm_id, modes }));
        self
    }

    pub fn force_station_name(
        &mut self,
        osm_id: OsmId,
        station_name: impl Into<String>,
    ) -> &mut Self {
        self.station_names
            .push(TrackedRule::new(OsmStationNameOverride {
                osm_id,
                station_name: station_name.into(),
            }));
        self
    }

    pub fn is_way_ignored(&self, way_id: i64) -> bool {
        if let Some(entry) = self.ignore_ways.iter().find(|r| r.rule == way_id) {
            entry.record_hit();
            return true;
        }
        false
    }

    pub fn way_dir_override(&self, way_id: i64) -> Option<WayDir> {
        self.way_directions
            .iter()
            .find(|r| r.rule.way_id == way_id)
            .map(|r| {
                r.record_hit();
                r.rule.direction
            })
    }

    pub fn platform_modes_override(&self, osm_id: OsmId) -> Option<PlatformModes> {
        self.platform_modes
            .iter()
            .find(|r| r.rule.osm_id == osm_id)
            .map(|r| {
                r.record_hit();
                r.rule.modes
            })
    }

    pub fn station_name_override(&self, osm_id: OsmId) -> Option<&str> {
        self.station_names
            .iter()
            .find(|r| r.rule.osm_id == osm_id)
            .map(|r| {
                r.record_hit();
                r.rule.station_name.as_str()
            })
    }

    pub fn reset_hits(&self) {
        for r in &self.ignore_ways {
            r.reset();
        }
        for r in &self.way_directions {
            r.reset();
        }
        for r in &self.platform_modes {
            r.reset();
        }
        for r in &self.station_names {
            r.reset();
        }
    }

    pub fn stale_descriptions(&self, region_id: &str) -> Vec<String> {
        let mut stale = Vec::new();
        for r in &self.ignore_ways {
            if r.hits() == 0 {
                stale.push(format!("{region_id}: osm.ignore_way({})", r.rule));
            }
        }
        for r in &self.way_directions {
            if r.hits() == 0 {
                stale.push(format!(
                    "{region_id}: osm.override_way_dir({}, {})",
                    r.rule.way_id,
                    r.rule.direction.as_str()
                ));
            }
        }
        for r in &self.platform_modes {
            if r.hits() == 0 {
                stale.push(format!(
                    "{region_id}: osm.override_platform_modes({:?}, {})",
                    r.rule.osm_id, r.rule.modes
                ));
            }
        }
        for r in &self.station_names {
            if r.hits() == 0 {
                stale.push(format!(
                    "{region_id}: osm.force_station_name({:?}, {:?})",
                    r.rule.osm_id, r.rule.station_name
                ));
            }
        }
        stale
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ConditionalSuppressRule {
    pub target_feed: String,
    pub selector: RouteSelector,
    pub when_feed_present: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CrossFeedStopPairRule {
    pub left: StopRef,
    pub right: StopRef,
}

/// Country-level or global rules spanning multiple GTFS feeds (even across different regions).
#[derive(Debug, Clone, Default, Serialize)]
pub struct CrossFeedRules {
    pub suppress_routes: Vec<TrackedRule<ConditionalSuppressRule>>,
    pub link_transfers: Vec<TrackedRule<CrossFeedStopPairRule>>,
    pub force_stop_merges: Vec<TrackedRule<CrossFeedStopPairRule>>,
    pub forbid_stop_merges: Vec<TrackedRule<CrossFeedStopPairRule>>,
}

impl CrossFeedRules {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.suppress_routes.is_empty()
            && self.link_transfers.is_empty()
            && self.force_stop_merges.is_empty()
            && self.forbid_stop_merges.is_empty()
    }

    /// Suppresses all routes matching `agency_id` inside `target_feed` whenever `preferred_feed`
    /// is also included in the current build (e.g. avoid duplicating SKM/KM between municipal
    /// and nationwide rail feeds).
    pub fn suppress_agency_when_feed_present(
        mut self,
        target_feed: impl Into<String>,
        agency_id: impl Into<String>,
        preferred_feed: impl Into<String>,
    ) -> Self {
        self.suppress_routes
            .push(TrackedRule::new(ConditionalSuppressRule {
                target_feed: target_feed.into(),
                selector: RouteSelector::agency(agency_id),
                when_feed_present: preferred_feed.into(),
            }));
        self
    }

    /// Suppresses routes matching `selector` inside `target_feed` when `preferred_feed` is loaded.
    pub fn suppress_route_when_feed_present(
        mut self,
        target_feed: impl Into<String>,
        selector: RouteSelector,
        preferred_feed: impl Into<String>,
    ) -> Self {
        self.suppress_routes
            .push(TrackedRule::new(ConditionalSuppressRule {
                target_feed: target_feed.into(),
                selector,
                when_feed_present: preferred_feed.into(),
            }));
        self
    }

    /// Explicitly links two stops across feeds as a transfer pair (e.g. underground passage between
    /// different-named metro & mainline rail stations).
    pub fn link_transfer(mut self, left: StopRef, right: StopRef) -> Self {
        self.link_transfers
            .push(TrackedRule::new(CrossFeedStopPairRule { left, right }));
        self
    }

    /// Forces two stops from different feeds to merge into a single canonical stop.
    pub fn force_stop_merge(mut self, left: StopRef, right: StopRef) -> Self {
        self.force_stop_merges
            .push(TrackedRule::new(CrossFeedStopPairRule { left, right }));
        self
    }

    /// Prevents two stops from different feeds from ever merging into the same canonical stop.
    pub fn forbid_stop_merge(mut self, left: StopRef, right: StopRef) -> Self {
        self.forbid_stop_merges
            .push(TrackedRule::new(CrossFeedStopPairRule { left, right }));
        self
    }

    pub fn extend_from(&mut self, other: &Self) {
        self.suppress_routes
            .extend(other.suppress_routes.iter().cloned());
        self.link_transfers
            .extend(other.link_transfers.iter().cloned());
        self.force_stop_merges
            .extend(other.force_stop_merges.iter().cloned());
        self.forbid_stop_merges
            .extend(other.forbid_stop_merges.iter().cloned());
    }

    pub fn reset_hits(&self) {
        for r in &self.suppress_routes {
            r.reset();
        }
        for r in &self.link_transfers {
            r.reset();
        }
        for r in &self.force_stop_merges {
            r.reset();
        }
        for r in &self.forbid_stop_merges {
            r.reset();
        }
    }

    /// Returns `true` if a route in `feed_id` should be suppressed because a preferred feed is loaded.
    pub fn is_route_suppressed(
        &self,
        feed_id: &str,
        route_id: &str,
        short_name: &str,
        agency_id: &str,
        mode: Option<TransitMode>,
        active_feeds: &HashSet<String>,
    ) -> bool {
        for entry in &self.suppress_routes {
            if entry.rule.target_feed == feed_id
                && active_feeds.contains(&entry.rule.when_feed_present)
                && entry
                    .rule
                    .selector
                    .matches_route(route_id, short_name, agency_id, mode)
            {
                entry.record_hit();
                return true;
            }
        }
        false
    }

    /// Reports stale cross-feed rules ONLY when ALL feeds referenced by that rule were actually loaded.
    pub fn stale_descriptions(&self, loaded_feeds: &HashSet<String>) -> Vec<String> {
        let mut stale = Vec::new();
        for r in &self.suppress_routes {
            if loaded_feeds.contains(&r.rule.target_feed)
                && loaded_feeds.contains(&r.rule.when_feed_present)
                && r.hits() == 0
            {
                stale.push(format!(
                    "cross_feed: suppress({}, {} when {} present)",
                    r.rule.target_feed, r.rule.selector, r.rule.when_feed_present
                ));
            }
        }
        for r in &self.link_transfers {
            if loaded_feeds.contains(&r.rule.left.feed_id)
                && loaded_feeds.contains(&r.rule.right.feed_id)
                && r.hits() == 0
            {
                stale.push(format!(
                    "cross_feed: link_transfer({}, {})",
                    r.rule.left, r.rule.right
                ));
            }
        }
        for r in &self.force_stop_merges {
            if loaded_feeds.contains(&r.rule.left.feed_id)
                && loaded_feeds.contains(&r.rule.right.feed_id)
                && r.hits() == 0
            {
                stale.push(format!(
                    "cross_feed: force_stop_merge({}, {})",
                    r.rule.left, r.rule.right
                ));
            }
        }
        for r in &self.forbid_stop_merges {
            if loaded_feeds.contains(&r.rule.left.feed_id)
                && loaded_feeds.contains(&r.rule.right.feed_id)
                && r.hits() == 0
            {
                stale.push(format!(
                    "cross_feed: forbid_stop_merge({}, {})",
                    r.rule.left, r.rule.right
                ));
            }
        }
        stale
    }

    pub fn describe_all(&self) -> Vec<String> {
        let mut out = Vec::new();
        for r in &self.suppress_routes {
            out.push(format!(
                "suppress_route({}: {} when {} present)",
                r.rule.target_feed, r.rule.selector, r.rule.when_feed_present
            ));
        }
        for r in &self.link_transfers {
            out.push(format!("link_transfer({}, {})", r.rule.left, r.rule.right));
        }
        for r in &self.force_stop_merges {
            out.push(format!(
                "force_stop_merge({}, {})",
                r.rule.left, r.rule.right
            ));
        }
        for r in &self.forbid_stop_merges {
            out.push(format!(
                "forbid_stop_merge({}, {})",
                r.rule.left, r.rule.right
            ));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selectors_match_stably_and_stale_tracking_respects_loaded_feeds() {
        let sel = StopSelector::name_near("Rondo Mogilskie", [19.959, 50.065], 120.0);
        assert!(sel.matches(
            "changed_id_999",
            "Rondo Mogilskie",
            None,
            TransitMode::Tram,
            [19.9591, 50.0651]
        ));
        assert!(!sel.matches(
            "changed_id_999",
            "Rondo Mogilskie",
            None,
            TransitMode::Tram,
            [21.0, 52.0]
        ));

        let rules = CrossFeedRules::new().link_transfer(
            StopRef::new("warsaw_wtp", StopSelector::name("Centrum")),
            StopRef::new("poland_trains", StopSelector::name("Warszawa Śródmieście")),
        );

        // Only warsaw_wtp loaded -> must NOT falsely report stale!
        let partial: HashSet<String> = ["warsaw_wtp".to_string()].into_iter().collect();
        assert!(rules.stale_descriptions(&partial).is_empty());

        // Both feeds loaded and 0 hits -> MUST report stale!
        let both: HashSet<String> = ["warsaw_wtp".to_string(), "poland_trains".to_string()]
            .into_iter()
            .collect();
        assert_eq!(rules.stale_descriptions(&both).len(), 1);
    }
}
