use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::{CanonicalStopId, Csr, PlatformId, ShapeGeom, StationId, TransitMode, WayDir};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct StationBuilding {
    pub osm_id: i64,
    pub geom: ShapeGeom,
    pub name: Option<String>,
    pub building_type: String,
    pub level: Option<String>,
    pub wheelchair: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct StationPassage {
    pub osm_id: i64,
    pub passage_type: String,
    pub geom: ShapeGeom,
    pub name: Option<String>,
    pub level: Option<String>,
    pub layer: Option<String>,
    pub station_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct StationExit {
    pub osm_id: i64,
    pub pt: [f64; 2],
    pub name: Option<String>,
    pub ref_code: Option<String>,
    pub entrance: String,
    pub level: Option<String>,
    pub wheelchair: Option<String>,
    pub station_name: Option<String>,
    pub attached_to: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct StationTrack {
    pub osm_way_id: i64,
    pub mode: TransitMode,
    pub track_ref: Option<String>,
    pub oneway: WayDir,
    pub station_name: Option<String>,
    pub platform_refs: Vec<String>,
    pub platform_osm_ids: Vec<i64>,
    pub coords: Vec<Vec<f64>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct StationRecord {
    pub id: StationId,
    pub name: String,
    pub center: [f64; 2],
}

fn dist_m_approx(a: [f64; 2], b: [f64; 2]) -> f64 {
    let lat_rad = (a[1] + b[1]) * 0.5 * std::f64::consts::PI / 180.0;
    let dx = (a[0] - b[0]) * 111_320.0 * lat_rad.cos();
    let dy = (a[1] - b[1]) * 110_540.0;
    (dx * dx + dy * dy).sqrt()
}

/// Phase 1 (Mutable) station foundation builder.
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

    pub fn get_or_create(&mut self, name: &str, norm_name: &str, pt: [f64; 2]) -> StationId {
        if !norm_name.is_empty() {
            if let Some(cands) = self.name_to_stations.get(norm_name) {
                if let Some(&sid) = cands
                    .iter()
                    .find(|&&sid| dist_m_approx(self.stations[sid.0 as usize].center, pt) <= 450.0)
                {
                    return sid;
                }
            }
        }
        let id = StationId(self.stations.len() as u32);
        self.stations.push(StationRecord {
            id,
            name: name.to_string(),
            center: pt,
        });
        self.station_buildings.push(Vec::new());
        self.station_passages.push(Vec::new());
        self.station_exits.push(Vec::new());
        self.station_platforms.push(Vec::new());
        self.station_stops.push(Vec::new());
        if !norm_name.is_empty() {
            self.name_to_stations
                .entry(norm_name.to_string())
                .or_default()
                .push(id);
        }
        id
    }

    pub fn link_building(&mut self, sid: StationId, idx: usize) {
        self.station_buildings[sid.0 as usize].push(idx as u32);
    }

    pub fn link_passage(&mut self, sid: StationId, idx: usize) {
        self.station_passages[sid.0 as usize].push(idx as u32);
    }

    pub fn link_exit(&mut self, sid: StationId, idx: usize) {
        self.station_exits[sid.0 as usize].push(idx as u32);
    }

    pub fn link_platform(&mut self, sid: StationId, pid: PlatformId) {
        let list = &mut self.station_platforms[sid.0 as usize];
        if !list.contains(&pid) {
            list.push(pid);
        }
    }

    pub fn link_stop(&mut self, sid: StationId, cid: CanonicalStopId) {
        let list = &mut self.station_stops[sid.0 as usize];
        if !list.contains(&cid) {
            list.push(cid);
        }
    }

    pub fn find_near(&self, norm_name: &str, pt: [f64; 2], max_m: f64) -> Option<StationId> {
        let cands = self.name_to_stations.get(norm_name)?;
        cands
            .iter()
            .copied()
            .min_by(|&a, &b| {
                dist_m_approx(self.stations[a.0 as usize].center, pt)
                    .total_cmp(&dist_m_approx(self.stations[b.0 as usize].center, pt))
            })
            .filter(|&sid| dist_m_approx(self.stations[sid.0 as usize].center, pt) <= max_m)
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

/// Phase 2 (Finalized / Immutable) station registry backed by flat slices and CSR arrays.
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

    pub fn ids_by_name(&self, norm_name: &str) -> Vec<StationId> {
        let start = self.name_index.partition_point(|(n, _)| n.as_str() < norm_name);
        self.name_index[start..]
            .iter()
            .take_while(|(n, _)| n.as_str() == norm_name)
            .map(|&(_, sid)| sid)
            .collect()
    }
}
