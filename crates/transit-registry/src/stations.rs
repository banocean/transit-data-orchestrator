use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::osm_tags::{EntranceType, Wheelchair};
use crate::{CanonicalStopId, Csr, PlatformId, ShapeGeom, StationId, TransitMode, WayDir};

/// Classification of a pedestrian passage within a station.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PassageType {
    /// Station concourse hall (`railway=concourse` / `indoor=concourse`).
    Concourse,
    /// Underground pedestrian tunnel or subway passage.
    UndergroundPassage,
    /// Pedestrian footbridge / overpass.
    Overpass,
    /// Indoor corridor or pedestrian area (`indoor=corridor` / `indoor=area`).
    IndoorCorridor,
    /// Multi-level staircase (`highway=steps` with `level=*`).
    Stairs,
}

/// Kind of station feature an entrance/exit node is attached to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitAttachment {
    /// Dedicated metro/subway entrance node (`railway=subway_entrance`).
    SubwayEntrance,
    /// Public transport entrance node (`public_transport=entrance`).
    PtEntrance,
    /// Entrance node lying on a station building footprint.
    StationBuilding,
    /// Entrance node lying on a station passage/concourse.
    StationPassage,
}

/// A station building footprint extracted from OSM (e.g. `building=train_station` or `public_transport=station`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct StationBuilding {
    /// Source OpenStreetMap way or relation ID.
    pub osm_id: i64,
    /// Building footprint geometry in `[lon, lat]` coordinates.
    pub geometry: ShapeGeom,
    /// Building name (OSM [`name`](https://wiki.openstreetmap.org/wiki/Key:name)).
    pub name: Option<String>,
    /// OSM building or station classification (e.g. `"train_station"`, `"station"`).
    pub building_type: String,
    /// Floor/level indicator (OSM [`level`](https://wiki.openstreetmap.org/wiki/Key:level)).
    pub level: Option<String>,
    /// Wheelchair accessibility status.
    pub wheelchair: Option<Wheelchair>,
}

/// An underground passage, footbridge, concourse, or corridor connecting parts of a station.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct StationPassage {
    /// Source OpenStreetMap way or relation ID.
    pub osm_id: i64,
    /// Passage classification.
    pub passage_type: PassageType,
    /// Passage geometry (`LineString` or `Polygon` in `[lon, lat]` coordinates).
    pub geometry: ShapeGeom,
    /// Passage name (OSM [`name`](https://wiki.openstreetmap.org/wiki/Key:name)).
    pub name: Option<String>,
    /// Floor/level indicator (OSM [`level`](https://wiki.openstreetmap.org/wiki/Key:level)).
    pub level: Option<String>,
    /// Relative vertical stacking order (OSM [`layer`](https://wiki.openstreetmap.org/wiki/Key:layer)).
    pub layer: Option<i8>,
    /// Associated station name, if resolved.
    pub station_name: Option<String>,
}

/// A station entrance or exit node extracted from OSM
/// ([`railway=subway_entrance`](https://wiki.openstreetmap.org/wiki/Tag:railway%3Dsubway_entrance)
/// or [`entrance=*`](https://wiki.openstreetmap.org/wiki/Key:entrance)).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct StationExit {
    /// Source OpenStreetMap node ID.
    pub osm_id: i64,
    /// Entrance coordinates `[lon, lat]`.
    pub point: [f64; 2],
    /// Entrance name (OSM [`name`](https://wiki.openstreetmap.org/wiki/Key:name)).
    pub name: Option<String>,
    /// Exit reference number/letter, e.g. `"1"`, `"A"` (OSM [`ref`](https://wiki.openstreetmap.org/wiki/Key:ref)).
    pub ref_code: Option<String>,
    /// Entrance classification.
    pub entrance: EntranceType,
    /// Floor/level indicator (OSM [`level`](https://wiki.openstreetmap.org/wiki/Key:level)).
    pub level: Option<String>,
    /// Wheelchair accessibility status.
    pub wheelchair: Option<Wheelchair>,
    /// Associated station name, if resolved.
    pub station_name: Option<String>,
    /// Kind of station feature this exit is attached to.
    pub attached_to: ExitAttachment,
}

