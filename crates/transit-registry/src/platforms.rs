use std::collections::HashMap;
use std::fmt;
use std::ops::{BitAnd, BitOr, BitOrAssign};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{CanonicalStopId, Csr, PlatformId, ShapeGeom, StationId};

/// Bitfield of transit modes served by a platform, derived from OSM
/// [Public Transport v2](https://wiki.openstreetmap.org/wiki/Public_transport)
/// mode keys (`train=yes`, `subway=yes`, `tram=yes`, `bus=yes`, etc.) and
/// legacy platform tags (`railway=platform`, `highway=platform`).
///
/// Serializes to/from JSON as a list of lowercase mode names (e.g. `["tram", "bus"]`),
/// while storing a compact 2-byte `u16` bitmask in memory and `rkyv` snapshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct PlatformModes(pub u16);

impl PlatformModes {
    /// No mode bits set.
    pub const NONE: Self = Self(0);
    /// Heavy / mainline rail (`train=yes` or generic `railway=platform`).
    pub const RAIL: Self = Self(1 << 0);
    /// Metro / underground (`subway=yes`).
    pub const SUBWAY: Self = Self(1 << 1);
    /// Light rail / S-Bahn (`light_rail=yes`).
    pub const LIGHT_RAIL: Self = Self(1 << 2);
    /// Streetcar / tram (`tram=yes`).
    pub const TRAM: Self = Self(1 << 3);
    /// Monorail (`monorail=yes`).
    pub const MONORAIL: Self = Self(1 << 4);
    /// Funicular railway (`funicular=yes`).
    pub const FUNICULAR: Self = Self(1 << 5);
    /// Local / regional bus (`bus=yes` or generic `highway=platform`).
    pub const BUS: Self = Self(1 << 6);
    /// Long-distance coach (`coach=yes`).
    pub const COACH: Self = Self(1 << 7);
    /// Trolleybus (`trolleybus=yes`).
    pub const TROLLEYBUS: Self = Self(1 << 8);
    /// Ferry terminal / pier (`ferry=yes`).
    pub const FERRY: Self = Self(1 << 9);
    /// Aerialway / cable car (`aerialway=yes`).
    pub const AERIALWAY: Self = Self(1 << 10);
    /// Shared taxi / marshrutka (`share_taxi=yes`).
    pub const SHARE_TAXI: Self = Self(1 << 11);

    /// All rail-family modes combined.
    pub const ANY_RAIL: Self = Self(
        Self::RAIL.0 | Self::SUBWAY.0 | Self::LIGHT_RAIL.0 | Self::TRAM.0 | Self::MONORAIL.0 | Self::FUNICULAR.0,
    );
    /// All road-family modes combined.
    pub const ANY_ROAD: Self = Self(Self::BUS.0 | Self::COACH.0 | Self::TROLLEYBUS.0 | Self::SHARE_TAXI.0);
    /// All known modes combined.
    pub const ALL: Self = Self((1 << 12) - 1);

    const ALL_FLAGS: &[(Self, &'static str)] = &[
        (Self::RAIL, "rail"),
        (Self::SUBWAY, "subway"),
        (Self::LIGHT_RAIL, "light_rail"),
        (Self::TRAM, "tram"),
        (Self::MONORAIL, "monorail"),
        (Self::FUNICULAR, "funicular"),
        (Self::BUS, "bus"),
        (Self::COACH, "coach"),
        (Self::TROLLEYBUS, "trolleybus"),
        (Self::FERRY, "ferry"),
        (Self::AERIALWAY, "aerialway"),
        (Self::SHARE_TAXI, "share_taxi"),
    ];

    /// Returns `true` if no mode bits are set.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` if all bits in `other` are set in `self`.
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns `true` if any bit in `other` is set in `self`.
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Sets all bits in `other`.
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// Clears all bits in `other`.
    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }

    /// Returns `true` if more than one mode bit is set.
    pub const fn is_mixed(self) -> bool {
        self.0.count_ones() > 1
    }

    /// Parses a single mode name (case-insensitive) into its bitflag.
    pub fn from_name(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "rail" | "train" => Some(Self::RAIL),
            "subway" | "metro" => Some(Self::SUBWAY),
            "light_rail" => Some(Self::LIGHT_RAIL),
            "tram" => Some(Self::TRAM),
            "monorail" => Some(Self::MONORAIL),
            "funicular" => Some(Self::FUNICULAR),
            "bus" => Some(Self::BUS),
            "coach" => Some(Self::COACH),
            "trolleybus" => Some(Self::TROLLEYBUS),
            "ferry" => Some(Self::FERRY),
            "aerialway" | "aerial_lift" => Some(Self::AERIALWAY),
            "share_taxi" => Some(Self::SHARE_TAXI),
            "mixed" => Some(Self::ALL),
            _ => None,
        }
    }

    /// Returns the list of lowercase mode names for all set bits.
    pub fn to_names(self) -> Vec<&'static str> {
        Self::ALL_FLAGS
            .iter()
            .filter(|(flag, _)| self.intersects(*flag))
            .map(|(_, name)| *name)
            .collect()
    }
}

