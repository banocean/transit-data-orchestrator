pub mod osm_tags;
pub mod platforms;
pub mod query;
pub mod routes;
pub mod schedules;
pub mod snapshot;
pub mod spatial;
pub mod stations;
pub mod stops;
pub mod string_pool;

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use platforms::{PlatformRegistry, PlatformRegistryBuilder};
use routes::{RouteRegistry, RouteRegistryBuilder};
use stations::{StationRegistry, StationRegistryBuilder};
use stops::{StopRegistry, StopRegistryBuilder};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct FeedId(pub u16);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct CanonicalStopId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct StationId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct PlatformId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct JunctionId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct SegmentId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct RouteId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub enum OsmId {
    Node(i64),
    Way(i64),
    Relation(i64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransitMode {
    Tram,
    Subway,
    Rail,
    Bus,
    Ferry,
    CableTram,
    AerialLift,
    Funicular,
    Trolleybus,
    Monorail,
}

impl TransitMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tram => "tram",
            Self::Subway => "subway",
            Self::Rail => "rail",
            Self::Bus => "bus",
            Self::Ferry => "ferry",
            Self::CableTram => "cable_tram",
            Self::AerialLift => "aerial_lift",
            Self::Funicular => "funicular",
            Self::Trolleybus => "trolleybus",
            Self::Monorail => "monorail",
        }
    }

    pub fn color(self) -> &'static str {
        match self {
            Self::Tram => "#00985F",
            Self::Subway => "#FF6319",
            Self::Rail => "#8C4799",
            Self::Bus => "#007AC9",
            Self::Ferry => "#0284C7",
            Self::CableTram => "#0D9488",
            Self::AerialLift => "#D97706",
            Self::Funicular => "#B45309",
            Self::Trolleybus => "#2563EB",
            Self::Monorail => "#7C3AED",
        }
    }

    pub fn is_rail_like(self) -> bool {
        matches!(
            self,
            Self::Tram | Self::Subway | Self::Rail | Self::CableTram | Self::Funicular | Self::Monorail
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WayDir {
    Both,
    Forward,
    Backward,
    PreferForward,
    PreferBackward,
}

impl WayDir {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Both => "both",
            Self::Forward => "forward",
            Self::Backward => "backward",
            Self::PreferForward => "prefer_forward",
            Self::PreferBackward => "prefer_backward",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub enum ShapeGeom {
    Polygon(Vec<Vec<[f64; 2]>>),
    LineString(Vec<[f64; 2]>),
}

/// Compressed Sparse Row (CSR) flat slice index: O(1) slice access with zero hashing
/// and zero per-element heap allocations after finalization.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct Csr<T> {
    offsets: Box<[u32]>,
    values: Box<[T]>,
}

impl<T> Csr<T> {
    pub fn from_vecs(groups: Vec<Vec<T>>) -> Self {
        let mut offsets = Vec::with_capacity(groups.len() + 1);
        let total: usize = groups.iter().map(Vec::len).sum();
        let mut values = Vec::with_capacity(total);
        offsets.push(0);
        for group in groups {
            values.extend(group);
            let offset = u32::try_from(values.len()).expect("Csr total values exceeded u32::MAX");
            offsets.push(offset);
        }
        Self {
            offsets: offsets.into_boxed_slice(),
            values: values.into_boxed_slice(),
        }
    }

    #[inline]
    pub fn get(&self, index: usize) -> &[T] {
        if index + 1 >= self.offsets.len() {
            return &[];
        }
        let start = self.offsets[index] as usize;
        let end = self.offsets[index + 1] as usize;
        &self.values[start..end]
    }

    #[inline]
    pub fn total_values(&self) -> usize {
        self.values.len()
    }
}

/// Mutable, HashMap-backed builder used while ingesting multiple GTFS feeds and OSM data.
pub struct TransitRegistryBuilder {
    feed_names: Vec<String>,
    feed_name_to_id: HashMap<String, FeedId>,
    pub stops: StopRegistryBuilder,
    pub platforms: PlatformRegistryBuilder,
    pub stations: StationRegistryBuilder,
    pub routes: RouteRegistryBuilder,
}

impl TransitRegistryBuilder {
    pub fn new() -> Self {
        Self {
            feed_names: Vec::new(),
            feed_name_to_id: HashMap::new(),
            stops: StopRegistryBuilder::new(),
            platforms: PlatformRegistryBuilder::new(),
            stations: StationRegistryBuilder::new(),
            routes: RouteRegistryBuilder::new(),
        }
    }

    pub fn register_feed(&mut self, name: impl Into<String>) -> FeedId {
        let name = name.into();
        if let Some(&id) = self.feed_name_to_id.get(&name) {
            return id;
        }
        let id = FeedId(
            u16::try_from(self.feed_names.len()).expect("FeedId count exceeded u16::MAX"),
        );
        self.feed_names.push(name.clone());
        self.feed_name_to_id.insert(name, id);
        id
    }

    /// Freezes all builders into contiguous slice/CSR read-only registries and builds the spatial index.
    pub fn finalize(self) -> TransitRegistry {
        let stop_count = self.stops.len();
        let station_count = self.stations.len();
        let stops = self.stops.finalize();
        let platforms = self.platforms.finalize(station_count);
        let stations = self.stations.finalize();
        let routes = self.routes.finalize(stop_count);
        let spatial = spatial::SpatialIndex::build(
            stops.as_slice().iter().map(|stop| (stop.id, stop.point)),
            routes
                .segments()
                .iter()
                .map(|segment| (segment.id, segment.bezier_coords.as_slice())),
        );
        TransitRegistry {
            feed_names: self.feed_names.into_boxed_slice(),
            stops,
            platforms,
            stations,
            routes,
            spatial,
        }
    }
}

impl Default for TransitRegistryBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// Immutable, flat slice and CSR-indexed runtime registry with zero internal hashing.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct TransitRegistry {
    feed_names: Box<[String]>,
    pub stops: StopRegistry,
    pub platforms: PlatformRegistry,
    pub stations: StationRegistry,
    pub routes: RouteRegistry,
    pub spatial: spatial::SpatialIndex,
}

impl TransitRegistry {
    #[inline]
    pub fn feed_name(&self, id: FeedId) -> Option<&str> {
        self.feed_names.get(id.0 as usize).map(String::as_str)
    }

    #[inline]
    pub fn feeds(&self) -> &[String] {
        &self.feed_names
    }

    #[inline]
    pub fn query(&self) -> query::QueryApi<'_> {
        query::QueryApi::new(self)
    }
}
