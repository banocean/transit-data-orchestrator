pub mod explain;
pub mod verify;

use std::collections::{BTreeMap, HashSet};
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
            fs::create_dir_all(parent).map_err(|err| MatcherError::io(parent, err))?;
        }
        let file = File::create(path).map_err(|err| MatcherError::io(path, err))?;
        serde_json::to_writer_pretty(BufWriter::new(file), self)
            .map_err(|err| MatcherError::serialization(path, err.to_string()))
    }

    pub fn load_json(path: &Path) -> MatcherResult<Self> {
        let file = File::open(path).map_err(|err| MatcherError::io(path, err))?;
        serde_json::from_reader(BufReader::new(file))
            .map_err(|err| MatcherError::serialization(path, err.to_string()))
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
        .map(|f| (f.feed_id.as_str(), f))
        .collect();
    let new_feeds: BTreeMap<&str, &FeedReport> = new
        .feeds
        .iter()
        .map(|f| (f.feed_id.as_str(), f))
        .collect();

    let mut added_feeds = Vec::new();
    let mut removed_feeds = Vec::new();
    let mut feed_deltas = Vec::new();

    for (&fid, &nf) in &new_feeds {
        if let Some(&of) = old_feeds.get(fid) {
            feed_deltas.push(FeedReportDelta {
                feed_id: fid.to_string(),
                routes_matched_delta: nf.match_metrics.routes_matched as i64
                    - of.match_metrics.routes_matched as i64,
                routes_failed_delta: nf.match_metrics.routes_failed as i64
                    - of.match_metrics.routes_failed as i64,
                stops_resolved_delta: nf.match_metrics.stops_resolved as i64
                    - of.match_metrics.stops_resolved as i64,
                stops_failed_delta: nf.match_metrics.stops_failed as i64
                    - of.match_metrics.stops_failed as i64,
                snap_p50_delta_m: nf.match_metrics.snap_distance_p50_m
                    - of.match_metrics.snap_distance_p50_m,
                snap_p95_delta_m: nf.match_metrics.snap_distance_p95_m
                    - of.match_metrics.snap_distance_p95_m,
            });
        } else {
            added_feeds.push(fid.to_string());
        }
    }
    for &fid in old_feeds.keys() {
        if !new_feeds.contains_key(fid) {
            removed_feeds.push(fid.to_string());
        }
    }

    let old_stale: HashSet<&str> = old.stale_overrides.iter().map(String::as_str).collect();
    let new_stale: HashSet<&str> = new.stale_overrides.iter().map(String::as_str).collect();

    let mut newly_stale_overrides: Vec<String> = new_stale
        .difference(&old_stale)
        .map(|s| (*s).to_string())
        .collect();
    newly_stale_overrides.sort();

    let mut resolved_stale_overrides: Vec<String> = old_stale
        .difference(&new_stale)
        .map(|s| (*s).to_string())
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
    println!("=== MatchReport Diff ===");
    println!(
        "Global deltas: elapsed={:+}ms | routes={:+} (failed {:+}) | stops={:+} (failed {:+}) | stations={:+} | platforms={:+} | gaps={:+}",
        diff.elapsed_ms_delta,
        diff.canonical_routes_delta,
        diff.failed_routes_delta,
        diff.canonical_stops_delta,
        diff.failed_stops_delta,
        diff.stations_delta,
        diff.platforms_delta,
        diff.route_gaps_delta,
    );
    if !diff.added_feeds.is_empty() {
        println!("Added feeds:   {:?}", diff.added_feeds);
    }
    if !diff.removed_feeds.is_empty() {
        println!("Removed feeds: {:?}", diff.removed_feeds);
    }
    if !diff.feed_deltas.is_empty() {
        println!("\nPer-feed deltas:");
        for fd in &diff.feed_deltas {
            println!(
                "  {:28} routes={:+} (fail {:+}) | stops={:+} (fail {:+}) | snap p50={:+.1}m p95={:+.1}m",
                fd.feed_id,
                fd.routes_matched_delta,
                fd.routes_failed_delta,
                fd.stops_resolved_delta,
                fd.stops_failed_delta,
                fd.snap_p50_delta_m,
                fd.snap_p95_delta_m,
            );
        }
    }
    if !diff.newly_stale_overrides.is_empty() {
        println!("\nNewly stale overrides:");
        for s in &diff.newly_stale_overrides {
            println!("  + {s}");
        }
    }
    if !diff.resolved_stale_overrides.is_empty() {
        println!("\nResolved stale overrides:");
        for s in &diff.resolved_stale_overrides {
            println!("  - {s}");
        }
    }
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
