use serde::Serialize;
use transit_registry::{OsmId, TransitMode};

use super::selectors::{RouteSelector, StopSelector, TrackedRule};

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

/// Structured one-off overrides scoped to a single GTFS feed.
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
            .find(|entry| entry.rule.matches_route(route_id, short_name, agency_id, mode))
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
            .find(|entry| {
                entry
                    .rule
                    .selector
                    .matches_route(route_id, short_name, agency_id, default_mode)
            })
            .map(|entry| {
                entry.record_hit();
                entry.rule.mode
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
        if let Some(entry) = self.ignore_shapes.iter().find(|entry| {
            entry.rule.matches_shape(shape_id)
                || entry.rule.matches_route(route_id, short_name, agency_id, mode)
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
        if let Some(entry) = self.raw_gtfs_shapes.iter().find(|entry| {
            entry.rule.matches_shape(shape_id)
                || entry.rule.matches_route(route_id, short_name, agency_id, mode)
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
            .find(|entry| entry.rule.matches(stop_id, stop_name, stop_code, mode, point))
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
            .find(|entry| {
                entry
                    .rule
                    .selector
                    .matches(stop_id, stop_name, stop_code, mode, point)
            })
            .map(|entry| {
                entry.record_hit();
                entry.rule.point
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
            .find(|entry| {
                entry
                    .rule
                    .selector
                    .matches(stop_id, stop_name, stop_code, mode, point)
            })
            .map(|entry| {
                entry.record_hit();
                entry.rule.value.as_str()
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
            .find(|entry| {
                entry
                    .rule
                    .selector
                    .matches(stop_id, stop_name, stop_code, mode, point)
            })
            .map(|entry| {
                entry.record_hit();
                entry.rule.value.as_str()
            })
    }

    /// Finds a matching `pin_stop` rule without recording a hit. Callers should call
    /// `entry.record_hit()` only after the pinned `OsmId` resolves in OSM so deleted upstream
    /// OSM IDs are caught by stale-override detection.
    pub fn match_pin_stop_rule(
        &self,
        stop_id: &str,
        raw_name: &str,
        clean_name: &str,
        stop_code: Option<&str>,
        mode: TransitMode,
        point: [f64; 2],
    ) -> Option<&TrackedRule<StopPinRule>> {
        self.pin_stops.iter().find(|entry| {
            entry
                .rule
                .selector
                .matches(stop_id, raw_name, stop_code, mode, point)
                || entry
                    .rule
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
            .find(|entry| {
                entry
                    .rule
                    .selector
                    .matches(stop_id, raw_name, stop_code, mode, point)
                    || entry
                        .rule
                        .selector
                        .matches(stop_id, clean_name, stop_code, mode, point)
            })
            .map(|entry| {
                entry.record_hit();
                entry.rule.point
            })
    }

    pub fn reset_hits(&self) {
        reset_all(&self.pin_stops);
        reset_all(&self.pin_stop_points);
        reset_all(&self.override_stop_coords);
        reset_all(&self.override_stop_names);
        reset_all(&self.override_stop_codes);
        reset_all(&self.ignore_stops);
        reset_all(&self.ignore_routes);
        reset_all(&self.override_route_modes);
        reset_all(&self.ignore_shapes);
        reset_all(&self.raw_gtfs_shapes);
        reset_all(&self.forbid_stop_merges);
        reset_all(&self.force_stop_merges);
    }

    /// Returns descriptions of every override that fired 0 times during a build.
    pub fn stale_descriptions(&self, feed_id: &str) -> Vec<String> {
        self.collect_descriptions(Some(feed_id), true)
    }

    /// Formats all configured overrides for `transit-matcher config show / diff`.
    pub fn describe_all(&self) -> Vec<String> {
        self.collect_descriptions(None, false)
    }

    fn collect_descriptions(&self, feed_prefix: Option<&str>, only_stale: bool) -> Vec<String> {
        let mut descriptions = Vec::new();
        let mut push = |hits: usize, text: String| {
            if !only_stale || hits == 0 {
                match feed_prefix {
                    Some(feed_id) => descriptions.push(format!("{feed_id}: {text}")),
                    None => descriptions.push(text),
                }
            }
        };

        for entry in &self.pin_stops {
            push(
                entry.hits(),
                format!("pin_stop({}, {:?})", entry.rule.selector, entry.rule.osm_id),
            );
        }
        for entry in &self.pin_stop_points {
            push(
                entry.hits(),
                format!(
                    "pin_stop_point({}, {:?})",
                    entry.rule.selector, entry.rule.point
                ),
            );
        }
        for entry in &self.override_stop_coords {
            push(
                entry.hits(),
                format!(
                    "override_stop_coords({}, {:?})",
                    entry.rule.selector, entry.rule.point
                ),
            );
        }
        for entry in &self.override_stop_names {
            push(
                entry.hits(),
                format!(
                    "override_stop_name({}, {:?})",
                    entry.rule.selector, entry.rule.value
                ),
            );
        }
        for entry in &self.override_stop_codes {
            push(
                entry.hits(),
                format!(
                    "override_stop_code({}, {:?})",
                    entry.rule.selector, entry.rule.value
                ),
            );
        }
        for entry in &self.ignore_stops {
            push(entry.hits(), format!("ignore_stop({})", entry.rule));
        }
        for entry in &self.ignore_routes {
            push(entry.hits(), format!("ignore_route({})", entry.rule));
        }
        for entry in &self.override_route_modes {
            push(
                entry.hits(),
                format!(
                    "override_route_mode({}, {})",
                    entry.rule.selector,
                    entry.rule.mode.as_str()
                ),
            );
        }
        for entry in &self.ignore_shapes {
            push(entry.hits(), format!("ignore_shape({})", entry.rule));
        }
        for entry in &self.raw_gtfs_shapes {
            push(entry.hits(), format!("use_raw_gtfs_shape({})", entry.rule));
        }
        for entry in &self.forbid_stop_merges {
            push(
                entry.hits(),
                format!("forbid_stop_merge({}, {})", entry.rule.left, entry.rule.right),
            );
        }
        for entry in &self.force_stop_merges {
            push(
                entry.hits(),
                format!("force_stop_merge({}, {})", entry.rule.left, entry.rule.right),
            );
        }

        descriptions
    }
}

fn reset_all<T>(rules: &[TrackedRule<T>]) {
    for entry in rules {
        entry.reset();
    }
}
