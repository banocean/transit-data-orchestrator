use std::path::{Path, PathBuf};

use transit_registry::osm_tags::{EntranceType, Wheelchair};
use transit_registry::platforms::{PlatformModes, PlatformTags};
use transit_registry::stations::{ExitAttachment, PassageType};
use transit_registry::{OsmId, TransitMode, WayDir};

use crate::fast_hash::FastHashMap;

const COORD_SCALE: f64 = 1e7;

/// 16-byte fixed-point coordinate entry matching OSM's 100-nanodegree (~1.1 cm) precision.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CompactCoord {
    pub id: i64,
    pub lng_e7: i32,
    pub lat_e7: i32,
}

impl CompactCoord {
    #[inline]
    pub fn from_wgs84(id: i64, lng: f64, lat: f64) -> Self {
        Self {
            id,
            lng_e7: (lng * COORD_SCALE).round() as i32,
            lat_e7: (lat * COORD_SCALE).round() as i32,
        }
    }

    #[inline]
    pub fn to_wgs84(lng_e7: i32, lat_e7: i32) -> [f64; 2] {
        [lng_e7 as f64 / COORD_SCALE, lat_e7 as f64 / COORD_SCALE]
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RawTrackWay {
    pub way_id: i64,
    pub mode: TransitMode,
    pub dir: WayDir,
    pub name: Option<String>,
    pub track_ref: Option<String>,
    pub node_ids: Vec<i64>,
}

#[derive(Debug, Clone)]
pub(crate) struct RawStopNode {
    pub osm_id: OsmId,
    pub point: [f64; 2],
    pub name: Option<String>,
    pub ref_code: Option<String>,
    pub level: Option<String>,
    pub layer: Option<i8>,
    pub modes: PlatformModes,
    pub extra_tags: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub(crate) struct RawStationNode {
    pub osm_id: OsmId,
    pub point: [f64; 2],
    pub name: String,
    pub level: Option<String>,
    pub layer: Option<i8>,
    pub modes: PlatformModes,
    pub extra_tags: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub(crate) struct RawExitNode {
    pub osm_id: i64,
    pub point: [f64; 2],
    pub name: Option<String>,
    pub ref_code: Option<String>,
    pub entrance: EntranceType,
    pub level: Option<String>,
    pub wheelchair: Option<Wheelchair>,
    pub attached_to: ExitAttachment,
}

#[derive(Debug, Clone)]
pub(crate) struct RawPlatformWay {
    pub osm_id: OsmId,
    pub node_ids: Vec<i64>,
    pub is_area: bool,
    pub tags: PlatformTags,
    pub explicit_mode: bool,
    pub extra_tags: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub(crate) struct RawBuildingWay {
    pub osm_id: i64,
    pub node_ids: Vec<i64>,
    pub name: Option<String>,
    pub building_type: String,
    pub level: Option<String>,
    pub wheelchair: Option<Wheelchair>,
}

#[derive(Debug, Clone)]
pub(crate) struct RawPassageWay {
    pub osm_id: i64,
    pub node_ids: Vec<i64>,
    pub is_area: bool,
    pub passage_type: PassageType,
    pub name: Option<String>,
    pub level: Option<String>,
    pub layer: Option<i8>,
}

#[derive(Debug, Clone)]
pub(crate) enum MultipolygonKind {
    Platform {
        tags: PlatformTags,
        explicit_mode: bool,
        extra_tags: Vec<(String, String)>,
    },
    Building {
        name: Option<String>,
        building_type: String,
        level: Option<String>,
        wheelchair: Option<Wheelchair>,
    },
    Passage {
        passage_type: PassageType,
        name: Option<String>,
        level: Option<String>,
        layer: Option<i8>,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct RawMultipolygon {
    pub rel_id: i64,
    pub kind: MultipolygonKind,
    pub outer_way_ids: Vec<i64>,
    pub inner_way_ids: Vec<i64>,
}

#[derive(Debug, Clone)]
pub(crate) struct RawStopArea {
    pub members: Vec<OsmId>,
}

/// Complete resolved geometry and feature extraction from one or more PBF files prior to assembly.
#[derive(Debug, Clone, Default)]
pub(crate) struct ExtractedOsm {
    pub track_ways: Vec<RawTrackWay>,
    pub stop_nodes: Vec<RawStopNode>,
    pub station_nodes: Vec<RawStationNode>,
    pub exit_nodes: Vec<RawExitNode>,
    pub platform_ways: Vec<RawPlatformWay>,
    pub building_ways: Vec<RawBuildingWay>,
    pub passage_ways: Vec<RawPassageWay>,
    pub multipolygons: Vec<RawMultipolygon>,
    pub mp_member_ways: FastHashMap<i64, Vec<i64>>,
    pub stop_areas: Vec<RawStopArea>,
    pub coords: FastHashMap<i64, (i32, i32)>,
}

impl ExtractedOsm {
    pub(crate) fn extend(&mut self, other: ExtractedOsm) {
        self.track_ways.extend(other.track_ways);
        self.stop_nodes.extend(other.stop_nodes);
        self.station_nodes.extend(other.station_nodes);
        self.exit_nodes.extend(other.exit_nodes);
        self.platform_ways.extend(other.platform_ways);
        self.building_ways.extend(other.building_ways);
        self.passage_ways.extend(other.passage_ways);
        self.multipolygons.extend(other.multipolygons);
        self.mp_member_ways.extend(other.mp_member_ways);
        self.stop_areas.extend(other.stop_areas);
        self.coords.extend(other.coords);
    }
}

/// Reusable per-PBF rail and station capture populated once during bus+rail regions and borrowed
/// across subsequent rail-only regions without extra disk I/O.
#[derive(Debug, Clone, Default)]
pub struct RailCapture {
    pub(crate) files: FastHashMap<PathBuf, ExtractedOsm>,
}

impl RailCapture {
    pub fn contains_file(&self, canonical_path: &Path) -> bool {
        self.files.contains_key(canonical_path)
    }

    pub fn file_count(&self) -> usize {
        self.files.len()
    }
}
