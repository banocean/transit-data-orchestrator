mod builder;
mod registry;

use serde::{Deserialize, Serialize};

use crate::{FeedId, JunctionId, RouteId, SegmentId, TransitMode};

pub use builder::RouteRegistryBuilder;
pub use registry::RouteRegistry;

// Future note: Dynamic real-time platform/track overrides at rail stations can be added
// later as a `PlatformAlternative` table mapping `(StationId, RouteId, platform_ref/track_ref)`
// to a `(entry_junction, exit_junction, Vec<SegmentId>)` swap on the shared `SegmentGraph`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct JunctionNode {
    pub id: JunctionId,
    pub osm_node_id: i64,
    pub point: [f64; 2],
}

/// A deduplicated, Bezier-smoothed piece of track/road shared by every route that traverses it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct TrackSegment {
    pub id: SegmentId,
    pub mode: TransitMode,
    pub from: JunctionId,
    pub to: JunctionId,
    pub osm_node_ids: Vec<i64>,
    pub bezier_coords: Vec<[f64; 2]>,
    pub way_names: Vec<String>,
}

/// Per-feed GTFS binding for a canonical route/corridor pattern (e.g. PKP + ČD sharing the same train).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct GtfsRouteRef {
    pub feed: FeedId,
    pub gtfs_route_id: String,
    pub gtfs_shape_id: String,
    pub route_short_name: String,
    pub headsign: String,
    pub ordered_gtfs_stop_ids: Vec<String>,
}

/// Feed-agnostic canonical route pattern backed by shared `SegmentId`s and `CanonicalStopId`s.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct RouteRecord {
    pub id: RouteId,
    pub mode: TransitMode,
    pub display_name: String,
    pub headsign: String,
    pub osm_names: Vec<String>,
    pub snap_failures: usize,
    pub route_gaps: usize,
}
