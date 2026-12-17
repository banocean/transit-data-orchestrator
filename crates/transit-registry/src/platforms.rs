use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::{CanonicalStopId, Csr, PlatformId, ShapeGeom, StationId};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct PlatformTags {
    pub name: Option<String>,
    pub ref_code: Option<String>,
    pub level: Option<String>,
    pub layer: Option<String>,
    pub location: Option<String>,
    pub covered: Option<String>,
    pub wheelchair: Option<String>,
    pub tactile_paving: Option<String>,
    pub surface: Option<String>,
    pub platform_mode: String, // "rail", "tram", "bus", "mixed"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct PlatformRecord {
    pub id: PlatformId,
    pub osm_id: i64,
    pub from_relation: bool,
    pub geom: ShapeGeom,
    pub center: [f64; 2],
    pub inner_holes: usize,
    pub tags: PlatformTags,
    pub station_name: Option<String>,
    pub station_id: Option<StationId>,
    pub track_refs: Vec<String>,
    pub track_way_ids: Vec<i64>,
}

/// Phase 1 (Mutable) platform registry builder.
pub struct PlatformRegistryBuilder {
    platforms: Vec<PlatformRecord>,
    platform_stops: Vec<Vec<CanonicalStopId>>,
    osm_to_platform: HashMap<i64, PlatformId>,
}

impl PlatformRegistryBuilder {
    pub fn new() -> Self {
        Self {
            platforms: Vec::new(),
            platform_stops: Vec::new(),
            osm_to_platform: HashMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.platforms.len()
    }

    pub fn is_empty(&self) -> bool {
        self.platforms.is_empty()
    }

    pub fn insert(&mut self, mut rec: PlatformRecord) -> PlatformId {
        let id = PlatformId(self.platforms.len() as u32);
        rec.id = id;
        self.osm_to_platform.insert(rec.osm_id, id);
        self.platforms.push(rec);
        self.platform_stops.push(Vec::new());
        id
    }

    pub fn link_stop(&mut self, plat_id: PlatformId, stop_id: CanonicalStopId) {
        let list = &mut self.platform_stops[plat_id.0 as usize];
        if !list.contains(&stop_id) {
            list.push(stop_id);
        }
    }

    pub fn link_station(&mut self, plat_id: PlatformId, station_id: StationId) {
        if let Some(p) = self.platforms.get_mut(plat_id.0 as usize) {
            p.station_id = Some(station_id);
        }
    }

    pub fn get(&self, id: PlatformId) -> Option<&PlatformRecord> {
        self.platforms.get(id.0 as usize)
    }

    pub fn id_by_osm(&self, osm_id: i64) -> Option<PlatformId> {
        self.osm_to_platform.get(&osm_id).copied()
    }

    pub fn finalize(self, station_count: usize) -> PlatformRegistry {
        let mut station_groups: Vec<Vec<PlatformId>> = vec![Vec::new(); station_count];
        let mut track_way_index: Vec<(i64, PlatformId)> = Vec::new();
        for p in &self.platforms {
            if let Some(sid) = p.station_id {
                if (sid.0 as usize) < station_groups.len() {
                    station_groups[sid.0 as usize].push(p.id);
                }
            }
            for &wid in &p.track_way_ids {
                track_way_index.push((wid, p.id));
            }
        }
        track_way_index.sort_unstable();
        track_way_index.dedup();

        let mut osm_index: Vec<(i64, PlatformId)> = self.osm_to_platform.into_iter().collect();
        osm_index.sort_unstable();

        PlatformRegistry {
            platforms: self.platforms.into_boxed_slice(),
            platform_stops: Csr::from_vecs(self.platform_stops),
            station_platforms: Csr::from_vecs(station_groups),
            osm_index: osm_index.into_boxed_slice(),
            track_way_index: track_way_index.into_boxed_slice(),
        }
    }
}

impl Default for PlatformRegistryBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// Phase 2 (Finalized / Immutable) platform registry backed by flat slices and CSR arrays.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct PlatformRegistry {
    platforms: Box<[PlatformRecord]>,
    platform_stops: Csr<CanonicalStopId>,
    station_platforms: Csr<PlatformId>,
    osm_index: Box<[(i64, PlatformId)]>,
    track_way_index: Box<[(i64, PlatformId)]>,
}

impl PlatformRegistry {
    #[inline]
    pub fn as_slice(&self) -> &[PlatformRecord] {
        &self.platforms
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.platforms.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.platforms.is_empty()
    }

    #[inline]
    pub fn get(&self, id: PlatformId) -> Option<&PlatformRecord> {
        self.platforms.get(id.0 as usize)
    }

    #[inline]
    pub fn stops_for(&self, id: PlatformId) -> &[CanonicalStopId] {
        self.platform_stops.get(id.0 as usize)
    }

    #[inline]
    pub fn for_station(&self, station_id: StationId) -> &[PlatformId] {
        self.station_platforms.get(station_id.0 as usize)
    }

    pub fn id_by_osm(&self, osm_id: i64) -> Option<PlatformId> {
        self.osm_index
            .binary_search_by_key(&osm_id, |&(oid, _)| oid)
            .ok()
            .map(|idx| self.osm_index[idx].1)
    }

    pub fn for_track_way(&self, way_id: i64) -> Vec<PlatformId> {
        let start = self.track_way_index.partition_point(|&(w, _)| w < way_id);
        self.track_way_index[start..]
            .iter()
            .take_while(|&&(w, _)| w == way_id)
            .map(|&(_, pid)| pid)
            .collect()
    }
}