/// A rail/tram track segment passing through a station, linked to its adjacent platforms.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct StationTrack {
    /// Source OpenStreetMap way ID.
    pub osm_way_id: i64,
    /// Transit mode of this track (e.g. `Rail`, `Subway`, `Tram`).
    pub mode: TransitMode,
    /// Track number/code from OSM `railway:track_ref` or `local_ref`.
    pub track_ref: Option<String>,
    /// Allowed travel direction along the way's node order.
    pub oneway: WayDir,
    /// Associated station name, if resolved.
    pub station_name: Option<String>,
    /// Reference codes of platforms adjacent to this track.
    pub platform_refs: Vec<String>,
    /// OSM IDs of platforms adjacent to this track.
    pub platform_osm_ids: Vec<i64>,
    /// Track centerline coordinates as `[[lon, lat], ...]`.
    pub coordinates: Vec<Vec<f64>>,
}

/// A canonical transit station grouping platforms, stops, buildings, passages, and exits.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct StationRecord {
    /// Internal registry identifier.
    pub id: StationId,
    /// Canonical station display name.
    pub name: String,
    /// Representative `[lon, lat]` center point of the station.
    pub center: [f64; 2],
}

fn dist_m_approx(a: [f64; 2], b: [f64; 2]) -> f64 {
    let lat_rad = (a[1] + b[1]) * 0.5 * std::f64::consts::PI / 180.0;
    let delta_x = (a[0] - b[0]) * 111_320.0 * lat_rad.cos();
    let delta_y = (a[1] - b[1]) * 110_540.0;
    (delta_x * delta_x + delta_y * delta_y).sqrt()
}

/// Mutable station registry builder.
pub struct StationRegistryBuilder {
    stations: Vec<StationRecord>,
    station_buildings: Vec<Vec<u32>>,
    station_passages: Vec<Vec<u32>>,
    station_exits: Vec<Vec<u32>>,
    station_platforms: Vec<Vec<PlatformId>>,
    station_stops: Vec<Vec<CanonicalStopId>>,
    pub buildings: Vec<StationBuilding>,
    pub passages: Vec<StationPassage>,
    pub exits: Vec<StationExit>,
    pub station_tracks: Vec<StationTrack>,
    name_to_stations: HashMap<String, Vec<StationId>>,
}

