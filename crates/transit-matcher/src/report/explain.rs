use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::config::{CrossFeedRules, FeedProfile, NamePolicy, OsmOverrides, RegionHooks};
use crate::error::{MatcherError, MatcherResult};
use crate::geo::BoundingBox;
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
    let query_lower = stop_query.trim().to_lowercase();

    let matching_stops: Vec<_> = gtfs
        .stops
        .iter()
        .filter(|stop| {
            stop.stop_id == stop_query
                || stop
                    .clean_code
                    .as_deref()
                    .is_some_and(|code| code.eq_ignore_ascii_case(stop_query))
                || stop.raw_name.to_lowercase().contains(&query_lower)
                || stop.clean_name.to_lowercase().contains(&query_lower)
        })
        .take(limit)
        .collect();

    if matching_stops.is_empty() {
        return Err(MatcherError::not_found(
            "stop",
            format!("{stop_query} in feed {}", profile.id),
        ));
    }

    let mut focus_bbox = BoundingBox::empty();
    for stop in &matching_stops {
        focus_bbox.include(stop.point);
    }
    focus_bbox = focus_bbox.expand(profile.config.bbox_margin_deg.max(0.015));

    let osm_context = OsmLoadContext {
        bbox: focus_bbox,
        config: &profile.config,
        osm_overrides,
        station_names,
        region_hooks,
    };
    let osm = load_osm_data_with_rail_capture(osm_paths, &osm_context, None, None)?;
    let graphs = build_mode_graphs(&osm, &profile.config);

    let traces = matching_stops
        .into_iter()
        .map(|stop| explain_single_stop(profile, stop, &osm, &graphs))
        .collect();
    Ok(traces)
}

pub fn print_explain_traces(traces: &[StopExplainTrace]) {
    let mut output = String::new();
    for trace in traces {
        let feed_id = &trace.feed_id;
        let stop_id = &trace.gtfs_stop_id;
        let mode = trace.mode.as_str();
        let raw_name = &trace.raw_name;
        let clean_name = &trace.clean_name;
        let clean_code = &trace.clean_code;
        let group_key = &trace.group_key;
        let lng = trace.gtfs_point[0];
        let lat = trace.gtfs_point[1];
        let placement = &trace.chosen_placement;
        let reason = &trace.chosen_reason;
        let osm_id = &trace.chosen_osm_id;
        let platform_id = &trace.chosen_platform_id;
        let station_name = &trace.chosen_station_name;
        let snap_distance = trace
            .snap_distance_m
            .map(|distance_m| format!("{distance_m:.1}m"));

        let _ = writeln!(
            output,
            "\n=== Explain Stop: feed={feed_id} stop_id='{stop_id}' mode={mode} ===\n\
             \x20 GTFS: raw={raw_name:?} clean={clean_name:?} code={clean_code:?} group_key={group_key:?} point=[{lng:.6}, {lat:.6}]\n\
             \x20 Chosen: placement={placement:?} reason='{reason}' osm_id={osm_id:?} platform={platform_id:?} station={station_name:?} snap_dist={snap_distance:?}"
        );

        if trace.candidates.is_empty() {
            let _ = writeln!(output, "  Candidates: (none)");
        } else {
            let candidate_count = trace.candidates.len();
            let _ = writeln!(output, "  Candidates evaluated ({candidate_count}):");
            for (index, candidate) in trace.candidates.iter().enumerate() {
                let rank = index + 1;
                let status = if candidate.accepted { "OK" } else { "REJ" };
                let stage = &candidate.stage;
                let candidate_id = format!("{:?}", candidate.osm_id);
                let raw_distance = candidate.raw_distance_m;
                let score = if candidate.final_score_m.is_finite() {
                    candidate.final_score_m
                } else {
                    9999.9
                };
                let osm_name = &candidate.osm_name;
                let osm_ref = &candidate.osm_ref;
                let note = &candidate.note;
                let _ = writeln!(
                    output,
                    "    {rank:2}. [{status}] {stage:20} id={candidate_id:<18} raw={raw_distance:6.1}m score={score:7.1}m name={osm_name:?} ref={osm_ref:?} | {note}"
                );
            }
        }
    }
    print!("{output}");
}
