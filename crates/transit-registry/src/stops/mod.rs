mod registry;

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::{CanonicalStopId, Csr, FeedId, OsmId, PlatformId, StationId, TransitMode};

pub use registry::StopRegistry;

/// Per-feed GTFS stop binding so a single canonical stop preserves names & codes from ALL feeds.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct GtfsStopRef {
    pub feed: FeedId,
    pub gtfs_stop_id: String,
    pub name: String,
    pub stop_code: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct CanonicalStop {
    pub id: CanonicalStopId,
    /// Deterministic external ID derived from primary `OsmId` (or geohash+name fallback),
    /// stable across daily rebuilds while internal indexing stays dense `u32`.
    pub stable_id: u64,
    /// Primary display name (all per-feed GTFS names are preserved in `gtfs_refs(id)`).
    pub display_name: String,
    pub stop_code: Option<String>,
    pub osm_name: Option<String>,
    pub modes: Vec<TransitMode>,
    pub pt: [f64; 2],
    pub osm_edge: [i64; 2],
    pub snap_distance_m: f64,
    pub placement: String,
    pub platform_id: Option<PlatformId>,
    pub station_id: Option<StationId>,
    pub osm_way_name: Option<String>,
    pub level: Option<String>,
    pub layer: Option<String>,
}

/// Phase 1 (Mutable) stop registry builder.
pub struct StopRegistryBuilder {
    stops: Vec<CanonicalStop>,
    gtfs_refs: Vec<Vec<GtfsStopRef>>,
    osm_ids: Vec<Vec<OsmId>>,
    platform_ids: Vec<Vec<PlatformId>>,
    aliases: Vec<Vec<String>>,
    connected: Vec<Vec<CanonicalStopId>>,
    gtfs_to_stop: HashMap<(FeedId, String), CanonicalStopId>,
}

impl StopRegistryBuilder {
    pub fn new() -> Self {
        Self {
            stops: Vec::new(),
            gtfs_refs: Vec::new(),
            osm_ids: Vec::new(),
            platform_ids: Vec::new(),
            aliases: Vec::new(),
            connected: Vec::new(),
            gtfs_to_stop: HashMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.stops.len()
    }

    pub fn as_slice(&self) -> &[CanonicalStop] {
        &self.stops
    }

    pub fn is_empty(&self) -> bool {
        self.stops.is_empty()
    }

    pub fn insert(&mut self, mut stop: CanonicalStop) -> CanonicalStopId {
        let id = CanonicalStopId(self.stops.len() as u32);
        stop.id = id;
        let init_plats = stop.platform_id.into_iter().collect();
        self.stops.push(stop);
        self.gtfs_refs.push(Vec::new());
        self.osm_ids.push(Vec::new());
        self.platform_ids.push(init_plats);
        self.aliases.push(Vec::new());
        self.connected.push(Vec::new());
        id
    }

    pub fn link_gtfs(
        &mut self,
        stop_id: CanonicalStopId,
        feed: FeedId,
        gtfs_stop_id: String,
        name: String,
        stop_code: Option<String>,
    ) {
        self.gtfs_to_stop.insert((feed, gtfs_stop_id.clone()), stop_id);
        let idx = stop_id.0 as usize;
        if !self.gtfs_refs[idx]
            .iter()
            .any(|r| r.feed == feed && r.gtfs_stop_id == gtfs_stop_id)
        {
            self.add_alias(stop_id, &name);
            self.gtfs_refs[idx].push(GtfsStopRef {
                feed,
                gtfs_stop_id,
                name,
                stop_code,
            });
        }
    }

    pub fn link_osm(&mut self, stop_id: CanonicalStopId, osm_id: OsmId) {
        let list = &mut self.osm_ids[stop_id.0 as usize];
        if !list.contains(&osm_id) {
            list.push(osm_id);
        }
    }

    pub fn link_platform(&mut self, stop_id: CanonicalStopId, platform_id: PlatformId) {
        let list = &mut self.platform_ids[stop_id.0 as usize];
        if !list.contains(&platform_id) {
            list.push(platform_id);
        }
    }

    pub fn add_alias(&mut self, stop_id: CanonicalStopId, alias: &str) {
        let norm = alias.trim().to_lowercase();
        if norm.is_empty() {
            return;
        }
        let list = &mut self.aliases[stop_id.0 as usize];
        if !list.contains(&norm) {
            list.push(norm);
        }
    }

    pub fn connect(&mut self, a: CanonicalStopId, b: CanonicalStopId) {
        if a == b {
            return;
        }
        let la = &mut self.connected[a.0 as usize];
        if !la.contains(&b) {
            la.push(b);
        }
        let lb = &mut self.connected[b.0 as usize];
        if !lb.contains(&a) {
            lb.push(a);
        }
    }

    pub fn get(&self, id: CanonicalStopId) -> Option<&CanonicalStop> {
        self.stops.get(id.0 as usize)
    }

    pub fn get_mut(&mut self, id: CanonicalStopId) -> Option<&mut CanonicalStop> {
        self.stops.get_mut(id.0 as usize)
    }

    pub fn id_by_gtfs(&self, feed: FeedId, gtfs_stop_id: &str) -> Option<CanonicalStopId> {
        self.gtfs_to_stop
            .get(&(feed, gtfs_stop_id.to_string()))
            .copied()
    }

    pub fn gtfs_refs_for(&self, id: CanonicalStopId) -> &[GtfsStopRef] {
        self.gtfs_refs.get(id.0 as usize).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Freezes into contiguous slices + CSR arrays + sorted binary-search runtime indices.
    pub fn finalize(self) -> StopRegistry {
        let mut gtfs_index: Vec<((FeedId, String), CanonicalStopId)> = Vec::new();
        for (idx, refs) in self.gtfs_refs.iter().enumerate() {
            let cid = CanonicalStopId(idx as u32);
            for r in refs {
                gtfs_index.push(((r.feed, r.gtfs_stop_id.clone()), cid));
            }
        }
        gtfs_index.sort_unstable();
        gtfs_index.dedup();

        let mut osm_index: Vec<(OsmId, CanonicalStopId)> = Vec::new();
        for (idx, ids) in self.osm_ids.iter().enumerate() {
            let cid = CanonicalStopId(idx as u32);
            for &oid in ids {
                osm_index.push((oid, cid));
            }
        }
        osm_index.sort_unstable();
        osm_index.dedup();

        let mut alias_index: Vec<(String, CanonicalStopId)> = Vec::new();
        for (idx, al) in self.aliases.iter().enumerate() {
            let cid = CanonicalStopId(idx as u32);
            for a in al {
                alias_index.push((a.clone(), cid));
            }
        }
        alias_index.sort_unstable();
        alias_index.dedup();

        let mut stable_index: Vec<(u64, CanonicalStopId)> = self
            .stops
            .iter()
            .map(|s| (s.stable_id, s.id))
            .collect();
        stable_index.sort_unstable();

        StopRegistry::from_parts(
            self.stops.into_boxed_slice(),
            Csr::from_vecs(self.gtfs_refs),
            Csr::from_vecs(self.osm_ids),
            Csr::from_vecs(self.platform_ids),
            Csr::from_vecs(self.aliases),
            Csr::from_vecs(self.connected),
            stable_index.into_boxed_slice(),
            gtfs_index.into_boxed_slice(),
            osm_index.into_boxed_slice(),
            alias_index.into_boxed_slice(),
        )
    }
}

impl Default for StopRegistryBuilder {
    fn default() -> Self {
        Self::new()
    }
}
