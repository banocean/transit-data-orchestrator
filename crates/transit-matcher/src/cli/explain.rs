use std::path::PathBuf;

use clap::Args;
use transit_matcher::config::{Catalog, CrossFeedRules};
use transit_matcher::error::{MatcherError, MatcherResult};
use transit_matcher::report::explain::{print_explain_traces, run_explain};

#[derive(Debug, Args)]
pub struct ExplainArgs {
    #[arg(long, help = "Built-in feed ID (e.g. warsaw_wtp, helsinki_hsl)")]
    pub feed: String,
    #[arg(long, help = "GTFS stop_id, stop_code, or stop name substring to trace")]
    pub stop: String,
    #[arg(long, default_value = "data/gtfs", help = "Directory containing GTFS .zip files")]
    pub gtfs_dir: PathBuf,
    #[arg(long, default_value = "data/osm", help = "Directory containing OSM .osm.pbf files")]
    pub osm_dir: PathBuf,
    #[arg(long, help = "Optional explicit GTFS .zip path override")]
    pub gtfs: Option<PathBuf>,
    #[arg(long = "osm", help = "Optional explicit OSM .osm.pbf path override(s)")]
    pub osm: Vec<PathBuf>,
    #[arg(long, default_value_t = 10, help = "Maximum matching stops to explain")]
    pub limit: usize,
    #[arg(long, help = "Emit StopExplainTrace list as JSON")]
    pub json: bool,
}

pub fn run(catalog: &Catalog, args: ExplainArgs) -> MatcherResult<()> {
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
        let raw_json = serde_json::to_string_pretty(&traces)
            .map_err(|error| MatcherError::serialization("stdout", error.to_string()))?;
        println!("{raw_json}");
    } else {
        print_explain_traces(&traces);
    }
    Ok(())
}
