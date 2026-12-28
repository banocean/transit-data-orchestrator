pub mod config;
pub mod error;
pub mod fast_hash;
pub mod geo;
pub mod gtfs;
pub mod matcher;
pub mod osm;
pub mod profiles;
pub mod report;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use transit_registry::schedules::ScheduleStore;
use transit_registry::snapshot::TransitSnapshot;
use transit_registry::{FeedId, TransitRegistryBuilder};

pub use config::{
    Catalog, CountrySpec, CrossFeedRules, FeedHooks, FeedOverrides, FeedProfile, MatchConfig,
    NamePolicy, OsmLookupView, OsmOverrides, RegionHooks, RegionSpec, RouteSelector,
    StopPlacementMatch, StopRef, StopSelector,
};
pub use error::{MatcherError, MatcherResult};
pub use matcher::MatchSession;
pub use profiles::default_catalog;
pub use report::{FeedReport, MatchReport, RegionReport, ReportDiff, diff_reports};

/// Options controlling a batch map-matching run.
#[derive(Debug, Clone)]
pub struct RunOptions {
    pub gtfs_dir: PathBuf,
    pub osm_dir: PathBuf,
    pub include_schedules: bool,
    pub no_buses_override: bool,
    pub verbose: bool,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            gtfs_dir: PathBuf::from("data/gtfs"),
            osm_dir: PathBuf::from("data/osm"),
            include_schedules: true,
            no_buses_override: false,
            verbose: true,
        }
    }
}

/// Complete result of a map-matching run: ready-to-save [`TransitSnapshot`] + structured [`MatchReport`].
pub struct MatchRunOutput {
    pub snapshot: TransitSnapshot,
    pub report: MatchReport,
}

