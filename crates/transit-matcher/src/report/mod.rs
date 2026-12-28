pub mod explain;
pub mod verify;

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{MatcherError, MatcherResult};
use crate::gtfs::GtfsLoadStats;
use crate::gtfs::schedules::ScheduleLoadStats;
use crate::matcher::FeedIngestMetrics;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegionReport {
    pub region_id: String,
    pub country: String,
    pub reused_rail_capture: bool,
    pub osm_load_ms: u64,
    pub match_ms: u64,
    pub matched_patterns: usize,
    pub failed_patterns: usize,
    pub unique_shapes_matched: usize,
    pub resolved_stops: usize,
    pub failed_stops: usize,
    pub total_snap_failures: usize,
    pub total_route_gaps: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedReport {
    pub feed_id: String,
    pub region_id: String,
    pub priority: u8,
    pub gtfs_stats: GtfsLoadStats,
    pub match_metrics: FeedIngestMetrics,
}

/// Complete machine-readable report emitted by `transit-matcher run --report <path.json>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchReport {
    pub total_elapsed_ms: u64,
    pub canonical_stops: usize,
    pub canonical_routes: usize,
    pub stations: usize,
    pub platforms: usize,
    pub segments: usize,
    pub junctions: usize,
    pub failed_routes: usize,
    pub failed_stops: usize,
    pub total_snap_failures: usize,
    pub total_route_gaps: usize,
    pub rail_capture_reuses: usize,
    pub schedules: Option<ScheduleLoadStats>,
    pub regions: Vec<RegionReport>,
    pub feeds: Vec<FeedReport>,
    pub stale_overrides: Vec<String>,
}

