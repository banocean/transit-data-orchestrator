use std::fmt::Write as _;

use clap::Subcommand;
use transit_matcher::config::Catalog;
use transit_matcher::error::{MatcherError, MatcherResult};

#[derive(Debug, Subcommand)]
pub enum ConfigAction {
    #[command(about = "List all countries, regions, feeds, priorities, and active hooks")]
    List,
    #[command(about = "Show the complete effective configuration, overrides, and hooks for a feed")]
    Show {
        #[arg(help = "Feed identifier (e.g. warsaw_wtp, helsinki_hsl)")]
        feed_id: String,
        #[arg(long, help = "Emit raw MatchConfig JSON instead of a human-readable summary")]
        json: bool,
    },
    #[command(about = "Show only configuration fields that differ from MatchConfig::default()")]
    Diff {
        #[arg(help = "Feed identifier (e.g. warsaw_wtp, helsinki_hsl)")]
        feed_id: String,
    },
    #[command(about = "Validate every country, region, and feed configuration in the catalog")]
    Validate,
}

pub fn run(catalog: &Catalog, action: ConfigAction) -> MatcherResult<()> {
    match action {
        ConfigAction::List => print_catalog_list(catalog),
        ConfigAction::Show { feed_id, json } => print_feed_config(catalog, &feed_id, json),
        ConfigAction::Diff { feed_id } => print_feed_diff(catalog, &feed_id),
        ConfigAction::Validate => {
            catalog.validate_all()?;
            let country_count = catalog.countries.len();
            let region_count = catalog.all_regions().count();
            let feed_count = catalog.all_feeds().count();
            println!(
                "OK: validated {country_count} countries, {region_count} regions, {feed_count} feeds"
            );
            Ok(())
        }
    }
}

fn print_catalog_list(catalog: &Catalog) -> MatcherResult<()> {
    let mut output = String::new();
    let country_count = catalog.countries.len();
    let region_count = catalog.all_regions().count();
    let feed_count = catalog.all_feeds().count();
    let _ = writeln!(
        output,
        "Catalog: {country_count} countries, {region_count} regions, {feed_count} feeds"
    );

    for country in &catalog.countries {
        let country_id = &country.id;
        let name_policy = &country.name_policy.name;
        let region_hooks = country.region_hooks.name();
        let cross_feed_count = country.cross_feed.describe_all().len();
        let _ = writeln!(
            output,
            "\n[country: {country_id}] names={name_policy} region_hooks={region_hooks} cross_feed_rules={cross_feed_count}"
        );

        for region in &country.regions {
            let region_id = &region.id;
            let osm_extracts = &region.osm_extracts;
            let needs_buses = region.needs_buses();
            let has_osm_overrides = !region.osm_overrides.is_empty();
            let _ = writeln!(
                output,
                "  region {region_id} (osm={osm_extracts:?}, needs_buses={needs_buses}, osm_overrides={has_osm_overrides})"
            );

            for feed in &region.feeds {
                let feed_id = &feed.id;
                let priority = feed.priority;
                let feed_names = &feed.names.name;
                let feed_hooks = feed.hooks.name();
                let override_count = feed.overrides.describe_all().len();
                let description = &feed.description;
                let _ = writeln!(
                    output,
                    "    - {feed_id:28} prio={priority:<3} names={feed_names:<12} hooks={feed_hooks:<20} overrides={override_count} | {description}"
                );
            }
        }
    }

    print!("{output}");
    Ok(())
}

fn print_feed_config(catalog: &Catalog, feed_id: &str, json: bool) -> MatcherResult<()> {
    let Some((region, feed)) = catalog.find_feed(feed_id) else {
        return Err(MatcherError::not_found("feed", feed_id));
    };
    let raw_json = serde_json::to_string_pretty(&feed.config).map_err(|error| {
        MatcherError::serialization("stdout", format!("JSON serialize failed: {error}"))
    })?;
    if json {
        println!("{raw_json}");
        return Ok(());
    }

    let mut output = String::new();
    let id = &feed.id;
    let priority = feed.priority;
    let description = &feed.description;
    let country = &region.country;
    let region_id = &region.id;
    let osm_extracts = &region.osm_extracts;
    let name_policy = &feed.names.name;
    let feed_hooks_name = feed.hooks.name();
    let region_hooks_name = region.region_hooks.name();
    let overrides = feed.overrides.describe_all();
    let override_count = overrides.len();

    let _ = writeln!(output, "Feed:        {id} (priority {priority})");
    let _ = writeln!(output, "Description: {description}");
    let _ = writeln!(output, "Country:     {country}");
    let _ = writeln!(output, "Region:      {region_id} (osm={osm_extracts:?})");
    let _ = writeln!(output, "NamePolicy:  {name_policy}");
    let _ = writeln!(output, "FeedHooks:   {feed_hooks_name}");
    for rule in feed.hooks.rules() {
        let _ = writeln!(output, "  * {rule}");
    }
    let _ = writeln!(output, "RegionHooks: {region_hooks_name}");
    for rule in region.region_hooks.rules() {
        let _ = writeln!(output, "  * {rule}");
    }
    let _ = writeln!(output, "Overrides:   {override_count} rule(s)");
    for entry in overrides {
        let _ = writeln!(output, "  * {entry}");
    }
    let _ = writeln!(output, "\nEffective MatchConfig:\n{raw_json}");

    print!("{output}");
    Ok(())
}

fn print_feed_diff(catalog: &Catalog, feed_id: &str) -> MatcherResult<()> {
    let Some((region, feed)) = catalog.find_feed(feed_id) else {
        return Err(MatcherError::not_found("feed", feed_id));
    };
    let diffs = feed.config.diff_from_default();
    let mut output = String::new();
    let id = &feed.id;
    let country = &region.country;
    let region_id = &region.id;
    let priority = feed.priority;
    let name_policy = &feed.names.name;

    let _ = writeln!(
        output,
        "Config diff for '{id}' (country={country}, region={region_id}, prio={priority}, names={name_policy}):"
    );
    if diffs.is_empty() {
        let _ = writeln!(output, "  MatchConfig: (identical to MatchConfig::default())");
    } else {
        for (path, default_value, current_value) in diffs {
            let _ = writeln!(output, "  {path}: {default_value} -> {current_value}");
        }
    }
    if !feed.hooks.rules().is_empty() {
        let hooks_name = feed.hooks.name();
        let _ = writeln!(output, "  FeedHooks ({hooks_name}):");
        for rule in feed.hooks.rules() {
            let _ = writeln!(output, "    * {rule}");
        }
    }
    if !region.region_hooks.rules().is_empty() {
        let hooks_name = region.region_hooks.name();
        let _ = writeln!(output, "  RegionHooks ({hooks_name}):");
        for rule in region.region_hooks.rules() {
            let _ = writeln!(output, "    * {rule}");
        }
    }
    let overrides = feed.overrides.describe_all();
    if !overrides.is_empty() {
        let override_count = overrides.len();
        let _ = writeln!(output, "  FeedOverrides ({override_count}):");
        for entry in overrides {
            let _ = writeln!(output, "    * {entry}");
        }
    }

    print!("{output}");
    Ok(())
}
