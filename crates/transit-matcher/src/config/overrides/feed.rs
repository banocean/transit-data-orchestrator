use std::fmt;

use serde::Serialize;
use transit_registry::{OsmId, TransitMode};

use super::selectors::{RouteSelector, StopSelector, TrackedRule};

#[derive(Debug, Clone, Serialize)]
pub struct StopPinRule {
    pub selector: StopSelector,
    pub osm_id: OsmId,
}

impl fmt::Display for StopPinRule {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "({}, {:?})", self.selector, self.osm_id)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct StopPointPinRule {
    pub selector: StopSelector,
    pub point: [f64; 2],
}

impl fmt::Display for StopPointPinRule {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "({}, {:?})", self.selector, self.point)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct StopStringRule {
    pub selector: StopSelector,
    pub value: String,
}

impl fmt::Display for StopStringRule {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "({}, {:?})", self.selector, self.value)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RouteModeRule {
    pub selector: RouteSelector,
    pub mode: TransitMode,
}

impl fmt::Display for RouteModeRule {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "({}, {})", self.selector, self.mode.as_str())
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct StopPairRule {
    pub left: StopSelector,
    pub right: StopSelector,
}

impl fmt::Display for StopPairRule {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "({}, {})", self.left, self.right)
    }
}

macro_rules! define_feed_overrides {
    (
        $(
            $field:ident ($label:literal) : $rule_ty:ty => fn $builder:ident ( $($arg:ident : $arg_ty:ty),* ) => $construct:expr
        ),* $(,)?
    ) => {
        /// Structured one-off overrides scoped to a single GTFS feed.
        #[derive(Debug, Clone, Default, Serialize)]
        pub struct FeedOverrides {
            $( pub $field: Vec<TrackedRule<$rule_ty>>, )*
        }

        impl FeedOverrides {
            pub fn is_empty(&self) -> bool {
                true $( && self.$field.is_empty() )*
            }

            $(
                pub fn $builder(&mut self, $($arg: $arg_ty),*) -> &mut Self {
                    self.$field.push(TrackedRule::new($construct));
                    self
                }
            )*

            pub fn reset_hits(&self) {
                $(
                    for entry in &self.$field {
                        entry.reset();
                    }
                )*
            }

            fn collect_descriptions(&self, feed_prefix: Option<&str>, only_stale: bool) -> Vec<String> {
                let mut descriptions = Vec::new();
                $(
                    for entry in &self.$field {
                        if !only_stale || entry.hits() == 0 {
                            let body = format!("{}{}", $label, entry.rule);
                            match feed_prefix {
                                Some(feed_id) => descriptions.push(format!("{feed_id}: {body}")),
                                None => descriptions.push(body),
                            }
                        }
                    }
                )*
                descriptions
            }
        }
    };
}

define_feed_overrides! {
    pin_stops("pin_stop"): StopPinRule => fn pin_stop(selector: StopSelector, osm_id: OsmId) => StopPinRule { selector, osm_id },
    pin_stop_points("pin_stop_point"): StopPointPinRule => fn pin_stop_point(selector: StopSelector, point: [f64; 2]) => StopPointPinRule { selector, point },
    override_stop_coords("override_stop_coords"): StopPointPinRule => fn override_stop_coords(selector: StopSelector, point: [f64; 2]) => StopPointPinRule { selector, point },
    override_stop_names("override_stop_name"): StopStringRule => fn override_stop_name(selector: StopSelector, name: impl Into<String>) => StopStringRule { selector, value: name.into() },
    override_stop_codes("override_stop_code"): StopStringRule => fn override_stop_code(selector: StopSelector, code: impl Into<String>) => StopStringRule { selector, value: code.into() },
    ignore_stops("ignore_stop"): StopSelector => fn ignore_stop(selector: StopSelector) => selector,
    ignore_routes("ignore_route"): RouteSelector => fn ignore_route(selector: RouteSelector) => selector,
    override_route_modes("override_route_mode"): RouteModeRule => fn override_route_mode(selector: RouteSelector, mode: TransitMode) => RouteModeRule { selector, mode },
    ignore_shapes("ignore_shape"): RouteSelector => fn ignore_shape(selector: RouteSelector) => selector,
    raw_gtfs_shapes("use_raw_gtfs_shape"): RouteSelector => fn use_raw_gtfs_shape(selector: RouteSelector) => selector,
    forbid_stop_merges("forbid_stop_merge"): StopPairRule => fn forbid_stop_merge(left: StopSelector, right: StopSelector) => StopPairRule { left, right },
    force_stop_merges("force_stop_merge"): StopPairRule => fn force_stop_merge(left: StopSelector, right: StopSelector) => StopPairRule { left, right },
}

impl FeedOverrides {
    pub fn ignore_agency(&mut self, agency_id: impl Into<String>) -> &mut Self {
        self.ignore_route(RouteSelector::agency(agency_id))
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

    /// Returns descriptions of every override that fired 0 times during a build.
    pub fn stale_descriptions(&self, feed_id: &str) -> Vec<String> {
        self.collect_descriptions(Some(feed_id), true)
    }

    /// Formats all configured overrides for `transit-matcher config show / diff`.
    pub fn describe_all(&self) -> Vec<String> {
        self.collect_descriptions(None, false)
    }
}
