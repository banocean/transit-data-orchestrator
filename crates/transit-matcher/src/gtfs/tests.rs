use std::collections::HashSet;
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;

use transit_registry::TransitMode;
use zip::write::SimpleFileOptions;

use crate::config::{CrossFeedRules, FeedProfile, RouteSelector};

use super::load_gtfs;

fn write_test_gtfs_zip(files: &[(&str, &[u8])]) -> PathBuf {
    let directory = std::env::temp_dir().join(format!(
        "transit_matcher_gtfs_test_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let zip_path = directory.join("feed.zip");
    let file = File::create(&zip_path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let options = SimpleFileOptions::default();
    for (name, content) in files {
        zip.start_file(*name, options).unwrap();
        zip.write_all(content).unwrap();
    }
    zip.finish().unwrap();
    zip_path
}

#[test]
fn loads_bom_csv_collects_multi_trip_union_and_filters_bbox_outliers() {
    let stops_with_bom = concat!(
        "\u{feff}stop_id,stop_name,stop_code,platform_code,stop_lat,stop_lon,parent_station,location_type\n",
        "P1,Main Station,,,52.2300,21.0100,,1\n",
        "S1,Stop A 01,,,52.2301,21.0101,P1,0\n",
        "S2,Stop B 02,,,52.2350,21.0150,,0\n",
        "S3,Stop C 03,,,52.2400,21.0200,,0\n",
        "S4,Variant Only Stop,,,52.2450,21.0250,,0\n",
        "S5,Stop D 05,,,52.2500,21.0300,,0\n",
        "S6,Stop E 06,,,52.2550,21.0350,,0\n",
        "BAD_ZERO,Null Island,,,0.0,0.0,,0\n",
        "OUTLIER,Swapped LatLng,,,21.0100,52.2300,,0\n"
    );
    let routes = concat!(
        "route_id,agency_id,route_short_name,route_long_name,route_type\n",
        "R1,AG1,17,North Line,0\n",
        "R_SUP,AG_DUP,S1,Duplicate SKM,2\n"
    );
    let trips = concat!(
        "route_id,service_id,trip_id,trip_headsign,shape_id\n",
        "R1,WKD,T1,North,SH1\n",
        "R1,WKD,T2,North Variant,SH1\n",
        "R_SUP,WKD,T_SUP,Airport,SH1\n"
    );
    let stop_times = concat!(
        "trip_id,arrival_time,departure_time,stop_id,stop_sequence\n",
        "T1,08:00:00,08:00:00,S1,1\n",
        "T1,08:02:00,08:02:00,S2,2\n",
        "T1,08:04:00,08:04:00,S3,3\n",
        "T1,08:06:00,08:06:00,S5,4\n",
        "T1,08:08:00,08:08:00,S6,5\n",
        "T2,09:00:00,09:00:00,S1,1\n",
        "T2,09:05:00,09:05:00,S4,3\n",
        "T2,09:09:00,09:09:00,OUTLIER,6\n",
        "T_SUP,08:00:00,08:00:00,S1,1\n"
    );
    let shapes = concat!(
        "shape_id,shape_pt_lat,shape_pt_lon,shape_pt_sequence\n",
        "SH1,52.2301,21.0101,1\n",
        "SH1,52.2550,21.0350,2\n"
    );

    let zip_path = write_test_gtfs_zip(&[
        ("stops.txt", stops_with_bom.as_bytes()),
        ("routes.txt", routes.as_bytes()),
        ("trips.txt", trips.as_bytes()),
        ("stop_times.txt", stop_times.as_bytes()),
        ("shapes.txt", shapes.as_bytes()),
    ]);

    let profile = FeedProfile::new("test_feed");
    let cross_feed = CrossFeedRules::new().suppress_agency_when_feed_present(
        "test_feed",
        "AG_DUP",
        "preferred_feed",
    );
    let active_feeds: HashSet<String> = ["test_feed".into(), "preferred_feed".into()]
        .into_iter()
        .collect();

    let data = load_gtfs(&zip_path, &profile, &cross_feed, &active_feeds).expect("load_gtfs");
    assert_eq!(data.stats.routes_loaded, 1);
    assert_eq!(data.stats.routes_suppressed, 1);
    assert_eq!(data.stats.malformed_stop_rows, 1);
    assert_eq!(data.stats.outlier_stops_excluded_from_bbox, 1);
    assert_eq!(data.patterns.len(), 1);
    assert!(data.patterns[0].ordered_stop_ids.contains(&"S4".to_string()));
    assert!(data.stops.iter().any(|stop| stop.stop_id == "S4"));

    let stop_s1 = data.stops.iter().find(|stop| stop.stop_id == "S1").unwrap();
    assert_eq!(stop_s1.parent_station.as_deref(), Some("P1"));
    assert_eq!(stop_s1.clean_name, "Stop A");
    assert_eq!(stop_s1.clean_code.as_deref(), Some("01"));
    assert!(data.bbox.max_lng < 22.0);
    assert!(data.bbox.min_lat > 51.0);

    let mut overridden = FeedProfile::new("test_feed");
    overridden.overrides.override_route_mode(
        RouteSelector::short_name_mode("17", TransitMode::Tram),
        TransitMode::Ferry,
    );
    let overridden_data =
        load_gtfs(&zip_path, &overridden, &CrossFeedRules::new(), &active_feeds).unwrap();
    let route_r1 = overridden_data
        .patterns
        .iter()
        .find(|pattern| pattern.route_id == "R1")
        .unwrap();
    assert_eq!(route_r1.mode, TransitMode::Ferry);
    assert!(!route_r1.force_raw_gtfs_shape);
    assert!(
        overridden
            .config
            .modes
            .get(route_r1.mode)
            .allow_raw_gtfs_shape_fallback
    );

    let _ = std::fs::remove_dir_all(zip_path.parent().unwrap());
}
