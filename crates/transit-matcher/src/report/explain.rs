use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::config::{CrossFeedRules, FeedProfile, NamePolicy, OsmOverrides, RegionHooks};
use crate::error::{MatcherError, MatcherResult};
use crate::gtfs::load_gtfs;
use crate::matcher::routes::build_mode_graphs;
use crate::matcher::stops_resolve::{StopExplainTrace, explain_single_stop};
use crate::osm::{OsmLoadContext, load_osm_data_with_rail_capture};

/// Runs single-feed matching diagnostics for every GTFS stop matching `stop_query`
/// (exact `stop_id`, exact `clean_code`, or case-insensitive substring of name).
#[allow(clippy::too_many_arguments)]
pub fn run_explain(
    profile: &FeedProfile,
    gtfs_path: &Path,
    osm_paths: &[PathBuf],
    osm_overrides: &OsmOverrides,
    station_names: &NamePolicy,
    region_hooks: &dyn RegionHooks,
    cross_feed: &CrossFeedRules,
    stop_query: &str,
    limit: usize,
) -> MatcherResult<Vec<StopExplainTrace>> {
    let active_feeds: HashSet<String> = [profile.id.clone()].into_iter().collect();
    let gtfs = load_gtfs(gtfs_path, profile, cross_feed, &active_feeds)?;
    let q_lower = stop_query.trim().to_lowercase();

    let matching_stops: Vec<_> = gtfs
        .stops
        .iter()
        .filter(|s| {
            s.stop_id == stop_query
                || s.clean_code
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case(stop_query))
                || s.raw_name.to_lowercase().contains(&q_lower)
                || s.clean_name.to_lowercase().contains(&q_lower)
        })
        .take(limit)
        .collect();

    if matching_stops.is_empty() {
        return Err(MatcherError::not_found(
            "stop",
            format!("{stop_query} in feed {}", profile.id),
        ));
    }

    // Tighten BBox tightly around matched stops so `explain` loads OSM super quickly!
    let mut focus_bbox = crate::geo::BBox::empty();
    for s in &matching_stops {
        focus_bbox.include(s.point);
    }
    focus_bbox = focus_bbox.expand(profile.config.bbox_margin_deg.max(0.015));

    let osm_ctx = OsmLoadContext {
        bbox: focus_bbox,
        config: &profile.config,
        osm_overrides,
        station_names,
        region_hooks,
    };
    let osm = load_osm_data_with_rail_capture(osm_paths, &osm_ctx, None, None)?;
    let graphs = build_mode_graphs(&osm, &profile.config);

    let traces = matching_stops
        .into_iter()
        .map(|s| explain_single_stop(profile, s, &osm, &graphs))
        .collect();
    Ok(traces)
}

pub fn print_explain_traces(traces: &[StopExplainTrace]) {
    for trace in traces {
        println!(
            "\n=== Explain Stop: feed={} stop_id='{}' mode={} ===",
            trace.feed_id,
            trace.gtfs_stop_id,
            trace.mode.as_str()
        );
        println!(
            "  GTFS: raw={:?} clean={:?} code={:?} group_key={:?} point=[{:.6}, {:.6}]",
            trace.raw_name,
            trace.clean_name,
            trace.clean_code,
            trace.group_key,
            trace.gtfs_point[0],
            trace.gtfs_point[1],
        );
        println!(
            "  Chosen: placement={:?} reason='{}' osm_id={:?} platform={:?} station={:?} snap_dist={:?}",
            trace.chosen_placement,
            trace.chosen_reason,
            trace.chosen_osm_id,
            trace.chosen_platform_id,
            trace.chosen_station_name,
            trace.snap_distance_m.map(|d| format!("{d:.1}m")),
        );
        if trace.candidates.is_empty() {
            println!("  Candidates: (none)");
        } else {
            println!("  Candidates evaluated ({}):", trace.candidates.len());
            for (i, c) in trace.candidates.iter().enumerate() {
                let status = if c.accepted { "OK" } else { "REJ" };
                println!(
                    "    {:2}. [{}] {:20} id={:<18} raw={:6.1}m score={:7.1}m name={:?} ref={:?} | {}",
                    i + 1,
                    status,
                    c.stage,
                    format!("{:?}", c.osm_id),
                    c.raw_distance_m,
                    if c.final_score_m.is_finite() {
                        c.final_score_m
                    } else {
                        9999.9
                    },
                    c.osm_name,
                    c.osm_ref,
                    c.note,
                );
            }
        }
    }
}
