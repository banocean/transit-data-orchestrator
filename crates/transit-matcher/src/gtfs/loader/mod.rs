mod materialize;
mod tables;

use std::collections::HashSet;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use transit_registry::TransitMode;
use zip::ZipArchive;

use crate::config::{CrossFeedRules, FeedProfile};
use crate::error::{MatcherError, MatcherResult};
use crate::fast_hash::{FastHashMap, FastHashSet};

use super::types::{GtfsData, GtfsLoadStats, GtfsStopEntry};
use materialize::{compute_feed_bounding_box, materialize_patterns, materialize_stops};
use tables::{
    read_active_routes, read_raw_stops, read_shapes, read_stop_times, read_trips_and_patterns,
};

pub(super) type ByteIndexMap = FastHashMap<Box<[u8]>, u32>;
pub(super) type ShapePointsList = Vec<Vec<(u32, [f64; 2])>>;

#[derive(Debug, Clone)]
pub(super) struct RawStop {
    pub stop_id: String,
    pub stop_name: String,
    pub stop_code: String,
    pub platform_code: String,
    pub parent_station: String,
    pub point: [f64; 2],
}

#[derive(Debug, Clone)]
pub(super) struct ActiveRoute {
    pub route_id: String,
    pub agency_id: String,
    pub short_name: String,
    pub long_name: String,
    pub mode: TransitMode,
}

#[derive(Debug, Clone)]
pub(super) struct PatternAccumulator {
    pub route_index: u32,
    pub shape_id: String,
    pub headsign: String,
    pub best_trip_id: String,
    pub best_trip_stops: Vec<(u32, u32)>,
    pub union_stops: FastHashMap<u32, u32>,
    pub had_interleaved: bool,
}

pub(super) struct ParsedTrips {
    pub pattern_accumulators: Vec<PatternAccumulator>,
    pub trip_id_to_index: ByteIndexMap,
    pub trip_to_pattern: Vec<u32>,
    pub trip_ids: Vec<String>,
    pub needed_shapes: ByteIndexMap,
}

pub(super) struct MaterializedStops {
    pub stops: Vec<GtfsStopEntry>,
    pub ignored_stop_keys: FastHashSet<(u32, TransitMode)>,
    pub resolved_stop_points: FastHashMap<(u32, TransitMode), [f64; 2]>,
}

/// Loads a GTFS `.zip` archive applying `profile` and `cross_feed` rules.
///
/// Pipeline stages:
/// 1. Read raw CSV tables (`stops.txt`, `routes.txt`, `trips.txt`, `stop_times.txt`, `shapes.txt`).
/// 2. Materialize active stops with overrides, hooks, and name/code cleanup.
/// 3. Materialize ordered route patterns and compute the outlier-filtered feed bounding box.
pub fn load_gtfs(
    zip_path: &Path,
    profile: &FeedProfile,
    cross_feed: &CrossFeedRules,
    active_feeds: &HashSet<String>,
) -> MatcherResult<GtfsData> {
    let file = File::open(zip_path).map_err(|error| MatcherError::io(zip_path, error))?;
    let mut archive = ZipArchive::new(BufReader::new(file))
        .map_err(|error| MatcherError::gtfs(&profile.id, zip_path, "<zip>", error.to_string()))?;

    let mut stats = GtfsLoadStats::default();
    let (raw_stops, stop_id_to_index) = read_raw_stops(&mut archive, profile, zip_path, &mut stats)?;
    let (active_routes, route_id_to_index) = read_active_routes(
        &mut archive,
        profile,
        zip_path,
        cross_feed,
        active_feeds,
        &mut stats,
    )?;
    let mut parsed_trips =
        read_trips_and_patterns(&mut archive, profile, zip_path, &route_id_to_index)?;

    let needed_shapes = std::mem::take(&mut parsed_trips.needed_shapes);
    let (stop_times_res, shapes_res) = rayon::join(
        || {
            let mut st_stats = GtfsLoadStats::default();
            read_stop_times(
                &mut archive,
                profile,
                zip_path,
                &stop_id_to_index,
                &mut parsed_trips,
                &mut st_stats,
            )?;
            Ok::<_, MatcherError>(st_stats.malformed_stop_time_rows)
        },
        || {
            let mut sh_stats = GtfsLoadStats::default();
            let file2 = File::open(zip_path).map_err(|error| MatcherError::io(zip_path, error))?;
            let mut archive2 = ZipArchive::new(BufReader::new(file2)).map_err(|error| {
                MatcherError::gtfs(&profile.id, zip_path, "<zip>", error.to_string())
            })?;
            let shapes = read_shapes(
                &mut archive2,
                profile,
                zip_path,
                &needed_shapes,
                &mut sh_stats,
            )?;
            Ok::<_, MatcherError>((shapes, sh_stats.malformed_shape_rows))
        },
    );
    parsed_trips.needed_shapes = needed_shapes;
    stats.malformed_stop_time_rows += stop_times_res?;
    let (shapes, malformed_shapes) = shapes_res?;
    stats.malformed_shape_rows += malformed_shapes;

    let materialized_stops = materialize_stops(
        &parsed_trips.pattern_accumulators,
        &active_routes,
        &raw_stops,
        profile,
        &mut stats,
    );

    let patterns = materialize_patterns(
        parsed_trips.pattern_accumulators,
        &active_routes,
        &raw_stops,
        &parsed_trips.needed_shapes,
        &shapes,
        &materialized_stops,
        profile,
    );
    stats.patterns_loaded = patterns.len();

    let bbox = compute_feed_bounding_box(&materialized_stops.stops, &patterns, profile, &mut stats);

    Ok(GtfsData {
        feed_id: profile.id.clone(),
        patterns,
        stops: materialized_stops.stops,
        bbox,
        stats,
    })
}