impl BitOr for PlatformModes {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for PlatformModes {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for PlatformModes {
    type Output = Self;
    fn bitand(self, rhs: Self) -> Self::Output {
        Self(self.0 & rhs.0)
    }
}

impl fmt::Display for PlatformModes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names = self.to_names();
        if names.is_empty() {
            f.write_str("none")
        } else {
            f.write_str(&names.join(","))
        }
    }
}

impl Serialize for PlatformModes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_names().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PlatformModes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let names = Vec::<String>::deserialize(deserializer)?;
        let mut modes = PlatformModes::NONE;
        for name in names {
            if let Some(flag) = PlatformModes::from_name(&name) {
                modes |= flag;
            }
        }
        Ok(modes)
    }
}

/// Metadata tags for a transit platform, primarily extracted verbatim from
/// OpenStreetMap (OSM) tags.
///
/// Most fields are kept as raw `Option<String>` values because OSM tags are
/// free-form and may contain non-boolean or multi-value entries (e.g.
/// `level="-1;0"`, `wheelchair="limited"`, `covered="partial"`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct PlatformTags {
    /// Platform name (OSM [`name`](https://wiki.openstreetmap.org/wiki/Key:name)).
    pub name: Option<String>,
    /// Platform reference or number, e.g. `"1"`, `"2a"` (OSM [`ref`](https://wiki.openstreetmap.org/wiki/Key:ref)).
    pub ref_code: Option<String>,
    /// Floor/level indicator; may be a single number or a range/list like `"-1;0"`
    /// (OSM [`level`](https://wiki.openstreetmap.org/wiki/Key:level)).
    pub level: Option<String>,
    /// Relative vertical stacking order, typically an integer from `"-5"` to `"5"`
    /// (OSM [`layer`](https://wiki.openstreetmap.org/wiki/Key:layer)).
    pub layer: Option<String>,
    /// Vertical placement relative to ground, e.g. `"underground"`, `"surface"`, `"overground"`
    /// (OSM [`location`](https://wiki.openstreetmap.org/wiki/Key:location)).
    pub location: Option<String>,
    /// Whether the platform is sheltered from weather, e.g. `"yes"`, `"no"`, `"partial"`
    /// (OSM [`covered`](https://wiki.openstreetmap.org/wiki/Key:covered)).
    pub covered: Option<String>,
    /// Wheelchair accessibility status, e.g. `"yes"`, `"limited"`, `"no"`
    /// (OSM [`wheelchair`](https://wiki.openstreetmap.org/wiki/Key:wheelchair)).
    pub wheelchair: Option<String>,
    /// Presence of tactile paving for visually impaired passengers, e.g. `"yes"`, `"no"`, `"incorrect"`
    /// (OSM [`tactile_paving`](https://wiki.openstreetmap.org/wiki/Key:tactile_paving)).
    pub tactile_paving: Option<String>,
    /// Physical surface material, e.g. `"asphalt"`, `"paving_stones"`, `"concrete"`
    /// (OSM [`surface`](https://wiki.openstreetmap.org/wiki/Key:surface)).
    pub surface: Option<String>,
    /// Bitfield of transit modes served by this platform (derived from OSM
    /// `<mode>=yes` and legacy platform tags).
    #[serde(rename = "platform_mode")]
    pub platform_modes: PlatformModes,
}

/// A physical transit platform extracted from OSM (either a way or a multipolygon relation)
/// and indexed in the registry.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct PlatformRecord {
    /// Internal registry identifier assigned upon insertion.
    pub id: PlatformId,
    /// Source OpenStreetMap way or relation ID.
    pub osm_id: i64,
    /// `true` if the geometry was assembled from an OSM multipolygon relation rather than a single way.
    pub from_relation: bool,
    /// Platform footprint geometry (`Polygon` or `LineString` in `[lon, lat]` coordinates).
    pub geom: ShapeGeom,
    /// Centroid `[lon, lat]` of the platform geometry.
    pub center: [f64; 2],
    /// Number of inner cutout rings (e.g. stairwells/courtyards) in a multipolygon platform.
    pub inner_holes: usize,
    /// OSM metadata tags and derived mode bitfield for this platform.
    pub tags: PlatformTags,
    /// Name of the parent station, if known from OSM or matching.
    pub station_name: Option<String>,
    /// Linked parent station in the registry, if resolved.
    pub station_id: Option<StationId>,
    /// Track reference codes (`railway:track_ref` / `local_ref`) of adjacent tracks.
    pub track_refs: Vec<String>,
    /// OSM way IDs of rail/tram tracks adjacent to this platform.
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
