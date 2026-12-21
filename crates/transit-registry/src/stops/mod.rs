mod registry;

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::{CanonicalStopId, Csr, FeedId, OsmId, PlatformId, StationId, TransitMode};

pub use registry::StopRegistry;

/// How a stop's `[lon, lat]` coordinate is configured to be placed and how it was resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopPlacement {
    /// Place at an exact OSM station node (`railway=station|halt`, `public_transport=station`).
    OsmStationExact,
    /// Place at the center of a matched OSM platform (via `stop_area`, code+name, or nearest platform).
    OsmPlatformCenter,
    /// Place at a matched OSM stop/platform node (via code+name or nearest node).
    OsmStopNode,
    /// Snap onto the nearest point on the matched OSM track/road way.
    OsmWaySnap,
    /// Keep the original GTFS `stops.txt` coordinate without snapping.
    GtfsOriginal,
}

/// Per-feed GTFS stop binding so a single canonical stop preserves names & codes from ALL feeds.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct GtfsStopRef {
    /// Feed that this GTFS stop record originates from.
    pub feed: FeedId,
    /// Raw `stop_id` from the feed's `stops.txt`.
    pub gtfs_stop_id: String,
    /// Raw `stop_name` from the feed's `stops.txt`.
    pub name: String,
    /// Optional `stop_code` / `platform_code` from the feed's `stops.txt`.
    pub stop_code: Option<String>,
}

/// A deduplicated, OSM-matched transit stop combining one or more GTFS stops across feeds.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct CanonicalStop {
    /// Internal dense registry identifier.
    pub id: CanonicalStopId,
    /// Deterministic external ID derived from primary `OsmId` (or geohash+name fallback),
    /// stable across daily rebuilds while internal indexing stays dense `u32`.
    pub stable_id: u64,
    /// Primary display name (all per-feed GTFS names are preserved in `gtfs_refs(id)`).
    pub display_name: String,
    /// Optional stop/platform code (e.g. `"01"`, `"2"`).
    pub stop_code: Option<String>,
    /// Matched OSM feature name, if available.
    pub osm_name: Option<String>,
    /// Distinct transit modes serving this stop.
    pub modes: Vec<TransitMode>,
    /// Snapped stop coordinates `[lon, lat]`.
    pub point: [f64; 2],
    /// Endpoints `[from_osm_node, to_osm_node]` of the snapped OSM graph edge (`[0, 0]` if unsnapped).
    pub osm_edge: [i64; 2],
    /// Distance (meters) between the original GTFS coordinate and the snapped coordinate.
    pub snap_distance_m: f64,
    /// Placement strategy that produced `point`.
    pub placement: StopPlacement,
    /// Primary linked platform, if any (additional linked platforms are in `StopRegistry::platform_ids`).
    pub platform_id: Option<PlatformId>,
    /// Parent station, if this stop belongs to one.
    pub station_id: Option<StationId>,
    /// Name of the OSM street/track way this stop sits on, if known.
    pub osm_way_name: Option<String>,
    /// Floor/level indicator (OSM [`level`](https://wiki.openstreetmap.org/wiki/Key:level)).
    pub level: Option<String>,
    /// Relative vertical stacking order (OSM [`layer`](https://wiki.openstreetmap.org/wiki/Key:layer)).
    pub layer: Option<i8>,
}

/// Mutable stop registry builder.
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
        let initial_platforms = stop.platform_id.into_iter().collect();
        self.stops.push(stop);
        self.gtfs_refs.push(Vec::new());
        self.osm_ids.push(Vec::new());
        self.platform_ids.push(initial_platforms);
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
        let index = stop_id.0 as usize;
        if index >= self.gtfs_refs.len() {
            return;
        }
        self.gtfs_to_stop.insert((feed, gtfs_stop_id.clone()), stop_id);
        if !self.gtfs_refs[index]
            .iter()
            .any(|gtfs_ref| gtfs_ref.feed == feed && gtfs_ref.gtfs_stop_id == gtfs_stop_id)
        {
            self.add_alias(stop_id, &name);
            self.gtfs_refs[index].push(GtfsStopRef {
                feed,
                gtfs_stop_id,
                name,
                stop_code,
            });
        }
    }

    pub fn link_osm(&mut self, stop_id: CanonicalStopId, osm_id: OsmId) {
        if let Some(list) = self.osm_ids.get_mut(stop_id.0 as usize)
            && !list.contains(&osm_id)
        {
            list.push(osm_id);
        }
    }

    pub fn link_platform(&mut self, stop_id: CanonicalStopId, platform_id: PlatformId) {
        if let Some(list) = self.platform_ids.get_mut(stop_id.0 as usize)
            && !list.contains(&platform_id)
        {
            list.push(platform_id);
        }
    }

    pub fn add_alias(&mut self, stop_id: CanonicalStopId, alias: &str) {
        let normalized = alias.trim().to_lowercase();
        if normalized.is_empty() {
            return;
        }
        if let Some(list) = self.aliases.get_mut(stop_id.0 as usize)
            && !list.contains(&normalized)
        {
            list.push(normalized);
        }
    }

    pub fn connect(&mut self, a: CanonicalStopId, b: CanonicalStopId) {
        if a == b || (a.0 as usize) >= self.connected.len() || (b.0 as usize) >= self.connected.len()
        {
            return;
        }
        let a_connected = &mut self.connected[a.0 as usize];
        if !a_connected.contains(&b) {
            a_connected.push(b);
        }
        let b_connected = &mut self.connected[b.0 as usize];
        if !b_connected.contains(&a) {
            b_connected.push(a);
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
        for (index, refs) in self.gtfs_refs.iter().enumerate() {
            let stop_id = CanonicalStopId(index as u32);
            for gtfs_ref in refs {
                gtfs_index.push(((gtfs_ref.feed, gtfs_ref.gtfs_stop_id.clone()), stop_id));
            }
        }
        gtfs_index.sort_unstable();
        gtfs_index.dedup();

        let mut osm_index: Vec<(OsmId, CanonicalStopId)> = Vec::new();
        for (index, ids) in self.osm_ids.iter().enumerate() {
            let stop_id = CanonicalStopId(index as u32);
            for &osm_id in ids {
                osm_index.push((osm_id, stop_id));
            }
        }
        osm_index.sort_unstable();
        osm_index.dedup();

        let mut alias_index: Vec<(String, CanonicalStopId)> = Vec::new();
        for (index, aliases) in self.aliases.iter().enumerate() {
            let stop_id = CanonicalStopId(index as u32);
            for alias in aliases {
                alias_index.push((alias.clone(), stop_id));
            }
        }
        alias_index.sort_unstable();
        alias_index.dedup();

        let mut stable_index: Vec<(u64, CanonicalStopId)> = self
            .stops
            .iter()
            .map(|stop| (stop.stable_id, stop.id))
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
