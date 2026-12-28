use clap::{Parser, Subcommand};
use transit_matcher::config::Catalog;
use transit_matcher::error::{MatcherError, MatcherResult};
use transit_matcher::profiles::default_catalog;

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
    /// Inspect, diff, and validate built-in country/region/feed profiles
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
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
        Command::Config { action } => run_config_command(&catalog, action),
    };
    if let Err(err) = result {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}