impl StationRegistryBuilder {
    pub fn new() -> Self {
        Self {
            stations: Vec::new(),
            station_buildings: Vec::new(),
            station_passages: Vec::new(),
            station_exits: Vec::new(),
            station_platforms: Vec::new(),
            station_stops: Vec::new(),
            buildings: Vec::new(),
            passages: Vec::new(),
            exits: Vec::new(),
            station_tracks: Vec::new(),
            name_to_stations: HashMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.stations.len()
    }

    pub fn is_empty(&self) -> bool {
        self.stations.is_empty()
    }

    pub fn stations_slice(&self) -> &[StationRecord] {
        &self.stations
    }

    pub fn platforms_for(&self, id: StationId) -> &[PlatformId] {
        self.station_platforms
            .get(id.0 as usize)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn get_or_create(
        &mut self,
        name: &str,
        normalized_name: &str,
        point: [f64; 2],
    ) -> StationId {
        if !normalized_name.is_empty() {
            if let Some(candidates) = self.name_to_stations.get(normalized_name) {
                if let Some(&station_id) = candidates.iter().find(|&&station_id| {
                    dist_m_approx(self.stations[station_id.0 as usize].center, point) <= 450.0
                }) {
                    return station_id;
                }
            }
        }
        let id = StationId(self.stations.len() as u32);
        self.stations.push(StationRecord {
            id,
            name: name.to_string(),
            center: point,
        });
        self.station_buildings.push(Vec::new());
        self.station_passages.push(Vec::new());
        self.station_exits.push(Vec::new());
        self.station_platforms.push(Vec::new());
        self.station_stops.push(Vec::new());
        if !normalized_name.is_empty() {
            self.name_to_stations
                .entry(normalized_name.to_string())
                .or_default()
                .push(id);
        }
        id
    }

    pub fn link_building(&mut self, station_id: StationId, index: usize) {
        if let Some(list) = self.station_buildings.get_mut(station_id.0 as usize) {
            list.push(index as u32);
        }
    }

    pub fn link_passage(&mut self, station_id: StationId, index: usize) {
        if let Some(list) = self.station_passages.get_mut(station_id.0 as usize) {
            list.push(index as u32);
        }
    }

    pub fn link_exit(&mut self, station_id: StationId, index: usize) {
        if let Some(list) = self.station_exits.get_mut(station_id.0 as usize) {
            list.push(index as u32);
        }
    }

    pub fn link_platform(&mut self, station_id: StationId, platform_id: PlatformId) {
        if let Some(list) = self.station_platforms.get_mut(station_id.0 as usize)
            && !list.contains(&platform_id)
        {
            list.push(platform_id);
        }
    }

    pub fn link_stop(&mut self, station_id: StationId, stop_id: CanonicalStopId) {
        if let Some(list) = self.station_stops.get_mut(station_id.0 as usize)
            && !list.contains(&stop_id)
        {
            list.push(stop_id);
        }
    }

    pub fn find_near(
        &self,
        normalized_name: &str,
        point: [f64; 2],
        max_meters: f64,
    ) -> Option<StationId> {
        let candidates = self.name_to_stations.get(normalized_name)?;
        candidates
            .iter()
            .copied()
            .min_by(|&a, &b| {
                dist_m_approx(self.stations[a.0 as usize].center, point)
                    .total_cmp(&dist_m_approx(self.stations[b.0 as usize].center, point))
            })
            .filter(|&station_id| {
                dist_m_approx(self.stations[station_id.0 as usize].center, point) <= max_meters
            })
    }

    pub fn finalize(self) -> StationRegistry {
        let mut name_index: Vec<(String, StationId)> = Vec::new();
        for (name, ids) in self.name_to_stations {
            for id in ids {
                name_index.push((name.clone(), id));
            }
        }
        name_index.sort_unstable();

        StationRegistry {
            stations: self.stations.into_boxed_slice(),
            buildings: self.buildings.into_boxed_slice(),
            passages: self.passages.into_boxed_slice(),
            exits: self.exits.into_boxed_slice(),
            station_tracks: self.station_tracks.into_boxed_slice(),
            station_buildings: Csr::from_vecs(self.station_buildings),
            station_passages: Csr::from_vecs(self.station_passages),
            station_exits: Csr::from_vecs(self.station_exits),
            station_platforms: Csr::from_vecs(self.station_platforms),
            station_stops: Csr::from_vecs(self.station_stops),
            name_index: name_index.into_boxed_slice(),
        }
    }
}

impl Default for StationRegistryBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// Immutable station registry backed by flat slices and CSR arrays.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct StationRegistry {
    stations: Box<[StationRecord]>,
    buildings: Box<[StationBuilding]>,
    passages: Box<[StationPassage]>,
    exits: Box<[StationExit]>,
    station_tracks: Box<[StationTrack]>,
    station_buildings: Csr<u32>,
    station_passages: Csr<u32>,
    station_exits: Csr<u32>,
    station_platforms: Csr<PlatformId>,
    station_stops: Csr<CanonicalStopId>,
    name_index: Box<[(String, StationId)]>,
}

impl StationRegistry {
    #[inline]
    pub fn as_slice(&self) -> &[StationRecord] {
        &self.stations
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.stations.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.stations.is_empty()
    }

    #[inline]
    pub fn get(&self, id: StationId) -> Option<&StationRecord> {
        self.stations.get(id.0 as usize)
    }

    #[inline]
    pub fn buildings(&self) -> &[StationBuilding] {
        &self.buildings
    }

    #[inline]
    pub fn passages(&self) -> &[StationPassage] {
        &self.passages
    }

    #[inline]
    pub fn exits(&self) -> &[StationExit] {
        &self.exits
    }

    #[inline]
    pub fn station_tracks(&self) -> &[StationTrack] {
        &self.station_tracks
    }

    #[inline]
    pub fn building_indices(&self, id: StationId) -> &[u32] {
        self.station_buildings.get(id.0 as usize)
    }

    #[inline]
    pub fn passage_indices(&self, id: StationId) -> &[u32] {
        self.station_passages.get(id.0 as usize)
    }

    #[inline]
    pub fn exit_indices(&self, id: StationId) -> &[u32] {
        self.station_exits.get(id.0 as usize)
    }

    #[inline]
    pub fn platform_ids(&self, id: StationId) -> &[PlatformId] {
        self.station_platforms.get(id.0 as usize)
    }

    #[inline]
    pub fn stop_ids(&self, id: StationId) -> &[CanonicalStopId] {
        self.station_stops.get(id.0 as usize)
    }

    pub fn ids_by_name(&self, normalized_name: &str) -> Vec<StationId> {
        let start = self
            .name_index
            .partition_point(|(name, _)| name.as_str() < normalized_name);
        self.name_index[start..]
            .iter()
            .take_while(|(name, _)| name.as_str() == normalized_name)
            .map(|&(_, station_id)| station_id)
            .collect()
    }
}
