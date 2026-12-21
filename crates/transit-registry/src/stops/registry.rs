use serde::{Deserialize, Serialize};

use crate::{CanonicalStopId, Csr, FeedId, OsmId, PlatformId};

use super::{CanonicalStop, GtfsStopRef};

/// Immutable stop registry backed by flat slices and CSR arrays.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct StopRegistry {
    stops: Box<[CanonicalStop]>,
    gtfs_refs: Csr<GtfsStopRef>,
    osm_ids: Csr<OsmId>,
    platform_ids: Csr<PlatformId>,
    aliases: Csr<String>,
    connected: Csr<CanonicalStopId>,
    stable_index: Box<[(u64, CanonicalStopId)]>,
    gtfs_index: Box<[((FeedId, String), CanonicalStopId)]>,
    osm_index: Box<[(OsmId, CanonicalStopId)]>,
    alias_index: Box<[(String, CanonicalStopId)]>,
}

impl StopRegistry {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_parts(
        stops: Box<[CanonicalStop]>,
        gtfs_refs: Csr<GtfsStopRef>,
        osm_ids: Csr<OsmId>,
        platform_ids: Csr<PlatformId>,
        aliases: Csr<String>,
        connected: Csr<CanonicalStopId>,
        stable_index: Box<[(u64, CanonicalStopId)]>,
        gtfs_index: Box<[((FeedId, String), CanonicalStopId)]>,
        osm_index: Box<[(OsmId, CanonicalStopId)]>,
        alias_index: Box<[(String, CanonicalStopId)]>,
    ) -> Self {
        Self {
            stops,
            gtfs_refs,
            osm_ids,
            platform_ids,
            aliases,
            connected,
            stable_index,
            gtfs_index,
            osm_index,
            alias_index,
        }
    }

    #[inline]
    pub fn as_slice(&self) -> &[CanonicalStop] {
        &self.stops
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.stops.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.stops.is_empty()
    }

    #[inline]
    pub fn get(&self, id: CanonicalStopId) -> Option<&CanonicalStop> {
        self.stops.get(id.0 as usize)
    }

    #[inline]
    pub fn gtfs_refs(&self, id: CanonicalStopId) -> &[GtfsStopRef] {
        self.gtfs_refs.get(id.0 as usize)
    }

    #[inline]
    pub fn osm_ids(&self, id: CanonicalStopId) -> &[OsmId] {
        self.osm_ids.get(id.0 as usize)
    }

    #[inline]
    pub fn platform_ids(&self, id: CanonicalStopId) -> &[PlatformId] {
        self.platform_ids.get(id.0 as usize)
    }

    #[inline]
    pub fn aliases(&self, id: CanonicalStopId) -> &[String] {
        self.aliases.get(id.0 as usize)
    }

    #[inline]
    pub fn connected(&self, id: CanonicalStopId) -> &[CanonicalStopId] {
        self.connected.get(id.0 as usize)
    }

    /// Maps a stable external `u64` stop ID (OSM-derived) to all matching dense `u32` slice indices.
    pub fn ids_by_stable(&self, stable_id: u64) -> Vec<CanonicalStopId> {
        let start = self
            .stable_index
            .partition_point(|&(entry_stable_id, _)| entry_stable_id < stable_id);
        self.stable_index[start..]
            .iter()
            .take_while(|&&(entry_stable_id, _)| entry_stable_id == stable_id)
            .map(|&(_, stop_id)| stop_id)
            .collect()
    }

    pub fn id_by_stable(&self, stable_id: u64) -> Option<CanonicalStopId> {
        self.ids_by_stable(stable_id).into_iter().next()
    }

    /// Runtime GTFS-RT lookup: `(FeedId, gtfs_stop_id) -> all matching CanonicalStopId`s.
    pub fn ids_by_gtfs(&self, feed: FeedId, gtfs_stop_id: &str) -> Vec<CanonicalStopId> {
        let start = self
            .gtfs_index
            .partition_point(|((entry_feed, entry_stop_id), _)| {
                entry_feed
                    .cmp(&feed)
                    .then_with(|| entry_stop_id.as_str().cmp(gtfs_stop_id))
                    .is_lt()
            });
        self.gtfs_index[start..]
            .iter()
            .take_while(|((entry_feed, entry_stop_id), _)| {
                *entry_feed == feed && entry_stop_id.as_str() == gtfs_stop_id
            })
            .map(|&(_, stop_id)| stop_id)
            .collect()
    }

    pub fn id_by_gtfs(&self, feed: FeedId, gtfs_stop_id: &str) -> Option<CanonicalStopId> {
        self.ids_by_gtfs(feed, gtfs_stop_id).into_iter().next()
    }

    pub fn get_by_gtfs(&self, feed: FeedId, gtfs_stop_id: &str) -> Option<&CanonicalStop> {
        self.id_by_gtfs(feed, gtfs_stop_id).and_then(|id| self.get(id))
    }

    pub fn ids_by_osm(&self, osm_id: OsmId) -> Vec<CanonicalStopId> {
        let start = self
            .osm_index
            .partition_point(|(entry_osm_id, _)| *entry_osm_id < osm_id);
        self.osm_index[start..]
            .iter()
            .take_while(|(entry_osm_id, _)| *entry_osm_id == osm_id)
            .map(|&(_, stop_id)| stop_id)
            .collect()
    }

    pub fn ids_by_alias(&self, alias: &str) -> Vec<CanonicalStopId> {
        let normalized = alias.trim().to_lowercase();
        let start = self
            .alias_index
            .partition_point(|(entry_alias, _)| entry_alias.as_str() < normalized.as_str());
        self.alias_index[start..]
            .iter()
            .take_while(|(entry_alias, _)| entry_alias.as_str() == normalized.as_str())
            .map(|&(_, stop_id)| stop_id)
            .collect()
    }
}
