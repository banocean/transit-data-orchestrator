use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};
use transit_matcher::config::{Catalog, CrossFeedRules};
use transit_matcher::error::{MatcherError, MatcherResult};
use transit_matcher::profiles::default_catalog;
use transit_matcher::report::explain::{print_explain_traces, run_explain};
use transit_matcher::report::verify::{build_verification_summary, print_verification_report};
use transit_matcher::report::{MatchReport, diff_reports, print_report_diff};
use transit_matcher::{RunOptions, run_adhoc, run_execution_plan};
use transit_registry::snapshot::TransitSnapshot;

#[derive(Debug, Parser)]
#[command(
    name = "transit-matcher",
    about = "Offline GTFS-to-OSM map-matching engine producing TransitSnapshot (.rkyv) archives"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run GTFS-to-OSM map-matching and export a TransitSnapshot (.rkyv)
    Run(RunArgs),
    /// Inspect and verify an exported TransitSnapshot (.rkyv)
    Verify(VerifyArgs),
    /// Explain candidate matching & scoring for a stop in a feed
    Explain(ExplainArgs),
    /// Inspect, diff, and validate built-in country/region/feed profiles
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Compare two MatchReport JSON files and print regression deltas
    DiffReports(DiffReportsArgs),
}

#[derive(Debug, Args)]
struct RunArgs {
    /// Filter built-in catalog by country ID (repeatable, e.g. --country poland)
    #[arg(long = "country")]
    countries: Vec<String>,
    /// Filter built-in catalog by region ID (repeatable, e.g. --region mazowieckie)
    #[arg(long = "region")]
    regions: Vec<String>,
    /// Filter built-in catalog by feed ID (repeatable, e.g. --feed warsaw_wtp)
    #[arg(long = "feed")]
    feeds: Vec<String>,
    /// Run all countries/regions/feeds in the built-in catalog
    #[arg(long)]
    all: bool,
    /// Ad-hoc explicit OSM .osm.pbf path(s) (bypasses built-in region paths)
    #[arg(long = "osm")]
    osm_paths: Vec<PathBuf>,
    /// Ad-hoc explicit GTFS .zip path(s) (bypasses built-in feed paths)
    #[arg(long = "gtfs")]
    gtfs_paths: Vec<PathBuf>,
    /// Borrow MatchConfig/NamePolicy/FeedHooks from a built-in feed profile during an ad-hoc run
    #[arg(long)]
    profile: Option<String>,
    /// Directory containing GTFS .zip files
    #[arg(long, default_value = "data/gtfs")]
    gtfs_dir: PathBuf,
    /// Directory containing OSM .osm.pbf files
    #[arg(long, default_value = "data/osm")]
    osm_dir: PathBuf,
    /// Output TransitSnapshot (.rkyv) path
    #[arg(short = 'o', long = "out", default_value = "data/out/transit_snapshot.rkyv")]
    out_snapshot: PathBuf,
    /// Optional path to write structured MatchReport JSON
    #[arg(long)]
    report: Option<PathBuf>,
    /// Skip writing snapshot file (useful for dry-run / report-only runs)
    #[arg(long)]
    no_snapshot: bool,
    /// Skip loading schedules into ScheduleStore
    #[arg(long)]
    no_schedules: bool,
    /// Disable bus/trolleybus matching across all selected feeds
    #[arg(long)]
    no_buses: bool,
    /// Print verification report after matching completes
    #[arg(long)]
    verify: bool,
    /// Optional stop/route query for post-run verification inspector
    #[arg(long)]
    verify_query: Option<String>,
    /// Exit non-zero if any loaded override or cross-feed rule fired 0 times
    #[arg(long)]
    fail_on_stale_overrides: bool,
    /// Reduce stdout progress logging
    #[arg(long)]
    quiet: bool,
}

#[derive(Debug, Args)]
struct VerifyArgs {
    /// Path to a TransitSnapshot (.rkyv) file
    snapshot: PathBuf,
    /// Optional search query inspecting matching stops and routes
    #[arg(long)]
    query: Option<String>,
    /// Emit VerificationSummary as JSON
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct ExplainArgs {
    /// Built-in feed ID (e.g. warsaw_wtp, helsinki_hsl)
    #[arg(long)]
    feed: String,
    /// GTFS stop_id, stop_code, or stop name substring to trace
    #[arg(long)]
    stop: String,
    /// Directory containing GTFS .zip files
    #[arg(long, default_value = "data/gtfs")]
    gtfs_dir: PathBuf,
    /// Directory containing OSM .osm.pbf files
    #[arg(long, default_value = "data/osm")]
    osm_dir: PathBuf,
    /// Optional explicit GTFS .zip path override
    #[arg(long)]
    gtfs: Option<PathBuf>,
    /// Optional explicit OSM .osm.pbf path override(s)
    #[arg(long = "osm")]
    osm: Vec<PathBuf>,
    /// Maximum matching stops to explain
    #[arg(long, default_value_t = 10)]
    limit: usize,
    /// Emit StopExplainTrace list as JSON
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Subcommand)]
enum ConfigAction {
    /// List all countries, regions, feeds, priorities, and active hooks
    List,
    /// Show the complete effective configuration, overrides, and hooks for a feed
    Show {
        /// Feed identifier (e.g. warsaw_wtp, helsinki_hsl)
        feed_id: String,
        /// Emit raw MatchConfig JSON instead of human-readable summary
        #[arg(long)]
        json: bool,
    },
    /// Show only configuration fields that differ from MatchConfig::default()
    Diff {
        /// Feed identifier (e.g. warsaw_wtp, helsinki_hsl)
        feed_id: String,
    },
    /// Validate every country, region, and feed configuration in the catalog
    Validate,
}

