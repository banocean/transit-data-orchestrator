use std::path::PathBuf;

use clap::Args;
use transit_matcher::config::Catalog;
use transit_matcher::error::{MatcherError, MatcherResult};
use transit_matcher::report::verify::print_verification_report;
use transit_matcher::{RunOptions, run_adhoc, run_execution_plan};

#[derive(Debug, Args)]
pub struct RunArgs {
    #[arg(
        long = "country",
        help = "Filter built-in catalog by country ID (repeatable, e.g. --country poland)"
    )]
    pub countries: Vec<String>,
    #[arg(
        long = "region",
        help = "Filter built-in catalog by region ID (repeatable, e.g. --region mazowieckie)"
    )]
    pub regions: Vec<String>,
    #[arg(
        long = "feed",
        help = "Filter built-in catalog by feed ID (repeatable, e.g. --feed warsaw_wtp)"
    )]
    pub feeds: Vec<String>,
    #[arg(long, help = "Run all countries, regions, and feeds in the built-in catalog")]
    pub all: bool,
    #[arg(
        long = "osm",
        help = "Ad-hoc explicit OSM .osm.pbf path(s) (bypasses built-in region paths)"
    )]
    pub osm_paths: Vec<PathBuf>,
    #[arg(
        long = "gtfs",
        help = "Ad-hoc explicit GTFS .zip path(s) (bypasses built-in feed paths)"
    )]
    pub gtfs_paths: Vec<PathBuf>,
    #[arg(
        long,
        help = "Borrow MatchConfig, NamePolicy, and FeedHooks from a built-in feed profile during an ad-hoc run"
    )]
    pub profile: Option<String>,
    #[arg(long, default_value = "data/gtfs", help = "Directory containing GTFS .zip files")]
    pub gtfs_dir: PathBuf,
    #[arg(long, default_value = "data/osm", help = "Directory containing OSM .osm.pbf files")]
    pub osm_dir: PathBuf,
    #[arg(
        short = 'o',
        long = "out",
        default_value = "data/out/transit_snapshot.rkyv",
        help = "Output TransitSnapshot (.rkyv) path"
    )]
    pub out_snapshot: PathBuf,
    #[arg(long, help = "Optional path to write structured MatchReport JSON")]
    pub report: Option<PathBuf>,
    #[arg(long, help = "Skip writing snapshot file (useful for dry-run / report-only runs)")]
    pub no_snapshot: bool,
    #[arg(long, help = "Skip loading schedules into ScheduleStore")]
    pub no_schedules: bool,
    #[arg(long, help = "Disable bus/trolleybus matching across all selected feeds")]
    pub no_buses: bool,
    #[arg(long, help = "Print verification report after matching completes")]
    pub verify: bool,
    #[arg(long, help = "Optional stop/route query for post-run verification inspector")]
    pub verify_query: Option<String>,
    #[arg(
        long,
        help = "Exit non-zero if any loaded override or cross-feed rule fired 0 times"
    )]
    pub fail_on_stale_overrides: bool,
    #[arg(long, help = "Reduce stdout progress logging")]
    pub quiet: bool,
}

pub fn run(catalog: &Catalog, args: RunArgs) -> MatcherResult<()> {
    let options = RunOptions {
        gtfs_dir: args.gtfs_dir,
        osm_dir: args.osm_dir,
        include_schedules: !args.no_schedules,
        no_buses_override: args.no_buses,
        verbose: !args.quiet,
    };

    let output = if !args.osm_paths.is_empty() || !args.gtfs_paths.is_empty() {
        let (template_profile, station_names, region_hooks) = match args.profile.as_deref() {
            Some(feed_id) => {
                let (region, feed) = catalog
                    .find_feed(feed_id)
                    .ok_or_else(|| MatcherError::not_found("feed", feed_id))?;
                (
                    Some(feed.clone()),
                    Some(region.station_names.clone()),
                    Some(region.region_hooks),
                )
            }
            None => (None, None, None),
        };
        run_adhoc(
            args.osm_paths,
            args.gtfs_paths,
            template_profile,
            station_names,
            region_hooks,
            &options,
        )?
    } else {
        if !args.all
            && args.countries.is_empty()
            && args.regions.is_empty()
            && args.feeds.is_empty()
        {
            return Err(MatcherError::config(
                "run",
                "specify at least one selector (--country, --region, --feed, --all) or ad-hoc --osm/--gtfs paths",
            ));
        }
        let countries = (!args.countries.is_empty()).then_some(args.countries.as_slice());
        let regions = (!args.regions.is_empty()).then_some(args.regions.as_slice());
        let feeds = (!args.feeds.is_empty()).then_some(args.feeds.as_slice());
        let plan = catalog.build_execution_plan(countries, regions, feeds)?;
        if plan.is_empty() {
            return Err(MatcherError::config(
                "run",
                "selection matched 0 regions/feeds",
            ));
        }
        let cross_feed = catalog.merged_cross_feed_rules(&plan);
        run_execution_plan(plan, cross_feed, &options)?
    };

    if !args.no_snapshot {
        let bytes = output
            .snapshot
            .save(&args.out_snapshot)
            .map_err(|error| MatcherError::snapshot(&args.out_snapshot, error.to_string()))?;
        if !args.quiet {
            let snapshot_path = args.out_snapshot.display();
            let size_mb = bytes as f64 / (1024.0 * 1024.0);
            println!("\nSaved TransitSnapshot -> {snapshot_path} ({size_mb:.2} MB)");
        }
    }

    if let Some(ref report_path) = args.report {
        output.report.save_json(report_path)?;
        if !args.quiet {
            let display_path = report_path.display();
            println!("Saved MatchReport -> {display_path}");
        }
    }

    if !args.quiet {
        let report = &output.report;
        let elapsed_ms = report.total_elapsed_ms;
        let routes = report.canonical_routes;
        let failed_routes = report.failed_routes;
        let stops = report.canonical_stops;
        let failed_stops = report.failed_stops;
        let stations = report.stations;
        let platforms = report.platforms;
        let segments = report.segments;
        let junctions = report.junctions;
        let gaps = report.total_route_gaps;
        let stale = report.stale_overrides.len();
        println!(
            "Summary: elapsed={elapsed_ms}ms | routes={routes} (failed={failed_routes}) | stops={stops} (failed={failed_stops}) | stations={stations} | platforms={platforms} | segments={segments} | junctions={junctions} | gaps={gaps} | stale_overrides={stale}"
        );
    }

    if args.verify || args.verify_query.is_some() {
        print_verification_report(
            &output.snapshot.registry,
            Some(&output.snapshot.schedules),
            args.verify_query.as_deref(),
        );
    }

    if args.fail_on_stale_overrides && !output.report.stale_overrides.is_empty() {
        return Err(MatcherError::config(
            "stale_overrides",
            format!(
                "{} stale override(s) detected: {}",
                output.report.stale_overrides.len(),
                output.report.stale_overrides.join("; ")
            ),
        ));
    }

    Ok(())
}