fn canonical_path(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Executes a pre-selected plan of [`RegionSpec`]s with automatic `RailCapture` ordering & reuse,
/// deterministic cross-region stop consolidation, per-feed schedule loading, and stale-override detection.
pub fn run_execution_plan(
    mut plan: Vec<RegionSpec>,
    cross_feed: CrossFeedRules,
    options: &RunOptions,
) -> MatcherResult<MatchRunOutput> {
    if options.no_buses_override {
        for region in &mut plan {
            for feed in &mut region.feeds {
                feed.config.include_buses = false;
            }
        }
    }

    for region in &plan {
        region.validate()?;
    }

    // Auto-order bus+rail regions before rail-only regions sharing OSM extracts.
    plan.sort_by_key(|r| !r.needs_buses());

    // Reset all override hit counters cleanly before running.
    cross_feed.reset_hits();
    for region in &plan {
        region.osm_overrides.reset_hits();
        for feed in &region.feeds {
            feed.overrides.reset_hits();
        }
    }

    let resolved_batches: Vec<(RegionSpec, Vec<PathBuf>, Vec<PathBuf>)> = plan
        .into_iter()
        .map(|region| {
            let osm_paths = region.osm_paths(&options.osm_dir);
            let gtfs_paths = region
                .feeds
                .iter()
                .map(|f| f.gtfs_path(&options.gtfs_dir))
                .collect();
            (region, osm_paths, gtfs_paths)
        })
        .collect();

    run_resolved_batches(resolved_batches, cross_feed, options)
}

/// Runs an ad-hoc matching batch directly from explicit `.osm.pbf` and `.zip` paths,
/// optionally inheriting configuration/hooks from `template_profile`.
pub fn run_adhoc(
    osm_paths: Vec<PathBuf>,
    gtfs_paths: Vec<PathBuf>,
    template_profile: Option<FeedProfile>,
    station_names: Option<NamePolicy>,
    region_hooks: Option<&'static dyn RegionHooks>,
    options: &RunOptions,
) -> MatcherResult<MatchRunOutput> {
    if osm_paths.is_empty() {
        return Err(MatcherError::config(
            "adhoc",
            "at least one --osm .osm.pbf file is required",
        ));
    }
    if gtfs_paths.is_empty() {
        return Err(MatcherError::config(
            "adhoc",
            "at least one --gtfs .zip file is required",
        ));
    }

    let mut feeds = Vec::with_capacity(gtfs_paths.len());
    for (idx, path) in gtfs_paths.iter().enumerate() {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("adhoc")
            .to_string();
        let mut profile = match &template_profile {
            Some(tpl) => {
                let mut cloned = tpl.clone();
                if gtfs_paths.len() > 1 {
                    cloned.id = stem;
                }
                cloned
            }
            None => FeedProfile::new(stem).with_priority((idx as u8).saturating_add(10)),
        };
        if options.no_buses_override {
            profile.config.include_buses = false;
        }
        profile.overrides.reset_hits();
        profile.validate()?;
        feeds.push(profile);
    }

    let mut region = RegionSpec::new("adhoc", "adhoc")
        .osm(
            osm_paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>(),
        )
        .feeds(feeds);
    if let Some(names) = station_names {
        region = region.with_station_names(names);
    } else if let Some(ref tpl) = template_profile {
        region = region.with_station_names(tpl.names.clone());
    }
    if let Some(hooks) = region_hooks {
        region = region.with_region_hooks(hooks);
    }

    run_resolved_batches(
        vec![(region, osm_paths, gtfs_paths)],
        CrossFeedRules::new(),
        options,
    )
}

fn run_resolved_batches(
    batches: Vec<(RegionSpec, Vec<PathBuf>, Vec<PathBuf>)>,
    cross_feed: CrossFeedRules,
    options: &RunOptions,
) -> MatcherResult<MatchRunOutput> {
    let total_start = Instant::now();

    let active_feeds: HashSet<String> = batches
        .iter()
        .flat_map(|(r, _, _)| r.feeds.iter().map(|f| f.id.clone()))
        .collect();

    // Identify OSM PBF files that will be needed by any rail-only region so earlier bus+rail
    // passes capture rail/station anatomy once into memory.
    let mut rail_needed_files: HashSet<PathBuf> = HashSet::new();
    for (region, osm_paths, _) in &batches {
        if !region.needs_buses() {
            for path in osm_paths {
                rail_needed_files.insert(canonical_path(path));
            }
        }
    }
    let mut rail_capture = osm::RailCapture::default();
    let mut rail_capture_reuses = 0usize;

    let mut builder = TransitRegistryBuilder::new();
    let mut session = MatchSession::new();
    let mut schedule_inputs: Vec<(FeedId, FeedProfile, PathBuf)> = Vec::new();
    let mut region_reports: Vec<RegionReport> = Vec::with_capacity(batches.len());
    let mut feed_reports: Vec<FeedReport> = Vec::new();
    let mut stale_overrides: Vec<String> = Vec::new();
    let mut loaded_feeds: HashSet<String> = HashSet::new();

    for (batch_idx, (region, osm_paths, gtfs_paths)) in batches.iter().enumerate() {
        let effective_osm_cfg = region.effective_osm_config();
        if options.verbose {
            println!(
                "\n=== Region {}/{}: '{}' ({} OSM, {} GTFS, buses={}) ===",
                batch_idx + 1,
                batches.len(),
                region.id,
                osm_paths.len(),
                region.feeds.len(),
                region.needs_buses(),
            );
        }

        // 1. Load GTFS feeds for this region and compute union BBox.
        let mut loaded_gtfs: Vec<(FeedId, &FeedProfile, gtfs::GtfsData)> =
            Vec::with_capacity(region.feeds.len());
        let mut union_bbox = geo::BBox::empty();

        for (feed, gtfs_path) in region.feeds.iter().zip(gtfs_paths.iter()) {
            let t0 = Instant::now();
            let data = gtfs::load_gtfs(gtfs_path, feed, &cross_feed, &active_feeds)?;
            if options.verbose {
                println!(
                    "  GTFS '{}': {} patterns, {} mode-stops (suppressed={}, ignored={}, outliers={}) in {:.2?}",
                    feed.id,
                    data.patterns.len(),
                    data.stops.len(),
                    data.stats.routes_suppressed,
                    data.stats.routes_ignored,
                    data.stats.outlier_stops_excluded_from_bbox,
                    t0.elapsed(),
                );
            }
            union_bbox.include_bbox(data.bbox);
            let feed_id = builder.register_feed(&feed.id);
            loaded_feeds.insert(feed.id.clone());
            schedule_inputs.push((feed_id, feed.clone(), gtfs_path.clone()));
            loaded_gtfs.push((feed_id, feed, data));
        }

        if !union_bbox.is_valid() {
            if options.verbose {
                println!(
                    "  [WARN] Skipping region '{}' because no valid GTFS coordinates were loaded",
                    region.id
                );
            }
            continue;
        }

        // 2. Load OSM network & station anatomy (reusing RailCapture when possible).
        let osm_start = Instant::now();
        let osm_ctx = osm::OsmLoadContext {
            bbox: union_bbox,
            config: &effective_osm_cfg,
            osm_overrides: &region.osm_overrides,
            station_names: &region.station_names,
            region_hooks: region.region_hooks,
        };

        let (osm_data, reused_rail_capture) = if !region.needs_buses()
            && let Some(reused) =
                osm::assemble_from_rail_capture(osm_paths, &rail_capture, &osm_ctx)
        {
            rail_capture_reuses += 1;
            if options.verbose {
                println!(
                    "  OSM '{}': reused RailCapture for {} PBF(s) (zero disk I/O) in {:.2?}",
                    region.id,
                    osm_paths.len(),
                    osm_start.elapsed(),
                );
            }
            (reused, true)
        } else {
            let capture_opt = (!rail_needed_files.is_empty()).then_some(&mut rail_capture);
            let loaded = osm::load_osm_data_with_rail_capture(
                osm_paths,
                &osm_ctx,
                capture_opt,
                Some(&rail_needed_files),
            )?;
            if options.verbose {
                println!(
                    "  OSM '{}': {} stations, {} platforms, {} stop_nodes, {} buildings, {} passages, {} exits in {:.2?}",
                    region.id,
                    loaded.station_nodes.len(),
                    loaded.platforms.len(),
                    loaded.stop_nodes.len(),
                    loaded.buildings.len(),
                    loaded.passages.len(),
                    loaded.exits.len(),
                    osm_start.elapsed(),
                );
            }
            (loaded, false)
        };
        let osm_load_ms = osm_start.elapsed().as_millis() as u64;

        // 3. Match routes & resolve stops in parallel, then immediately drop `osm_data` & `loaded_gtfs`.
        let match_start = Instant::now();
        let feed_refs: Vec<(FeedId, &FeedProfile, &gtfs::GtfsData)> = loaded_gtfs
            .iter()
            .map(|(fid, profile, data)| (*fid, *profile, data))
            .collect();
        let region_metrics = session.ingest_region(
            &feed_refs,
            osm_data,
            &effective_osm_cfg,
            &region.station_names,
            &mut builder,
        );
        let match_ms = match_start.elapsed().as_millis() as u64;

        if options.verbose {
            println!(
                "  Matched '{}': routes={} (failed={}), stops={} (failed={}), unique_shapes={}, gaps={} in {:.2?}",
                region.id,
                region_metrics.matched_patterns,
                region_metrics.failed_patterns,
                region_metrics.resolved_stops,
                region_metrics.failed_stops,
                region_metrics.unique_shapes_matched,
                region_metrics.total_route_gaps,
                match_start.elapsed(),
            );
        }

        for ((_, profile, data), fm) in loaded_gtfs.iter().zip(region_metrics.feed_metrics) {
            feed_reports.push(FeedReport {
                feed_id: profile.id.clone(),
                region_id: region.id.clone(),
                priority: profile.priority,
                gtfs_stats: data.stats.clone(),
                match_metrics: fm,
            });
        }

        region_reports.push(RegionReport {
            region_id: region.id.clone(),
            country: region.country.clone(),
            reused_rail_capture,
            osm_load_ms,
            match_ms,
            matched_patterns: region_metrics.matched_patterns,
            failed_patterns: region_metrics.failed_patterns,
            unique_shapes_matched: region_metrics.unique_shapes_matched,
            resolved_stops: region_metrics.resolved_stops,
            failed_stops: region_metrics.failed_stops,
            total_snap_failures: region_metrics.total_snap_failures,
            total_route_gaps: region_metrics.total_route_gaps,
        });

        stale_overrides.extend(region.osm_overrides.stale_descriptions(&region.id));
    }

    // 4. Deterministic cross-region stop consolidation, transfer linking, and route commit.
    let session_stats = session.finish(&cross_feed, &mut builder);
    let registry = builder.finalize();

    // 5. Load timetables into compact streaming ScheduleStore (per-feed FeedProfile!).
    let (schedules, schedule_stats) = if options.include_schedules {
        let sched_start = Instant::now();
        let refs: Vec<(FeedId, &FeedProfile, PathBuf)> = schedule_inputs
            .iter()
            .map(|(fid, profile, path)| (*fid, profile, path.clone()))
            .collect();
        let (store, sstats) =
            gtfs::schedules::load_schedules(&refs, &registry, &cross_feed, &active_feeds)?;
        if options.verbose {
            println!(
                "  Schedules: {} departures ({} freq-expanded), {} calendars, {} malformed rows in {:.2?}",
                sstats.departures_loaded,
                sstats.frequency_departures_expanded,
                sstats.calendars_loaded,
                sstats.malformed_rows,
                sched_start.elapsed(),
            );
        }
        (store, Some(sstats))
    } else {
        (ScheduleStore::empty(registry.stops.len()), None)
    };

    // 6. Collect stale overrides ONLY from loaded feeds and cross-feed rules whose feeds were ALL loaded!
    for (region, _, _) in &batches {
        for feed in &region.feeds {
            if loaded_feeds.contains(&feed.id) {
                stale_overrides.extend(feed.overrides.stale_descriptions(&feed.id));
            }
        }
    }
    stale_overrides.extend(cross_feed.stale_descriptions(&loaded_feeds));

    if options.verbose {
        for stale in &stale_overrides {
            eprintln!("[STALE OVERRIDE] {stale}");
        }
    }

    let report = MatchReport {
        total_elapsed_ms: total_start.elapsed().as_millis() as u64,
        canonical_stops: registry.stops.len(),
        canonical_routes: registry.routes.routes().len(),
        stations: registry.stations.len(),
        platforms: registry.platforms.len(),
        segments: registry.routes.segments().len(),
        junctions: registry.routes.junctions().len(),
        failed_routes: session_stats.failed_routes,
        failed_stops: session_stats.failed_stops,
        total_snap_failures: session_stats.total_snap_failures,
        total_route_gaps: session_stats.total_route_gaps,
        rail_capture_reuses,
        schedules: schedule_stats,
        regions: region_reports,
        feeds: feed_reports,
        stale_overrides,
    };

    let snapshot = TransitSnapshot::new(registry, schedules);
    Ok(MatchRunOutput { snapshot, report })
}
