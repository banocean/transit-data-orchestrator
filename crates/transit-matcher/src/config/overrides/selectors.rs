use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::{Deserialize, Serialize};
use transit_registry::TransitMode;

use crate::geo::distance_meters;

/// Lock-free hit counter attached to every override rule for stale-override detection.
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
            Self::Code { code } => {
                stop_code.is_some_and(|candidate| candidate.trim().eq_ignore_ascii_case(code))
            }
            Self::Name { name } => stop_name.trim().eq_ignore_ascii_case(name),
            Self::NameAndMode {
                name,
                mode: target_mode,
            } => mode == *target_mode && stop_name.trim().eq_ignore_ascii_case(name),
            Self::NameNear {
                name,
                near,
                radius_m,
            } => {
                stop_name.trim().eq_ignore_ascii_case(name)
                    && distance_meters(point, *near) <= *radius_m
            }
        }
    }
}

impl fmt::Display for StopSelector {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Id { id } => write!(formatter, "stop_id={id:?}"),
            Self::Code { code } => write!(formatter, "stop_code={code:?}"),
            Self::Name { name } => write!(formatter, "stop_name={name:?}"),
            Self::NameAndMode { name, mode } => {
                write!(formatter, "stop_name={name:?} mode={}", mode.as_str())
            }
            Self::NameNear {
                name,
                near,
                radius_m,
            } => write!(
                formatter,
                "stop_name={name:?} near=[{:.5},{:.5}] r={radius_m:.0}m",
                near[0], near[1]
            ),
        }
    }
}

/// Stable selector matching a GTFS route or agency.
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
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Id { id } => write!(formatter, "route_id={id:?}"),
            Self::ShortName { short_name } => write!(formatter, "route_short_name={short_name:?}"),
            Self::ShortNameAndMode { short_name, mode } => {
                write!(
                    formatter,
                    "route_short_name={short_name:?} mode={}",
                    mode.as_str()
                )
            }
            Self::Agency { agency_id } => write!(formatter, "agency_id={agency_id:?}"),
            Self::ShapeId { shape_id } => write!(formatter, "shape_id={shape_id:?}"),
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
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}({})", self.feed_id, self.selector)
    }
}

/// A tracked one-off override rule with a hit counter for stale-override detection.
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
