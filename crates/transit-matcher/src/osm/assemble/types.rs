use rstar::{AABB, PointDistance, RTree, RTreeObject};
use transit_registry::platforms::{PlatformModes, PlatformTags};
use transit_registry::stations::{StationBuilding, StationExit, StationPassage, StationTrack};
use transit_registry::{OsmId, ShapeGeom, TransitMode, WayDir};

use crate::fast_hash::FastHashMap;
use crate::geo::{BoundingBox, LocalProjection};

#[derive(Debug, Clone)]
pub struct OsmTrackWay {
    pub way_id: i64,
    pub mode: TransitMode,
    pub dir: WayDir,
    pub name: Option<String>,
    pub track_ref: Option<String>,
    pub node_ids: Vec<i64>,
    pub coords: Vec<[f64; 2]>,
}

#[derive(Debug, Clone)]
pub struct OsmStationNode {
    pub osm_id: OsmId,
    pub point: [f64; 2],
    pub name: String,
    pub normalized_name: String,
    pub level: Option<String>,
    pub layer: Option<i8>,
    pub modes: PlatformModes,
    pub extra_tags: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct OsmStopNode {
    pub osm_id: OsmId,
    pub point: [f64; 2],
    pub name: Option<String>,
    pub normalized_name: String,
    pub ref_code: Option<String>,
    pub level: Option<String>,
    pub layer: Option<i8>,
    pub modes: PlatformModes,
    pub extra_tags: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct OsmPlatform {
    pub osm_id: OsmId,
    pub geometry: ShapeGeom,
    pub center: [f64; 2],
    pub inner_holes: usize,
    pub tags: PlatformTags,
    pub explicit_mode: bool,
    pub normalized_name: String,
    pub station_name: Option<String>,
    pub normalized_station_name: String,
    pub track_refs: Vec<String>,
    pub track_way_ids: Vec<i64>,
    pub extra_tags: Vec<(String, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsmFeatureRef {
    StationNode(usize),
    StopNode(usize),
    Platform(usize),
}

/// Metric-projected point entry in an R-Tree.
#[derive(Debug, Clone, Copy)]
pub struct MetricPointEntry {
    pub xy: [f64; 2],
    pub index: usize,
}

impl RTreeObject for MetricPointEntry {
    type Envelope = AABB<[f64; 2]>;

    fn envelope(&self) -> Self::Envelope {
        AABB::from_point(self.xy)
    }
}

impl PointDistance for MetricPointEntry {
    fn distance_2(&self, point: &[f64; 2]) -> f64 {
        let dx = self.xy[0] - point[0];
        let dy = self.xy[1] - point[1];
        dx * dx + dy * dy
    }
}

/// Metric-projected AABB entry in an R-Tree for extended geometries such as rail platforms.
#[derive(Debug, Clone, Copy)]
pub struct MetricAabbEntry {
    pub envelope: AABB<[f64; 2]>,
    pub index: usize,
}

impl RTreeObject for MetricAabbEntry {
    type Envelope = AABB<[f64; 2]>;

    fn envelope(&self) -> Self::Envelope {
        self.envelope
    }
}

impl PointDistance for MetricAabbEntry {
    fn distance_2(&self, point: &[f64; 2]) -> f64 {
        self.envelope.distance_2(point)
    }
}

/// Assembled OSM transit network and station anatomy with metric R-Trees and lookup indices.
pub struct OsmData {
    pub projection: LocalProjection,
    pub bbox: BoundingBox,
    pub station_names_policy: String,
    pub mode_ways: FastHashMap<TransitMode, Vec<OsmTrackWay>>,
    pub station_nodes: Vec<OsmStationNode>,
    pub stop_nodes: Vec<OsmStopNode>,
    pub platforms: Vec<OsmPlatform>,
    pub buildings: Vec<StationBuilding>,
    pub passages: Vec<StationPassage>,
    pub exits: Vec<StationExit>,
    pub station_tracks: Vec<StationTrack>,
    pub stop_area_count: usize,
    pub stop_area_links: FastHashMap<OsmId, Vec<OsmId>>,
    pub station_node_rtree: RTree<MetricPointEntry>,
    pub stop_node_rtree: RTree<MetricPointEntry>,
    pub platform_rtree: RTree<MetricAabbEntry>,
    pub osm_id_index: FastHashMap<OsmId, OsmFeatureRef>,
    pub tag_index: FastHashMap<(String, String), Vec<OsmFeatureRef>>,
}
