use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, BufWriter};
use std::path::Path;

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
    /// Logical feed/operator ID (e.g. `"warsaw"`, `"wkd"`, `"polish_trains"`).
    pub id: String,
    /// Static GTFS `.zip` download URL.
    pub url: String,
    /// Destination filename inside `gtfs_dir` (e.g. `"warsaw.zip"`).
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
    pub fn load(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let reader = BufReader::new(File::open(path)?);
        Ok(serde_json::from_reader(reader)?)
    }

    pub fn save(&self, path: &Path) -> Result<(), Box<dyn std::error::Error>> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let writer = BufWriter::new(File::create(path)?);
        serde_json::to_writer_pretty(writer, self)?;
        Ok(())
    }

    /// Starter manifest pre-populated with our Polish test feeds & Mazowieckie/Poland OSM extracts.
    pub fn starter_poland() -> Self {
        Self {
            gtfs_dir: default_gtfs_dir(),
            osm_dir: default_osm_dir(),
            state_file: default_state_file(),
            gtfs_feeds: vec![
                GtfsFeedTarget {
                    id: "warsaw".into(),
                    url: "https://mkuran.pl/gtfs/warsaw.zip".into(),
                    output: "warsaw.zip".into(),
                    enabled: true,
                    preset: Some("warsaw".into()),
                    priority: 10,
                    realtime_url: None,
                    headers: HashMap::new(),
                },
                GtfsFeedTarget {
                    id: "wkd".into(),
                    url: "https://mkuran.pl/gtfs/wkd.zip".into(),
                    output: "wkd.zip".into(),
                    enabled: true,
                    preset: Some("warsaw".into()),
                    priority: 20,
                    realtime_url: Some("https://mkuran.pl/gtfs/wkd.pb".into()),
                    headers: HashMap::new(),
                },
                GtfsFeedTarget {
                    id: "polish_trains".into(),
                    url: "https://mkuran.pl/gtfs/polish_trains.zip".into(),
                    output: "polish_trains.zip".into(),
                    enabled: true,
                    preset: Some("default".into()),
                    priority: 30,
                    realtime_url: None,
                    headers: HashMap::new(),
                },
                GtfsFeedTarget {
                    id: "krakow_tram".into(),
                    url: "https://gtfs.ztp.krakow.pl/GTFS_KRK_T.zip".into(),
                    output: "krakow_tram.zip".into(),
                    enabled: true,
                    preset: Some("default".into()),
                    priority: 40,
                    realtime_url: None,
                    headers: HashMap::new(),
                },
                GtfsFeedTarget {
                    id: "krakow_bus".into(),
                    url: "https://gtfs.ztp.krakow.pl/GTFS_KRK_A.zip".into(),
                    output: "krakow_bus.zip".into(),
                    enabled: true,
                    preset: Some("default".into()),
                    priority: 40,
                    realtime_url: None,
                    headers: HashMap::new(),
                },
                GtfsFeedTarget {
                    id: "wroclaw".into(),
                    url: "https://www.wroclaw.pl/open-data/87b09b32-f076-4475-8ec9-6020ed1f9ac0/OtwartyWroclaw_rozklad_jazdy_GTFS.zip".into(),
                    output: "wroclaw.zip".into(),
                    enabled: true,
                    preset: Some("default".into()),
                    priority: 40,
                    realtime_url: None,
                    headers: HashMap::new(),
                },
                GtfsFeedTarget {
                    id: "gdansk".into(),
                    url: "https://ckan.multimediagdansk.pl/dataset/c24aa637-3619-4dc2-a171-a23eec8f2172/resource/30e783e4-2bec-4a7d-bb22-ee3e3b26ca96/download/gtfsgoogle.zip".into(),
                    output: "gdansk.zip".into(),
                    enabled: true,
                    preset: Some("default".into()),
                    priority: 40,
                    realtime_url: None,
                    headers: HashMap::new(),
                },
                GtfsFeedTarget {
                    id: "gzm".into(),
                    url: "https://github.com/TransportGZM-GTFS-mirror/TransportGZM-GTFS-extended-ver/releases/latest/download/TransportGZM-GTFS.zip".into(),
                    output: "gzm.zip".into(),
                    enabled: true,
                    preset: Some("default".into()),
                    priority: 40,
                    realtime_url: None,
                    headers: HashMap::new(),
                },
                GtfsFeedTarget {
                    id: "prague_pid".into(),
                    url: "https://data.pid.cz/PID_GTFS.zip".into(),
                    output: "prague_pid.zip".into(),
                    enabled: true,
                    preset: Some("default".into()),
                    priority: 50,
                    realtime_url: None,
                    headers: HashMap::new(),
                },
                GtfsFeedTarget {
                    id: "budapest_bkk".into(),
                    url: "https://go.bkk.hu/api/static/v1/public-gtfs/budapest_gtfs.zip".into(),
                    output: "budapest_bkk.zip".into(),
                    enabled: true,
                    preset: Some("default".into()),
                    priority: 50,
                    realtime_url: None,
                    headers: HashMap::new(),
                },
                GtfsFeedTarget {
                    id: "vienna_wl".into(),
                    url: "https://www.wienerlinien.at/ogd_realtime/doku/ogd/gtfs/gtfs.zip".into(),
                    output: "vienna_wl.zip".into(),
                    enabled: true,
                    preset: Some("default".into()),
                    priority: 50,
                    realtime_url: None,
                    headers: HashMap::new(),
                },
                GtfsFeedTarget {
                    id: "hsl".into(),
                    url: "https://infopalvelut.storage.hsldev.com/gtfs/hsl.zip".into(),
                    output: "hsl.zip".into(),
                    enabled: true,
                    preset: Some("default".into()),
                    priority: 50,
                    realtime_url: None,
                    headers: HashMap::new(),
                },
            ],
            osm_extracts: vec![
                OsmExtractTarget {
                    id: "mazowieckie".into(),
                    url: "https://download.geofabrik.de/europe/poland/mazowieckie-latest.osm.pbf".into(),
                    output: "mazowieckie-latest.osm.pbf".into(),
                    enabled: true,
                },
                OsmExtractTarget {
                    id: "malopolskie".into(),
                    url: "https://download.geofabrik.de/europe/poland/malopolskie-latest.osm.pbf".into(),
                    output: "malopolskie-latest.osm.pbf".into(),
                    enabled: true,
                },
                OsmExtractTarget {
                    id: "dolnoslaskie".into(),
                    url: "https://download.geofabrik.de/europe/poland/dolnoslaskie-latest.osm.pbf".into(),
                    output: "dolnoslaskie-latest.osm.pbf".into(),
                    enabled: true,
                },
                OsmExtractTarget {
                    id: "pomorskie".into(),
                    url: "https://download.geofabrik.de/europe/poland/pomorskie-latest.osm.pbf".into(),
                    output: "pomorskie-latest.osm.pbf".into(),
                    enabled: true,
                },
                OsmExtractTarget {
                    id: "slaskie".into(),
                    url: "https://download.geofabrik.de/europe/poland/slaskie-latest.osm.pbf".into(),
                    output: "slaskie-latest.osm.pbf".into(),
                    enabled: true,
                },
                OsmExtractTarget {
                    id: "poland".into(),
                    url: "https://download.geofabrik.de/europe/poland-latest.osm.pbf".into(),
                    output: "poland-latest.osm.pbf".into(),
                    enabled: false,
                },
                OsmExtractTarget {
                    id: "czech_republic".into(),
                    url: "https://download.geofabrik.de/europe/czech-republic-latest.osm.pbf".into(),
                    output: "czech-republic-latest.osm.pbf".into(),
                    enabled: true,
                },
                OsmExtractTarget {
                    id: "hungary".into(),
                    url: "https://download.geofabrik.de/europe/hungary-latest.osm.pbf".into(),
                    output: "hungary-latest.osm.pbf".into(),
                    enabled: true,
                },
                OsmExtractTarget {
                    id: "austria".into(),
                    url: "https://download.geofabrik.de/europe/austria-latest.osm.pbf".into(),
                    output: "austria-latest.osm.pbf".into(),
                    enabled: true,
                },
                OsmExtractTarget {
                    id: "finland".into(),
                    url: "https://download.geofabrik.de/europe/finland-latest.osm.pbf".into(),
                    output: "finland-latest.osm.pbf".into(),
                    enabled: true,
                },
            ],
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
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let writer = BufWriter::new(File::create(path)?);
        serde_json::to_writer_pretty(writer, self)?;
        Ok(())
    }
}