#[derive(Debug, Args)]
struct DiffReportsArgs {
    /// Baseline MatchReport JSON path
    old_report: PathBuf,
    /// Candidate MatchReport JSON path
    new_report: PathBuf,
    /// Emit ReportDiff as JSON
    #[arg(long)]
    json: bool,
}

fn run_match_command(catalog: &Catalog, args: RunArgs) -> MatcherResult<()> {
    let options = RunOptions {
        gtfs_dir: args.gtfs_dir,
        osm_dir: args.osm_dir,
        include_schedules: !args.no_schedules,
        no_buses_override: args.no_buses,
        verbose: !args.quiet,
    };

    let output = if !args.osm_paths.is_empty() || !args.gtfs_paths.is_empty() {
        let (tpl_profile, station_names, region_hooks) = match args.profile.as_deref() {
            Some(fid) => {
                let (reg, feed) = catalog
                    .find_feed(fid)
                    .ok_or_else(|| MatcherError::not_found("feed", fid))?;
                (
                    Some(feed.clone()),
                    Some(reg.station_names.clone()),
                    Some(reg.region_hooks),
                )
            }
            None => (None, None, None),
        };
        run_adhoc(
            args.osm_paths,
            args.gtfs_paths,
            tpl_profile,
            station_names,
            region_hooks,
            &options,
        )?
    } else {
        if !args.all && args.countries.is_empty() && args.regions.is_empty() && args.feeds.is_empty()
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
            .map_err(|err| MatcherError::snapshot(&args.out_snapshot, err.to_string()))?;
        if !args.quiet {
            println!(
                "\nSaved TransitSnapshot -> {} ({:.2} MB)",
                args.out_snapshot.display(),
                bytes as f64 / (1024.0 * 1024.0)
            );
        }
    }

    if let Some(ref report_path) = args.report {
        output.report.save_json(report_path)?;
        if !args.quiet {
            println!("Saved MatchReport -> {}", report_path.display());
        }
    }

    if !args.quiet {
        println!(
            "Summary: elapsed={}ms | routes={} (failed={}) | stops={} (failed={}) | stations={} | platforms={} | segments={} | junctions={} | gaps={} | stale_overrides={}",
            output.report.total_elapsed_ms,
            output.report.canonical_routes,
            output.report.failed_routes,
            output.report.canonical_stops,
            output.report.failed_stops,
            output.report.stations,
            output.report.platforms,
            output.report.segments,
            output.report.junctions,
            output.report.total_route_gaps,
            output.report.stale_overrides.len(),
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

fn run_verify_command(args: VerifyArgs) -> MatcherResult<()> {
    let snapshot = TransitSnapshot::load(&args.snapshot)
        .map_err(|err| MatcherError::snapshot(&args.snapshot, err.to_string()))?;
    if args.json {
        let summary = build_verification_summary(&snapshot.registry, Some(&snapshot.schedules));
        let raw = serde_json::to_string_pretty(&summary)
            .map_err(|err| MatcherError::serialization("stdout", err.to_string()))?;
        println!("{raw}");
    } else {
        println!(
            "Loaded TransitSnapshot v{} (exported {}) from {}",
            snapshot.schema_version,
            snapshot.exported_at_utc,
            args.snapshot.display()
        );
        print_verification_report(
            &snapshot.registry,
            Some(&snapshot.schedules),
            args.query.as_deref(),
        );
    }
    Ok(())
}

fn run_explain_command(catalog: &Catalog, args: ExplainArgs) -> MatcherResult<()> {
    let (region, feed) = catalog
        .find_feed(&args.feed)
        .ok_or_else(|| MatcherError::not_found("feed", &args.feed))?;
    let gtfs_path = args.gtfs.unwrap_or_else(|| feed.gtfs_path(&args.gtfs_dir));
    let osm_paths = if !args.osm.is_empty() {
        args.osm
    } else {
        region.osm_paths(&args.osm_dir)
    };
    let traces = run_explain(
        feed,
        &gtfs_path,
        &osm_paths,
        &region.osm_overrides,
        &region.station_names,
        region.region_hooks,
        &CrossFeedRules::new(),
        &args.stop,
        args.limit,
    )?;
    if args.json {
        let raw = serde_json::to_string_pretty(&traces)
            .map_err(|err| MatcherError::serialization("stdout", err.to_string()))?;
        println!("{raw}");
    } else {
        print_explain_traces(&traces);
    }
    Ok(())
}

fn run_diff_reports_command(args: DiffReportsArgs) -> MatcherResult<()> {
    let old = MatchReport::load_json(&args.old_report)?;
    let new = MatchReport::load_json(&args.new_report)?;
    let diff = diff_reports(&old, &new);
    if args.json {
        let raw = serde_json::to_string_pretty(&diff)
            .map_err(|err| MatcherError::serialization("stdout", err.to_string()))?;
        println!("{raw}");
    } else {
        print_report_diff(&diff);
    }
    Ok(())
}

fn run_config_command(catalog: &Catalog, action: ConfigAction) -> MatcherResult<()> {
    match action {
        ConfigAction::List => {
            println!(
                "Catalog: {} countries, {} regions, {} feeds",
                catalog.countries.len(),
                catalog.all_regions().count(),
                catalog.all_feeds().count()
            );
            for country in &catalog.countries {
                println!(
                    "\n[country: {}] names={} region_hooks={} cross_feed_rules={}",
                    country.id,
                    country.name_policy.name,
                    country.region_hooks.name(),
                    country.cross_feed.describe_all().len()
                );
                for region in &country.regions {
                    println!(
                        "  region {} (osm={:?}, needs_buses={}, osm_overrides={})",
                        region.id,
                        region.osm_extracts,
                        region.needs_buses(),
                        !region.osm_overrides.is_empty()
                    );
                    for feed in &region.feeds {
                        println!(
                            "    - {:28} prio={:<3} names={:<12} hooks={:<20} overrides={} | {}",
                            feed.id,
                            feed.priority,
                            feed.names.name,
                            feed.hooks.name(),
                            feed.overrides.describe_all().len(),
                            feed.description
                        );
                    }
                }
            }
            Ok(())
        }
        ConfigAction::Show { feed_id, json } => {
            let Some((region, feed)) = catalog.find_feed(&feed_id) else {
                return Err(MatcherError::not_found("feed", feed_id));
            };
            if json {
                let raw = serde_json::to_string_pretty(&feed.config).map_err(|err| {
                    MatcherError::serialization("stdout", format!("JSON serialize failed: {err}"))
                })?;
                println!("{raw}");
                return Ok(());
            }
            println!("Feed:        {} (priority {})", feed.id, feed.priority);
            println!("Description: {}", feed.description);
            println!("Country:     {}", region.country);
            println!("Region:      {} (osm={:?})", region.id, region.osm_extracts);
            println!("NamePolicy:  {}", feed.names.name);
            println!("FeedHooks:   {}", feed.hooks.name());
            for rule in feed.hooks.rules() {
                println!("  * {rule}");
            }
            println!("RegionHooks: {}", region.region_hooks.name());
            for rule in region.region_hooks.rules() {
                println!("  * {rule}");
            }
            let overrides = feed.overrides.describe_all();
            println!("Overrides:   {} rule(s)", overrides.len());
            for entry in overrides {
                println!("  * {entry}");
            }
            println!("\nEffective MatchConfig:");
            let raw = serde_json::to_string_pretty(&feed.config).map_err(|err| {
                MatcherError::serialization("stdout", format!("JSON serialize failed: {err}"))
            })?;
            println!("{raw}");
            Ok(())
        }
        ConfigAction::Diff { feed_id } => {
            let Some((region, feed)) = catalog.find_feed(&feed_id) else {
                return Err(MatcherError::not_found("feed", feed_id));
            };
            let diffs = feed.config.diff_from_default();
            println!(
                "Config diff for '{}' (country={}, region={}, prio={}, names={}):",
                feed.id, region.country, region.id, feed.priority, feed.names.name
            );
            if diffs.is_empty() {
                println!("  MatchConfig: (identical to MatchConfig::default())");
            } else {
                for (path, default_val, current_val) in diffs {
                    println!("  {path}: {default_val} -> {current_val}");
                }
            }
            if !feed.hooks.rules().is_empty() {
                println!("  FeedHooks ({}):", feed.hooks.name());
                for rule in feed.hooks.rules() {
                    println!("    * {rule}");
                }
            }
            if !region.region_hooks.rules().is_empty() {
                println!("  RegionHooks ({}):", region.region_hooks.name());
                for rule in region.region_hooks.rules() {
                    println!("    * {rule}");
                }
            }
            let overrides = feed.overrides.describe_all();
            if !overrides.is_empty() {
                println!("  FeedOverrides ({}):", overrides.len());
                for entry in overrides {
                    println!("    * {entry}");
                }
            }
            Ok(())
        }
        ConfigAction::Validate => {
            catalog.validate_all()?;
            println!(
                "OK: validated {} countries, {} regions, {} feeds",
                catalog.countries.len(),
                catalog.all_regions().count(),
                catalog.all_feeds().count()
            );
            Ok(())
        }
    }
}

fn main() {
    let cli = Cli::parse();
    let catalog = default_catalog();
    let result = match cli.command {
        Command::Run(args) => run_match_command(&catalog, args),
        Command::Verify(args) => run_verify_command(args),
        Command::Explain(args) => run_explain_command(&catalog, args),
        Command::Config { action } => run_config_command(&catalog, action),
        Command::DiffReports(args) => run_diff_reports_command(args),
    };
    if let Err(err) = result {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}
