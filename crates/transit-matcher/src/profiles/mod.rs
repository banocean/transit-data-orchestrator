pub mod austria;
pub mod czech_republic;
pub mod estonia;
pub mod finland;
pub mod germany;
pub mod hungary;
pub mod italy;
pub mod lithuania;
pub mod names;
pub mod netherlands;
pub mod norway;
pub mod poland;
pub mod portugal;
pub mod slovakia;

use crate::config::{Catalog, CrossFeedRules};

/// Builds the complete built-in catalog of all 13 countries, regions, feeds, and cross-feed rules.
pub fn default_catalog() -> Catalog {
    Catalog {
        countries: vec![
            poland::country(),
            finland::country(),
            germany::country(),
            austria::country(),
            czech_republic::country(),
            slovakia::country(),
            estonia::country(),
            lithuania::country(),
            hungary::country(),
            italy::country(),
            portugal::country(),
            netherlands::country(),
            norway::country(),
        ],
        global_cross_feed: CrossFeedRules::new(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::fs;
    use std::path::Path;

    use serde::Deserialize;

    use super::*;

    #[derive(Deserialize)]
    struct FetcherFeedTarget {
        id: String,
        #[serde(default = "default_true")]
        enabled: bool,
    }

    fn default_true() -> bool {
        true
    }

    #[derive(Deserialize)]
    struct FetcherManifest {
        #[serde(default)]
        gtfs_feeds: Vec<FetcherFeedTarget>,
        #[serde(default)]
        osm_extracts: Vec<FetcherFeedTarget>,
    }

    #[test]
    fn catalog_validates_cleanly() {
        let catalog = default_catalog();
        catalog
            .validate_all()
            .expect("built-in catalog must pass all config & uniqueness invariants");
    }

    #[test]
    fn execution_plan_auto_orders_bus_regions_before_rail_only() {
        let catalog = default_catalog();
        let plan = catalog
            .build_execution_plan(Some(&["poland".to_string()]), None, None)
            .expect("poland execution plan");
        assert!(plan.len() >= 17);
        // Rail-only `poland_trains` must always come after all bus+rail regions for RailCapture reuse.
        let last = plan.last().expect("non-empty plan");
        assert_eq!(last.id, "poland_trains");
        assert!(!last.needs_buses());
        assert!(plan[..plan.len() - 1].iter().all(|region| region.needs_buses()));
    }

    #[test]
    fn catalog_matches_transit_fetcher_manifests_in_full_parity() {
        let catalog = default_catalog();
        let feeds_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../transit-fetcher/feeds");
        assert!(
            feeds_dir.is_dir(),
            "expected transit-fetcher manifests at {}",
            feeds_dir.display()
        );

        let mut fetcher_gtfs_enabled: HashSet<String> = HashSet::new();
        let mut fetcher_osm_enabled: HashSet<String> = HashSet::new();
        let mut fetcher_countries: HashSet<String> = HashSet::new();

        for entry in fs::read_dir(&feeds_dir).expect("read feeds dir") {
            let path = entry.expect("dir entry").path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let country = path
                .file_stem()
                .and_then(|s| s.to_str())
                .expect("country stem")
                .to_string();
            fetcher_countries.insert(country);

            let raw = fs::read_to_string(&path).expect("read manifest json");
            let manifest: FetcherManifest =
                serde_json::from_str(&raw).expect("parse fetcher manifest");
            for feed in manifest.gtfs_feeds {
                if feed.enabled {
                    assert!(
                        fetcher_gtfs_enabled.insert(feed.id.clone()),
                        "duplicate enabled gtfs feed in fetcher: {}",
                        feed.id
                    );
                }
            }
            for osm in manifest.osm_extracts {
                if osm.enabled {
                    assert!(
                        fetcher_osm_enabled.insert(osm.id.clone()),
                        "duplicate enabled osm extract in fetcher: {}",
                        osm.id
                    );
                }
            }
        }

        let catalog_countries: HashSet<String> =
            catalog.countries.iter().map(|c| c.id.clone()).collect();
        assert_eq!(
            catalog_countries, fetcher_countries,
            "country mismatch between transit-matcher profiles and transit-fetcher/feeds/*.json"
        );

        let catalog_gtfs: HashSet<String> = catalog
            .all_feeds()
            .map(|(_, feed)| feed.id.clone())
            .collect();
        assert_eq!(
            catalog_gtfs, fetcher_gtfs_enabled,
            "GTFS feed ID mismatch between transit-matcher profiles and transit-fetcher/feeds/*.json"
        );

        let catalog_osm: HashSet<String> = catalog
            .all_regions()
            .flat_map(|region| region.osm_extracts.iter().cloned())
            .collect();
        assert_eq!(
            catalog_osm, fetcher_osm_enabled,
            "OSM extract ID mismatch between transit-matcher profiles and transit-fetcher/feeds/*.json"
        );
    }
}
