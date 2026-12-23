use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Declarative manifest describing all GTFS feeds and OSM extracts to keep synced (e.g. via cron).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchManifest {
    #[serde(default = "default_gtfs_dir")]
    pub gtfs_dir: String,
    #[serde(default = "default_osm_dir")]
    pub osm_dir: String,
    #[serde(default = "default_state_file")]
    pub state_file: String,
    #[serde(default)]
    pub gtfs_feeds: Vec<GtfsFeedTarget>,
    #[serde(default)]
    pub osm_extracts: Vec<OsmExtractTarget>,
}

fn default_gtfs_dir() -> String {
    "data/gtfs".to_string()
}
fn default_osm_dir() -> String {
    "data/osm".to_string()
}
fn default_state_file() -> String {
    "data/fetch_state.json".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GtfsFeedTarget {
    /// Logical feed/operator ID (e.g. `"warsaw_wtp"`, `"warsaw_wkd"`, `"poland_trains"`).
    pub id: String,
    /// Static GTFS `.zip` download URL.
    pub url: String,
    /// Destination filename inside `gtfs_dir` (e.g. `"warsaw_wtp.zip"`).
    pub output: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Optional matcher preset or config file mapped to this feed (e.g. `"warsaw"`, `"default"`).
    #[serde(default)]
    pub preset: Option<String>,
    /// Merge precedence (lower number = higher priority when resolving conflicts).
    #[serde(default = "default_priority")]
    pub priority: u8,
    /// Optional GTFS-RT endpoint URL recorded for the live overlay poller.
    #[serde(default)]
    pub realtime_url: Option<String>,
    /// Optional HTTP headers (values like `"Bearer ${API_KEY}"` expand from env vars).
    #[serde(default)]
    pub headers: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OsmExtractTarget {
    pub id: String,
    pub url: String,
    pub output: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}
fn default_priority() -> u8 {
    100
}

/// Persisted HTTP caching metadata (`ETag` / `Last-Modified`) so daily cron runs skip unchanged files.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FetchState {
    pub entries: HashMap<String, FeedCacheEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedCacheEntry {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub bytes: u64,
    pub updated_at_utc: String,
}

impl FetchManifest {
    /// Loads either a single manifest JSON file or merges all `*.json` files inside a directory.
    pub fn load(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        if path.is_dir() {
            let mut files: Vec<PathBuf> = fs::read_dir(path)?
                .filter_map(|entry| entry.ok().map(|item| item.path()))
                .filter(|item| item.is_file() && item.extension().is_some_and(|ext| ext == "json"))
                .collect();
            files.sort();

            if files.is_empty() {
                return Err(
                    format!("no .json manifest files found in '{}'", path.display()).into(),
                );
            }

            let mut merged = Self {
                gtfs_dir: default_gtfs_dir(),
                osm_dir: default_osm_dir(),
                state_file: default_state_file(),
                gtfs_feeds: Vec::new(),
                osm_extracts: Vec::new(),
            };
            let mut seen_gtfs = HashSet::new();
            let mut seen_osm = HashSet::new();

            for file_path in files {
                let reader = BufReader::new(File::open(&file_path)?);
                let part: Self = serde_json::from_reader(reader).map_err(|error| {
                    format!("failed to parse '{}': {error}", file_path.display())
                })?;

                for feed in part.gtfs_feeds {
                    if !seen_gtfs.insert(feed.id.clone()) {
                        return Err(format!(
                            "duplicate GTFS feed id '{}' in '{}'",
                            feed.id,
                            file_path.display()
                        )
                        .into());
                    }
                    merged.gtfs_feeds.push(feed);
                }

                for osm in part.osm_extracts {
                    if !seen_osm.insert(osm.id.clone()) {
                        return Err(format!(
                            "duplicate OSM extract id '{}' in '{}'",
                            osm.id,
                            file_path.display()
                        )
                        .into());
                    }
                    merged.osm_extracts.push(osm);
                }
            }

            Ok(merged)
        } else {
            let reader = BufReader::new(File::open(path)?);
            Ok(serde_json::from_reader(reader)?)
        }
    }
}

impl FetchState {
    pub fn load(path: &Path) -> Self {
        File::open(path)
            .ok()
            .and_then(|file| serde_json::from_reader(BufReader::new(file)).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), Box<dyn std::error::Error>> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let temp_path = path.with_extension("json.tmp");
        let mut writer = BufWriter::new(File::create(&temp_path)?);
        serde_json::to_writer_pretty(&mut writer, self)?;
        writer.flush()?;
        drop(writer);
        fs::rename(&temp_path, path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_bundled_country_manifests() {
        let feeds_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("feeds");
        let manifest = FetchManifest::load(&feeds_dir).expect("bundled feeds should load cleanly");
        assert!(!manifest.gtfs_feeds.is_empty());
        assert!(!manifest.osm_extracts.is_empty());
    }
}
