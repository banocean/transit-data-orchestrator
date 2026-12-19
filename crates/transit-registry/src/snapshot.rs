use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rkyv::rancor::Error as RkyvError;
use rkyv::util::AlignedVec;

use crate::schedules::{CalendarDate, ScheduleStore};
use crate::TransitRegistry;

/// Increment whenever the serialized structure of `TransitRegistry` or `ScheduleStore` changes.
pub const SNAPSHOT_SCHEMA_VERSION: u32 = 1;

/// 16-byte header prefix for `.rkyv` snapshots:
/// `[0..4]` magic `"TRKV"`, `[4..8]` little-endian `schema_version`, `[8..16]` zero padding
/// (keeps the rkyv payload 16-byte aligned for zero-copy `mmap` / `rkyv::access`).
const RKYV_MAGIC: &[u8; 4] = b"TRKV";
const RKYV_HEADER_LEN: usize = 16;

fn now_utc_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let h = rem / 3600;
    let m = (rem % 3600) / 60;
    let s = rem % 60;
    let d = CalendarDate::from_days_since_epoch(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        d.year, d.month, d.day, h, m, s
    )
}

/// Self-contained binary `rkyv` snapshot produced by `transit-matcher` so `transit-api` can boot
/// directly without reading static GTFS `.zip` or OSM `.osm.pbf` files.
#[derive(Debug, Clone, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct TransitSnapshot {
    pub schema_version: u32,
    pub exported_at_utc: String,
    pub registry: TransitRegistry,
    pub schedules: ScheduleStore,
}

impl TransitSnapshot {
    pub fn new(registry: TransitRegistry, schedules: ScheduleStore) -> Self {
        Self {
            schema_version: SNAPSHOT_SCHEMA_VERSION,
            exported_at_utc: now_utc_rfc3339(),
            registry,
            schedules,
        }
    }

    /// Saves the snapshot atomically as an `rkyv` binary file (via a `.part` sibling + rename).
    pub fn save(&self, path: impl AsRef<Path>) -> io::Result<u64> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }

        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let part_path = path.with_extension(format!(
            "{}.part",
            if ext.is_empty() { "tmp" } else { ext }
        ));

        let payload = rkyv::to_bytes::<RkyvError>(self)
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
        let mut header = [0u8; RKYV_HEADER_LEN];
        header[0..4].copy_from_slice(RKYV_MAGIC);
        header[4..8].copy_from_slice(&self.schema_version.to_le_bytes());

        {
            let file = File::create(&part_path)?;
            let mut writer = BufWriter::new(file);
            writer.write_all(&header)?;
            writer.write_all(&payload)?;
            writer.flush()?;
        }

        let bytes = fs::metadata(&part_path)?.len();
        fs::rename(&part_path, path)?;
        Ok(bytes)
    }

    /// Reads the validated, 16-byte-aligned rkyv payload buffer from disk (ready for zero-copy
    /// `rkyv::access::<ArchivedTransitSnapshot, rkyv::rancor::Error>(&buf)`).
    pub fn load_rkyv_bytes(path: impl AsRef<Path>) -> io::Result<AlignedVec<16>> {
        let mut file = File::open(path.as_ref())?;
        let mut header = [0u8; RKYV_HEADER_LEN];
        file.read_exact(&mut header)?;
        if &header[0..4] != RKYV_MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid .rkyv snapshot magic header (expected TRKV)",
            ));
        }
        let version = u32::from_le_bytes(header[4..8].try_into().unwrap());
        if version != SNAPSHOT_SCHEMA_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Snapshot schema version mismatch: file has v{version}, expected v{SNAPSHOT_SCHEMA_VERSION} (re-export with gtfs-osm-matching --export-snapshot)"
                ),
            ));
        }

        let file_len = file.metadata()?.len() as usize;
        let payload_len = file_len.saturating_sub(RKYV_HEADER_LEN);
        let mut buf = AlignedVec::<16>::with_capacity(payload_len);
        let mut raw = Vec::with_capacity(payload_len);
        file.read_to_end(&mut raw)?;
        buf.extend_from_slice(&raw);
        Ok(buf)
    }

    /// Loads and deserializes an exported `.rkyv` snapshot.
    pub fn load(path: impl AsRef<Path>) -> io::Result<Self> {
        let buf = Self::load_rkyv_bytes(path)?;
        rkyv::from_bytes::<Self, RkyvError>(&buf)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedules::{Departure, ServiceCalendar};
    use crate::{TransitMode, TransitRegistryBuilder};

    fn sample_snapshot() -> TransitSnapshot {
        let mut builder = TransitRegistryBuilder::new();
        let fid = builder.register_feed("demo");
        let registry = builder.finalize();
        let schedules = ScheduleStore::from_grouped(
            vec![ServiceCalendar {
                service_id: 0,
                weekday_mask: 0b0111_1111,
                start_date: 20260101,
                end_date: 20261231,
                added_dates: vec![20260501],
                removed_dates: vec![],
            }],
            vec![vec![Departure {
                feed_id: fid,
                service_id: 0,
                trip_id: "trip_1".to_string(),
                route_id: None,
                route_short_name: "M1".to_string(),
                headsign: "Kabaty".to_string(),
                mode: TransitMode::Subway,
                departure_sec: 28_800,
                arrival_sec: 28_770,
                platform_code: Some("1".to_string()),
            }]],
        );
        TransitSnapshot::new(registry, schedules)
    }

    #[test]
    fn roundtrip_rkyv_and_zero_copy_access() {
        let snap = sample_snapshot();
        let dir = std::env::temp_dir().join(format!("transit_snap_rkyv_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("test_snapshot.rkyv");

        let bytes = snap.save(&p).unwrap();
        assert!(bytes > RKYV_HEADER_LEN as u64);

        // Zero-copy archived access check
        let aligned = TransitSnapshot::load_rkyv_bytes(&p).unwrap();
        let archived = rkyv::access::<ArchivedTransitSnapshot, RkyvError>(&aligned).unwrap();
        assert_eq!(archived.schema_version.to_native(), SNAPSHOT_SCHEMA_VERSION);

        // Full deserialize check
        let loaded = TransitSnapshot::load(&p).unwrap();
        assert_eq!(loaded.schema_version, SNAPSHOT_SCHEMA_VERSION);
        assert_eq!(loaded.registry.feeds(), &["demo".to_string()]);
        assert_eq!(loaded.schedules.calendar_count(), 1);
        assert_eq!(loaded.schedules.departure_count(), 1);
        assert_eq!(loaded.schedules.date_range(), Some((20260101, 20261231)));

        // Version mismatch check
        let mut bad = snap;
        bad.schema_version = SNAPSHOT_SCHEMA_VERSION + 99;
        let p_bad = dir.join("bad_ver.rkyv");
        bad.save(&p_bad).unwrap();
        let err = TransitSnapshot::load(&p_bad).unwrap_err();
        assert!(err.to_string().contains("schema version mismatch"));

        let _ = fs::remove_file(&p);
        let _ = fs::remove_file(&p_bad);
        let _ = fs::remove_dir(&dir);
    }
}
