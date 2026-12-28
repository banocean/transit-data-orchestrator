use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use transit_matcher::config::hooks::DEFAULT_REGION_HOOKS;
use transit_matcher::config::{
    CrossFeedRules, FeedProfile, MatchConfig, NamePolicy, OsmOverrides, RouteSelector, StopRef,
    StopSelector,
};
use transit_matcher::geo::BBox;
use transit_matcher::gtfs::load_gtfs;
use transit_matcher::gtfs::schedules::load_schedules;
use transit_matcher::matcher::MatchSession;
use transit_matcher::osm::tags::is_platform_tags;
use transit_matcher::report::verify::build_verification_summary;
use transit_matcher::report::{MatchReport, ReportDiff};
use transit_registry::TransitRegistryBuilder;
use transit_registry::schedules::CalendarDate;
use transit_registry::snapshot::TransitSnapshot;
use zip::write::SimpleFileOptions;

fn temp_test_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "transit_matcher_it_{label}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_gtfs_zip(dir: &Path, name: &str, files: &[(&str, &str)]) -> PathBuf {
    let path = dir.join(name);
    let file = File::create(&path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let opts = SimpleFileOptions::default();
    for (fname, content) in files {
        zip.start_file(*fname, opts).unwrap();
        zip.write_all(content.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    path
}

#[test]
fn platform_edge_is_never_classified_as_physical_platform() {
    assert!(!is_platform_tags([("railway", "platform_edge")]));
    assert!(!is_platform_tags([
        ("railway", "platform_edge"),
        ("public_transport", "platform"),
    ]));
    assert!(is_platform_tags([("railway", "platform")]));
    assert!(is_platform_tags([("public_transport", "platform")]));
    assert!(is_platform_tags([("highway", "platform")]));
}

#[test]
fn synthetic_multi_feed_ferry_aerial_overrides_suppression_order_independence_and_snapshot() {
    let dir = temp_test_dir("multi_feed");

    // Feed A (local municipal feed, priority 10): has a Ferry route (mode 4) + AerialLift route (mode 6)
    // + a Bus route whose stop is pinned via FeedOverrides::pin_stop_point.
    let zip_a = write_gtfs_zip(
        &dir,
        "local_city.zip",
        &[
            (
                "stops.txt",
                "\u{feff}stop_id,stop_name,stop_code,platform_code,stop_lat,stop_lon,parent_station,location_type\n\
                 F1,Pier North,,,60.1650,24.9550,HUB_HARBOR,0\n\
                 F2,Island Pier,,,60.1450,24.9850,,0\n\
                 A1,Cable Base,,,60.1660,24.9560,HUB_HARBOR,0\n\
                 A2,Hill Top,,,60.1720,24.9620,,0\n\
                 B1,Harbor Square 01,,,60.1655,24.9555,,0\n\
                 B2,Harbor Square 02,,,60.1656,24.9557,,0\n\
                 IGN_STOP,Ghost Stop,,,60.1658,24.9558,,0\n",
            ),
            (
                "routes.txt",
                "route_id,agency_id,route_short_name,route_long_name,route_type\n\
                 R_FERRY,CITY,F1,Island Ferry,4\n\
                 R_AERIAL,CITY,C1,Hill Gondola,6\n\
                 R_BUS_RAW,CITY,B1,Harbor Shuttle,3\n",
            ),
            (
                "trips.txt",
                "route_id,service_id,trip_id,trip_headsign,shape_id\n\
                 R_FERRY,DAILY,TF1,Island,SH_F\n\
                 R_AERIAL,DAILY,TA1,Hill Top,SH_A\n\
                 R_BUS_RAW,DAILY,TB1,Harbor,SH_B\n",
            ),
            (
                "stop_times.txt",
                "trip_id,arrival_time,departure_time,stop_id,stop_sequence\n\
                 TF1,08:00:00,08:00:00,F1,1\n\
                 TF1,08:15:00,08:15:00,F2,2\n\
                 TA1,09:00:00,09:00:00,A1,1\n\
                 TA1,09:05:00,09:05:00,A2,2\n\
                 TB1,10:00:00,10:00:00,B1,1\n\
                 TB1,10:02:00,10:02:00,B2,2\n\
                 TB1,10:03:00,10:03:00,IGN_STOP,3\n",
            ),
            (
                "shapes.txt",
                "shape_id,shape_pt_lat,shape_pt_lon,shape_pt_sequence\n\
                 SH_F,60.1650,24.9550,1\n\
                 SH_F,60.1550,24.9700,2\n\
                 SH_F,60.1450,24.9850,3\n\
                 SH_A,60.1660,24.9560,1\n\
                 SH_A,60.1720,24.9620,2\n\
                 SH_B,60.1655,24.9555,1\n\
                 SH_B,60.1656,24.9557,2\n",
            ),
            (
                "calendar_dates.txt",
                "service_id,date,exception_type\nDAILY,20260601,1\n",
            ),
        ],
    );

    // Feed B (regional aggregator, priority 25): duplicates CITY ferry (to be suppressed via CrossFeedRules)
    // and adds its own Ferry route serving the same Pier North stop (different name casing -> tests priority merge!).
    let zip_b = write_gtfs_zip(
        &dir,
        "regional_agg.zip",
        &[
            (
                "stops.txt",
                "stop_id,stop_name,stop_code,platform_code,stop_lat,stop_lon,parent_station,location_type\n\
                 REG_F1,Pier North (Regional),,,60.16501,24.95501,,0\n\
                 REG_F3,Outer Island,,,60.1300,25.0000,,0\n",
            ),
            (
                "routes.txt",
                "route_id,agency_id,route_short_name,route_long_name,route_type\n\
                 DUP_CITY,CITY_DUP,F1,Duplicate Ferry,4\n\
                 REG_FERRY,REG,F9,Regional Ferry,4\n",
            ),
            (
                "trips.txt",
                "route_id,service_id,trip_id,trip_headsign,shape_id\n\
                 DUP_CITY,DAILY,TDUP,Island,\n\
                 REG_FERRY,DAILY,TREG,Outer Island,\n",
            ),
            (
                "stop_times.txt",
                "trip_id,arrival_time,departure_time,stop_id,stop_sequence\n\
                 TDUP,08:00:00,08:00:00,REG_F1,1\n\
                 TDUP,08:20:00,08:20:00,REG_F3,2\n\
                 TREG,11:00:00,11:00:00,REG_F1,1\n\
                 TREG,11:30:00,11:30:00,REG_F3,2\n",
            ),
            (
                "calendar_dates.txt",
                "service_id,date,exception_type\nDAILY,20260601,1\n",
            ),
        ],
    );

    let run_order = |reverse: bool| {
        let mut feed_a = FeedProfile::new("local_city")
            .with_priority(10)
            .with_names(NamePolicy::finnish());
        feed_a.overrides.ignore_stop(StopSelector::id("IGN_STOP"));
        feed_a
            .overrides
            .pin_stop_point(StopSelector::id("B1"), [24.9555, 60.1655]);
        feed_a
            .overrides
            .pin_stop_point(StopSelector::id("B2"), [24.9557, 60.1656]);
        feed_a
            .overrides
            .use_raw_gtfs_shape(RouteSelector::short_name("B1"));

        let feed_b = FeedProfile::new("regional_agg")
            .with_priority(25)
            .with_names(NamePolicy::finnish());

        let cross_feed = CrossFeedRules::new()
            .suppress_agency_when_feed_present("regional_agg", "CITY_DUP", "local_city")
            .force_stop_merge(
                StopRef::new("local_city", StopSelector::id("F1")),
                StopRef::new("regional_agg", StopSelector::id("REG_F1")),
            )
            // Rule referencing an unloaded feed must NOT be flagged stale!
            .link_transfer(
                StopRef::new("local_city", StopSelector::id("F1")),
                StopRef::new("unloaded_feed", StopSelector::id("X")),
            )
            // Rule where both feeds ARE loaded and selector matches nothing MUST be flagged stale!
            .link_transfer(
                StopRef::new("local_city", StopSelector::id("DOES_NOT_EXIST")),
                StopRef::new("regional_agg", StopSelector::id("REG_F3")),
            );

        let active: HashSet<String> = ["local_city".into(), "regional_agg".into()]
            .into_iter()
            .collect();

        let gtfs_a = load_gtfs(&zip_a, &feed_a, &cross_feed, &active).unwrap();
        let gtfs_b = load_gtfs(&zip_b, &feed_b, &cross_feed, &active).unwrap();
        assert_eq!(gtfs_b.stats.routes_suppressed, 1);

        let mut union_bbox = BBox::empty();
        union_bbox.include_bbox(gtfs_a.bbox);
        union_bbox.include_bbox(gtfs_b.bbox);

        // Assemble an empty OsmData (zero tracks!) to verify Ferry + AerialLift + raw_gtfs_shape
        // work cleanly with ZERO OSM track network!
        let osm_empty = transit_matcher::osm::assemble_from_rail_capture(
            &[],
            &transit_matcher::osm::RailCapture::default(),
            &transit_matcher::osm::OsmLoadContext {
                bbox: union_bbox,
                config: &MatchConfig::default(),
                osm_overrides: &OsmOverrides::default(),
                station_names: &NamePolicy::finnish(),
                region_hooks: &DEFAULT_REGION_HOOKS,
            },
        )
        .unwrap();

        let mut builder = TransitRegistryBuilder::new();
        let mut session = MatchSession::new();
        let (fid_a, fid_b);
        if !reverse {
            fid_a = builder.register_feed("local_city");
            fid_b = builder.register_feed("regional_agg");
            session.ingest_region(
                &[(fid_a, &feed_a, &gtfs_a), (fid_b, &feed_b, &gtfs_b)],
                osm_empty,
                &MatchConfig::default(),
                &NamePolicy::finnish(),
                &mut builder,
            );
        } else {
            fid_b = builder.register_feed("regional_agg");
            fid_a = builder.register_feed("local_city");
            session.ingest_region(
                &[(fid_b, &feed_b, &gtfs_b), (fid_a, &feed_a, &gtfs_a)],
                osm_empty,
                &MatchConfig::default(),
                &NamePolicy::finnish(),
                &mut builder,
            );
        }

        let stats = session.finish(&cross_feed, &mut builder);
        assert_eq!(stats.failed_routes, 0);
        assert_eq!(stats.failed_stops, 0);

        let registry = builder.finalize();
        let (schedules, sched_stats) = load_schedules(
            &[
                (fid_a, &feed_a, zip_a.clone()),
                (fid_b, &feed_b, zip_b.clone()),
            ],
            &registry,
            &cross_feed,
            &active,
        )
        .unwrap();

        // Feed A had 0 stale overrides; cross_feed has EXACTLY 1 stale rule (DOES_NOT_EXIST),
        // NOT the unloaded_feed rule!
        assert!(feed_a.overrides.stale_descriptions("local_city").is_empty());
        let stale_cross = cross_feed.stale_descriptions(&active);
        assert_eq!(stale_cross.len(), 1, "stale cross: {stale_cross:?}");
        assert!(stale_cross[0].contains("DOES_NOT_EXIST"));

        // Verify schedules respected suppression (DUP_CITY must have 0 departures!).
        assert_eq!(sched_stats.malformed_rows, 0);
        // F1 merged with REG_F1 -> has departures from BOTH local_city (08:00) AND regional_agg (11:00),
        // and NOT the suppressed DUP_CITY (08:00)!
        let pier = registry
            .stops
            .as_slice()
            .iter()
            .find(|s| s.display_name == "Pier North")
            .expect("priority-10 Pier North must win merged display_name");
        let deps = schedules.query_departures(
            pier.id,
            CalendarDate::from_yyyymmdd(20260601).unwrap(),
            0,
            86_400,
            20,
        );
        assert_eq!(deps.len(), 2, "expected 1 local + 1 regional ferry departure, not suppressed dup");

        // Snapshot roundtrip check!
        let snap_path = dir.join(if reverse { "rev.rkyv" } else { "fwd.rkyv" });
        let snapshot = TransitSnapshot::new(registry, schedules);
        let bytes = snapshot.save(&snap_path).unwrap();
        assert!(bytes > 64);
        TransitSnapshot::load(&snap_path).unwrap()
    };

    let snap_fwd = run_order(false);
    let snap_rev = run_order(true);

    // Order-independence: identical stop count, display names, codes, modes, and stable_ids!
    assert_eq!(snap_fwd.registry.stops.len(), snap_rev.registry.stops.len());
    for (a, b) in snap_fwd
        .registry
        .stops
        .as_slice()
        .iter()
        .zip(snap_rev.registry.stops.as_slice())
    {
        assert_eq!(a.stable_id, b.stable_id);
        assert_eq!(a.display_name, b.display_name);
        assert_eq!(a.stop_code, b.stop_code);
        assert_eq!(a.modes, b.modes);
    }

    // Verify all 4 active routes (F1, C1, B1, F9) matched cleanly with Ferry + AerialLift + Bus!
    let summary = build_verification_summary(&snap_fwd.registry, Some(&snap_fwd.schedules));
    assert_eq!(summary.routes, 4);
    assert_eq!(summary.routes_by_mode.get("ferry"), Some(&2));
    assert_eq!(summary.routes_by_mode.get("aerial_lift"), Some(&1));
    assert_eq!(summary.routes_by_mode.get("bus"), Some(&1));
    assert_eq!(summary.routes_with_gaps, 0);
    assert_eq!(summary.routes_with_zero_stops, 0);
    assert_eq!(summary.bus_stops_with_station_id, 0);

    // F1 and A1 shared parent_station HUB_HARBOR -> must be transfer-linked!
    let f1 = snap_fwd
        .registry
        .stops
        .as_slice()
        .iter()
        .find(|s| s.display_name == "Pier North")
        .unwrap();
    let a1 = snap_fwd
        .registry
        .stops
        .as_slice()
        .iter()
        .find(|s| s.display_name == "Cable Base")
        .unwrap();
    assert!(
        snap_fwd.registry.stops.connected(f1.id).contains(&a1.id),
        "GTFS parent_station must link transfer stops"
    );

    // IGN_STOP must have been dropped by FeedOverrides::ignore_stop!
    assert!(
        !snap_fwd
            .registry
            .stops
            .as_slice()
            .iter()
            .any(|s| s.display_name.contains("Ghost"))
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_config_and_diff_reports_subcommands_work_end_to_end() {
    let bin = env!("CARGO_BIN_EXE_transit-matcher");

    let out_validate = Command::new(bin)
        .args(["config", "validate"])
        .output()
        .expect("run config validate");
    assert!(
        out_validate.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_validate.stderr)
    );
    let stdout = String::from_utf8_lossy(&out_validate.stdout);
    assert!(stdout.contains("13 countries"));
    assert!(stdout.contains("38 feeds"));

    let out_show = Command::new(bin)
        .args(["config", "show", "warsaw_wtp", "--json"])
        .output()
        .expect("run config show --json");
    assert!(out_show.status.success());
    let parsed_cfg: MatchConfig =
        serde_json::from_slice(&out_show.stdout).expect("valid MatchConfig JSON");
    assert_eq!(parsed_cfg.modes.rail.max_stop_osm_feature_m, 200.0);

    let out_diff = Command::new(bin)
        .args(["config", "diff", "helsinki_hsl"])
        .output()
        .expect("run config diff");
    assert!(out_diff.status.success());
    assert!(String::from_utf8_lossy(&out_diff.stdout).contains("helsinki_hsl_hooks"));

    // Invalid feed must exit non-zero cleanly (no panic).
    let out_bad = Command::new(bin)
        .args(["config", "show", "no_such_feed"])
        .output()
        .expect("run config show bad");
    assert!(!out_bad.status.success());

    // `run` with no selectors must exit non-zero cleanly.
    let out_empty_run = Command::new(bin)
        .args(["run"])
        .output()
        .expect("run without selectors");
    assert!(!out_empty_run.status.success());

    // `diff-reports --json` roundtrip on two report JSONs.
    let dir = temp_test_dir("diff_reports");
    let r1 = MatchReport {
        total_elapsed_ms: 1200,
        canonical_stops: 50,
        canonical_routes: 10,
        stations: 4,
        platforms: 12,
        segments: 30,
        junctions: 15,
        failed_routes: 2,
        failed_stops: 1,
        total_snap_failures: 3,
        total_route_gaps: 1,
        rail_capture_reuses: 0,
        schedules: None,
        regions: vec![],
        feeds: vec![],
        stale_overrides: vec!["feed_x: ignore_stop(stop_id=\"1\")".into()],
    };
    let mut r2 = r1.clone();
    r2.canonical_routes = 12;
    r2.failed_routes = 0;
    r2.stale_overrides.clear();
    let p1 = dir.join("old.json");
    let p2 = dir.join("new.json");
    r1.save_json(&p1).unwrap();
    r2.save_json(&p2).unwrap();

    let out_dr = Command::new(bin)
        .args([
            "diff-reports",
            p1.to_str().unwrap(),
            p2.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run diff-reports");
    assert!(out_dr.status.success());
    let diff: ReportDiff = serde_json::from_slice(&out_dr.stdout).expect("valid ReportDiff JSON");
    assert_eq!(diff.canonical_routes_delta, 2);
    assert_eq!(diff.failed_routes_delta, -2);
    assert_eq!(diff.resolved_stale_overrides.len(), 1);

    let _ = fs::remove_dir_all(&dir);
}