impl MatchReport {
    pub fn save_json(&self, path: &Path) -> MatcherResult<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|error| MatcherError::io(parent, error))?;
        }
        let file = File::create(path).map_err(|error| MatcherError::io(path, error))?;
        serde_json::to_writer_pretty(BufWriter::new(file), self)
            .map_err(|error| MatcherError::serialization(path, error.to_string()))
    }

    pub fn load_json(path: &Path) -> MatcherResult<Self> {
        let file = File::open(path).map_err(|error| MatcherError::io(path, error))?;
        serde_json::from_reader(BufReader::new(file))
            .map_err(|error| MatcherError::serialization(path, error.to_string()))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedReportDelta {
    pub feed_id: String,
    pub routes_matched_delta: i64,
    pub routes_failed_delta: i64,
    pub stops_resolved_delta: i64,
    pub stops_failed_delta: i64,
    pub snap_p50_delta_m: f64,
    pub snap_p95_delta_m: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReportDiff {
    pub elapsed_ms_delta: i64,
    pub canonical_stops_delta: i64,
    pub canonical_routes_delta: i64,
    pub stations_delta: i64,
    pub platforms_delta: i64,
    pub failed_routes_delta: i64,
    pub failed_stops_delta: i64,
    pub route_gaps_delta: i64,
    pub added_feeds: Vec<String>,
    pub removed_feeds: Vec<String>,
    pub feed_deltas: Vec<FeedReportDelta>,
    pub newly_stale_overrides: Vec<String>,
    pub resolved_stale_overrides: Vec<String>,
}

pub fn diff_reports(old: &MatchReport, new: &MatchReport) -> ReportDiff {
    let old_feeds: BTreeMap<&str, &FeedReport> = old
        .feeds
        .iter()
        .map(|feed| (feed.feed_id.as_str(), feed))
        .collect();
    let new_feeds: BTreeMap<&str, &FeedReport> = new
        .feeds
        .iter()
        .map(|feed| (feed.feed_id.as_str(), feed))
        .collect();

    let mut added_feeds = Vec::new();
    let mut removed_feeds = Vec::new();
    let mut feed_deltas = Vec::new();

    for (&feed_id, &new_feed) in &new_feeds {
        if let Some(&old_feed) = old_feeds.get(feed_id) {
            feed_deltas.push(FeedReportDelta {
                feed_id: feed_id.to_string(),
                routes_matched_delta: new_feed.match_metrics.routes_matched as i64
                    - old_feed.match_metrics.routes_matched as i64,
                routes_failed_delta: new_feed.match_metrics.routes_failed as i64
                    - old_feed.match_metrics.routes_failed as i64,
                stops_resolved_delta: new_feed.match_metrics.stops_resolved as i64
                    - old_feed.match_metrics.stops_resolved as i64,
                stops_failed_delta: new_feed.match_metrics.stops_failed as i64
                    - old_feed.match_metrics.stops_failed as i64,
                snap_p50_delta_m: new_feed.match_metrics.snap_distance_p50_m
                    - old_feed.match_metrics.snap_distance_p50_m,
                snap_p95_delta_m: new_feed.match_metrics.snap_distance_p95_m
                    - old_feed.match_metrics.snap_distance_p95_m,
            });
        } else {
            added_feeds.push(feed_id.to_string());
        }
    }
    for &feed_id in old_feeds.keys() {
        if !new_feeds.contains_key(feed_id) {
            removed_feeds.push(feed_id.to_string());
        }
    }

    let old_stale: HashSet<&str> = old.stale_overrides.iter().map(String::as_str).collect();
    let new_stale: HashSet<&str> = new.stale_overrides.iter().map(String::as_str).collect();

    let mut newly_stale_overrides: Vec<String> = new_stale
        .difference(&old_stale)
        .map(|entry| (*entry).to_string())
        .collect();
    newly_stale_overrides.sort();

    let mut resolved_stale_overrides: Vec<String> = old_stale
        .difference(&new_stale)
        .map(|entry| (*entry).to_string())
        .collect();
    resolved_stale_overrides.sort();

    ReportDiff {
        elapsed_ms_delta: new.total_elapsed_ms as i64 - old.total_elapsed_ms as i64,
        canonical_stops_delta: new.canonical_stops as i64 - old.canonical_stops as i64,
        canonical_routes_delta: new.canonical_routes as i64 - old.canonical_routes as i64,
        stations_delta: new.stations as i64 - old.stations as i64,
        platforms_delta: new.platforms as i64 - old.platforms as i64,
        failed_routes_delta: new.failed_routes as i64 - old.failed_routes as i64,
        failed_stops_delta: new.failed_stops as i64 - old.failed_stops as i64,
        route_gaps_delta: new.total_route_gaps as i64 - old.total_route_gaps as i64,
        added_feeds,
        removed_feeds,
        feed_deltas,
        newly_stale_overrides,
        resolved_stale_overrides,
    }
}

pub fn print_report_diff(diff: &ReportDiff) {
    let mut output = String::new();
    let elapsed_ms_delta = diff.elapsed_ms_delta;
    let canonical_routes_delta = diff.canonical_routes_delta;
    let failed_routes_delta = diff.failed_routes_delta;
    let canonical_stops_delta = diff.canonical_stops_delta;
    let failed_stops_delta = diff.failed_stops_delta;
    let stations_delta = diff.stations_delta;
    let platforms_delta = diff.platforms_delta;
    let route_gaps_delta = diff.route_gaps_delta;

    let _ = writeln!(
        output,
        "=== MatchReport Diff ===\n\
         Global deltas: elapsed={elapsed_ms_delta:+}ms | routes={canonical_routes_delta:+} (failed {failed_routes_delta:+}) | stops={canonical_stops_delta:+} (failed {failed_stops_delta:+}) | stations={stations_delta:+} | platforms={platforms_delta:+} | gaps={route_gaps_delta:+}"
    );
    if !diff.added_feeds.is_empty() {
        let added = &diff.added_feeds;
        let _ = writeln!(output, "Added feeds:   {added:?}");
    }
    if !diff.removed_feeds.is_empty() {
        let removed = &diff.removed_feeds;
        let _ = writeln!(output, "Removed feeds: {removed:?}");
    }
    if !diff.feed_deltas.is_empty() {
        let _ = writeln!(output, "\nPer-feed deltas:");
        for feed_delta in &diff.feed_deltas {
            let feed_id = &feed_delta.feed_id;
            let routes_matched = feed_delta.routes_matched_delta;
            let routes_failed = feed_delta.routes_failed_delta;
            let stops_resolved = feed_delta.stops_resolved_delta;
            let stops_failed = feed_delta.stops_failed_delta;
            let snap_p50 = feed_delta.snap_p50_delta_m;
            let snap_p95 = feed_delta.snap_p95_delta_m;
            let _ = writeln!(
                output,
                "  {feed_id:28} routes={routes_matched:+} (fail {routes_failed:+}) | stops={stops_resolved:+} (fail {stops_failed:+}) | snap p50={snap_p50:+.1}m p95={snap_p95:+.1}m"
            );
        }
    }
    if !diff.newly_stale_overrides.is_empty() {
        let _ = writeln!(output, "\nNewly stale overrides:");
        for entry in &diff.newly_stale_overrides {
            let _ = writeln!(output, "  + {entry}");
        }
    }
    if !diff.resolved_stale_overrides.is_empty() {
        let _ = writeln!(output, "\nResolved stale overrides:");
        for entry in &diff.resolved_stale_overrides {
            let _ = writeln!(output, "  - {entry}");
        }
    }
    print!("{output}");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_report(routes: usize, failed: usize, stale: Vec<String>) -> MatchReport {
        MatchReport {
            total_elapsed_ms: 1000,
            canonical_stops: 100,
            canonical_routes: routes,
            stations: 10,
            platforms: 20,
            segments: 50,
            junctions: 30,
            failed_routes: failed,
            failed_stops: 2,
            total_snap_failures: 0,
            total_route_gaps: 1,
            rail_capture_reuses: 0,
            schedules: None,
            regions: vec![],
            feeds: vec![FeedReport {
                feed_id: "demo".into(),
                region_id: "demo_reg".into(),
                priority: 10,
                gtfs_stats: GtfsLoadStats::default(),
                match_metrics: FeedIngestMetrics {
                    feed_id: "demo".into(),
                    routes_matched: routes,
                    routes_failed: failed,
                    stops_resolved: 100,
                    stops_failed: 2,
                    placement_counts: BTreeMap::new(),
                    snap_distance_p50_m: 5.0,
                    snap_distance_p95_m: 18.0,
                },
            }],
            stale_overrides: stale,
        }
    }

    #[test]
    fn diff_reports_computes_exact_deltas_and_stale_changes() {
        let old = dummy_report(50, 5, vec!["old_stale".into()]);
        let new = dummy_report(54, 1, vec!["new_stale".into()]);
        let diff = diff_reports(&old, &new);
        assert_eq!(diff.canonical_routes_delta, 4);
        assert_eq!(diff.failed_routes_delta, -4);
        assert_eq!(diff.feed_deltas[0].routes_matched_delta, 4);
        assert_eq!(diff.newly_stale_overrides, vec!["new_stale".to_string()]);
        assert_eq!(diff.resolved_stale_overrides, vec!["old_stale".to_string()]);
    }
}
