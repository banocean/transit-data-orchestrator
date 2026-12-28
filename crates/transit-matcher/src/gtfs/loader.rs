use std::collections::HashSet;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use csv::ByteRecord;
use transit_registry::TransitMode;
use zip::ZipArchive;

use crate::config::hooks::{MutableGtfsStop, RawRouteInfo};
use crate::config::{CrossFeedRules, FeedProfile};
use crate::error::{MatcherError, MatcherResult};
use crate::fast_hash::{FastHashMap, FastHashSet};
use crate::geo::{BoundingBox, is_valid_wgs84};

use super::csv_reader::{
    field_bytes, field_str, find_zip_entry_name, header_index_map, open_csv_reader,
    parse_f64_bytes, parse_u32_bytes,
};
use super::types::{
    GtfsData, GtfsLoadStats, GtfsRoutePattern, GtfsStopEntry, RouteDecision,
    compute_outlier_filtered_bbox, evaluate_route,
};

type ByteIndexMap = FastHashMap<Box<[u8]>, u32>;
type ShapePointsList = Vec<Vec<(u32, [f64; 2])>>;

#[derive(Debug, Clone)]
struct RawStop {
    stop_id: String,
    stop_name: String,
    stop_code: String,
    platform_code: String,
    parent_station: String,
    point: [f64; 2],
}

#[derive(Debug, Clone)]
struct ActiveRoute {
    route_id: String,
    agency_id: String,
    short_name: String,
    long_name: String,
    mode: TransitMode,
}

#[derive(Debug, Clone)]
struct PatternAccumulator {
    route_index: u32,
    shape_id: String,
    headsign: String,
    best_trip_id: String,
    best_trip_stops: Vec<(u32, u32)>,
    union_stops: FastHashMap<u32, u32>,
    had_interleaved: bool,
}

struct ParsedTrips {
    pattern_accumulators: Vec<PatternAccumulator>,
    trip_id_to_index: FastHashMap<Box<[u8]>, u32>,
    trip_to_pattern: Vec<u32>,
    trip_ids: Vec<String>,
    needed_shapes: FastHashMap<Box<[u8]>, u32>,
}

struct MaterializedStops {
    stops: Vec<GtfsStopEntry>,
    ignored_stop_keys: FastHashSet<(u32, TransitMode)>,
    resolved_stop_points: FastHashMap<(u32, TransitMode), [f64; 2]>,
}

/// Loads a GTFS `.zip` archive applying `profile` and `cross_feed` rules.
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
    let mut parsed_trips = read_trips_and_patterns(
        &mut archive,
        profile,
        zip_path,
        &route_id_to_index,
    )?;

    read_stop_times(
        &mut archive,
        profile,
        zip_path,
        &stop_id_to_index,
        &mut parsed_trips,
        &mut stats,
    )?;

    let shapes = read_shapes(
        &mut archive,
        profile,
        zip_path,
        &parsed_trips.needed_shapes,
        &mut stats,
    )?;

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

fn read_raw_stops(
    archive: &mut ZipArchive<BufReader<File>>,
    profile: &FeedProfile,
    zip_path: &Path,
    stats: &mut GtfsLoadStats,
) -> MatcherResult<(Vec<RawStop>, ByteIndexMap)> {
    let stops_entry = find_zip_entry_name(archive, "stops.txt")
        .ok_or_else(|| MatcherError::gtfs(&profile.id, zip_path, "stops.txt", "missing file"))?;
    let mut reader = open_csv_reader(archive, &stops_entry, &profile.id, zip_path)?;
    let headers = reader
        .byte_headers()
        .map_err(|error| MatcherError::gtfs(&profile.id, zip_path, "stops.txt", error.to_string()))?
        .clone();
    let columns = header_index_map(&headers);
    let stop_id_column = columns.get("stop_id").copied();
    let stop_name_column = columns.get("stop_name").copied();
    let stop_code_column = columns.get("stop_code").copied();
    let platform_code_column = columns.get("platform_code").copied();
    let lat_column = columns.get("stop_lat").copied();
    let lng_column = columns.get("stop_lon").copied();
    let parent_station_column = columns.get("parent_station").copied();

    let mut raw_stops = Vec::new();
    let mut stop_id_to_index: FastHashMap<Box<[u8]>, u32> = FastHashMap::default();
    let mut record = ByteRecord::new();

    while reader
        .read_byte_record(&mut record)
        .map_err(|error| MatcherError::gtfs(&profile.id, zip_path, "stops.txt", error.to_string()))?
    {
        let id_bytes = field_bytes(&record, stop_id_column);
        if id_bytes.is_empty() {
            stats.malformed_stop_rows += 1;
            continue;
        }
        let lat = parse_f64_bytes(field_bytes(&record, lat_column));
        let lng = parse_f64_bytes(field_bytes(&record, lng_column));
        let (Some(lat), Some(lng)) = (lat, lng) else {
            stats.malformed_stop_rows += 1;
            continue;
        };
        if !is_valid_wgs84(lng, lat) {
            stats.malformed_stop_rows += 1;
            continue;
        }
        let stop_id = String::from_utf8_lossy(id_bytes).trim().to_string();
        let stop_index = raw_stops.len() as u32;
        stop_id_to_index.insert(stop_id.as_bytes().to_vec().into_boxed_slice(), stop_index);
        raw_stops.push(RawStop {
            stop_id,
            stop_name: field_str(&record, stop_name_column),
            stop_code: field_str(&record, stop_code_column),
            platform_code: field_str(&record, platform_code_column),
            parent_station: field_str(&record, parent_station_column),
            point: [lng, lat],
        });
    }

    Ok((raw_stops, stop_id_to_index))
}

fn read_active_routes(
    archive: &mut ZipArchive<BufReader<File>>,
    profile: &FeedProfile,
    zip_path: &Path,
    cross_feed: &CrossFeedRules,
    active_feeds: &HashSet<String>,
    stats: &mut GtfsLoadStats,
) -> MatcherResult<(Vec<ActiveRoute>, ByteIndexMap)> {
    let routes_entry = find_zip_entry_name(archive, "routes.txt")
        .ok_or_else(|| MatcherError::gtfs(&profile.id, zip_path, "routes.txt", "missing file"))?;
    let mut reader = open_csv_reader(archive, &routes_entry, &profile.id, zip_path)?;
    let headers = reader
        .byte_headers()
        .map_err(|error| {
            MatcherError::gtfs(&profile.id, zip_path, "routes.txt", error.to_string())
        })?
        .clone();
    let columns = header_index_map(&headers);
    let route_id_column = columns.get("route_id").copied();
    let agency_id_column = columns.get("agency_id").copied();
    let short_name_column = columns.get("route_short_name").copied();
    let long_name_column = columns.get("route_long_name").copied();
    let route_type_column = columns.get("route_type").copied();

    let mut active_routes = Vec::new();
    let mut route_id_to_index: FastHashMap<Box<[u8]>, u32> = FastHashMap::default();
    let mut record = ByteRecord::new();

    while reader.read_byte_record(&mut record).map_err(|error| {
        MatcherError::gtfs(&profile.id, zip_path, "routes.txt", error.to_string())
    })? {
        let route_id = field_str(&record, route_id_column);
        if route_id.is_empty() {
            continue;
        }
        let agency_id = field_str(&record, agency_id_column);
        let short_name = field_str(&record, short_name_column);
        let long_name = field_str(&record, long_name_column);
        let route_type: i32 = std::str::from_utf8(field_bytes(&record, route_type_column))
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or(-1);

        let raw_info = RawRouteInfo {
            route_id: &route_id,
            agency_id: &agency_id,
            route_short_name: &short_name,
            route_long_name: &long_name,
            route_type,
        };
        match evaluate_route(profile, &raw_info, cross_feed, active_feeds) {
            RouteDecision::Keep(mode) => {
                let route_index = active_routes.len() as u32;
                route_id_to_index
                    .insert(route_id.as_bytes().to_vec().into_boxed_slice(), route_index);
                active_routes.push(ActiveRoute {
                    route_id,
                    agency_id,
                    short_name,
                    long_name,
                    mode,
                });
                stats.routes_loaded += 1;
            }
            RouteDecision::Suppressed => stats.routes_suppressed += 1,
            RouteDecision::Ignored => stats.routes_ignored += 1,
            RouteDecision::UnsupportedMode => {}
        }
    }

    Ok((active_routes, route_id_to_index))
}

fn read_trips_and_patterns(
    archive: &mut ZipArchive<BufReader<File>>,
    profile: &FeedProfile,
    zip_path: &Path,
    route_id_to_index: &FastHashMap<Box<[u8]>, u32>,
) -> MatcherResult<ParsedTrips> {
    let trips_entry = find_zip_entry_name(archive, "trips.txt")
        .ok_or_else(|| MatcherError::gtfs(&profile.id, zip_path, "trips.txt", "missing file"))?;
    let mut reader = open_csv_reader(archive, &trips_entry, &profile.id, zip_path)?;
    let headers = reader
        .byte_headers()
        .map_err(|error| MatcherError::gtfs(&profile.id, zip_path, "trips.txt", error.to_string()))?
        .clone();
    let columns = header_index_map(&headers);
    let trip_id_column = columns.get("trip_id").copied();
    let route_id_column = columns.get("route_id").copied();
    let shape_id_column = columns.get("shape_id").copied();
    let headsign_column = columns.get("trip_headsign").copied();
    let direction_id_column = columns.get("direction_id").copied();

    let mut pattern_accumulators: Vec<PatternAccumulator> = Vec::new();
    let mut pattern_key_to_index: FastHashMap<(u32, String), u32> = FastHashMap::default();
    let mut trip_id_to_index: FastHashMap<Box<[u8]>, u32> = FastHashMap::default();
    let mut trip_to_pattern: Vec<u32> = Vec::new();
    let mut trip_ids: Vec<String> = Vec::new();
    let mut needed_shapes: FastHashMap<Box<[u8]>, u32> = FastHashMap::default();

    let mut record = ByteRecord::new();
    while reader
        .read_byte_record(&mut record)
        .map_err(|error| MatcherError::gtfs(&profile.id, zip_path, "trips.txt", error.to_string()))?
    {
        let route_bytes = field_bytes(&record, route_id_column);
        let Some(&route_index) = route_id_to_index.get(route_bytes) else {
            continue;
        };
        let trip_bytes = field_bytes(&record, trip_id_column);
        if trip_bytes.is_empty() {
            continue;
        }
        let shape_id = field_str(&record, shape_id_column);
        let headsign = field_str(&record, headsign_column);
        let direction_id = field_str(&record, direction_id_column);
        let pattern_key = if !shape_id.is_empty() {
            shape_id.clone()
        } else {
            format!("__noshape_dir_{direction_id}")
        };

        let pattern_index = *pattern_key_to_index
            .entry((route_index, pattern_key))
            .or_insert_with(|| {
                let index = pattern_accumulators.len() as u32;
                if !shape_id.is_empty() {
                    let next_shape_index = needed_shapes.len() as u32;
                    needed_shapes
                        .entry(shape_id.as_bytes().to_vec().into_boxed_slice())
                        .or_insert(next_shape_index);
                }
                pattern_accumulators.push(PatternAccumulator {
                    route_index,
                    shape_id: shape_id.clone(),
                    headsign: headsign.clone(),
                    best_trip_id: String::new(),
                    best_trip_stops: Vec::new(),
                    union_stops: FastHashMap::default(),
                    had_interleaved: false,
                });
                index
            });

        if pattern_accumulators[pattern_index as usize]
            .headsign
            .is_empty()
            && !headsign.is_empty()
        {
            pattern_accumulators[pattern_index as usize].headsign = headsign;
        }

        let trip_index = trip_to_pattern.len() as u32;
        let trip_id = String::from_utf8_lossy(trip_bytes).trim().to_string();
        trip_id_to_index.insert(trip_id.as_bytes().to_vec().into_boxed_slice(), trip_index);
        trip_to_pattern.push(pattern_index);
        trip_ids.push(trip_id);
    }

    Ok(ParsedTrips {
        pattern_accumulators,
        trip_id_to_index,
        trip_to_pattern,
        trip_ids,
        needed_shapes,
    })
}

fn flush_trip_stop_run(
    trip_index: u32,
    stop_buffer: &mut Vec<(u32, u32)>,
    seen_flushed: &mut [bool],
    patterns: &mut [PatternAccumulator],
    trip_to_pattern: &[u32],
    trip_ids: &[String],
) {
    if stop_buffer.is_empty() {
        return;
    }
    let pattern_index = trip_to_pattern[trip_index as usize] as usize;
    let pattern = &mut patterns[pattern_index];
    if seen_flushed[trip_index as usize] {
        // Non-contiguous rows for the same trip_id: fall back to sequence-sorted `union_stops`.
        pattern.had_interleaved = true;
        stop_buffer.clear();
        return;
    }
    seen_flushed[trip_index as usize] = true;
    let candidate_len = stop_buffer.len();
    let best_len = pattern.best_trip_stops.len();
    if candidate_len > best_len
        || (candidate_len == best_len
            && (pattern.best_trip_id.is_empty()
                || trip_ids[trip_index as usize] < pattern.best_trip_id))
    {
        pattern.best_trip_stops.clear();
        pattern.best_trip_stops.append(stop_buffer);
        pattern.best_trip_id = trip_ids[trip_index as usize].clone();
    } else {
        stop_buffer.clear();
    }
}

fn read_stop_times(
    archive: &mut ZipArchive<BufReader<File>>,
    profile: &FeedProfile,
    zip_path: &Path,
    stop_id_to_index: &FastHashMap<Box<[u8]>, u32>,
    parsed_trips: &mut ParsedTrips,
    stats: &mut GtfsLoadStats,
) -> MatcherResult<()> {
    let stop_times_entry = find_zip_entry_name(archive, "stop_times.txt").ok_or_else(|| {
        MatcherError::gtfs(&profile.id, zip_path, "stop_times.txt", "missing file")
    })?;
    let mut reader = open_csv_reader(archive, &stop_times_entry, &profile.id, zip_path)?;
    let headers = reader
        .byte_headers()
        .map_err(|error| {
            MatcherError::gtfs(&profile.id, zip_path, "stop_times.txt", error.to_string())
        })?
        .clone();
    let columns = header_index_map(&headers);
    let trip_id_column = columns.get("trip_id").copied();
    let stop_id_column = columns.get("stop_id").copied();
    let sequence_column = columns.get("stop_sequence").copied();

    let mut seen_flushed = vec![false; parsed_trips.trip_to_pattern.len()];
    let mut current_trip: Option<u32> = None;
    let mut current_buffer: Vec<(u32, u32)> = Vec::new();
    let mut record = ByteRecord::new();

    while reader.read_byte_record(&mut record).map_err(|error| {
        MatcherError::gtfs(&profile.id, zip_path, "stop_times.txt", error.to_string())
    })? {
        let trip_bytes = field_bytes(&record, trip_id_column);
        let Some(&trip_index) = parsed_trips.trip_id_to_index.get(trip_bytes) else {
            continue;
        };
        let stop_bytes = field_bytes(&record, stop_id_column);
        let Some(&stop_index) = stop_id_to_index.get(stop_bytes) else {
            stats.malformed_stop_time_rows += 1;
            continue;
        };
        let sequence = parse_u32_bytes(field_bytes(&record, sequence_column)).unwrap_or(u32::MAX);

        let pattern_index = parsed_trips.trip_to_pattern[trip_index as usize] as usize;
        parsed_trips.pattern_accumulators[pattern_index]
            .union_stops
            .entry(stop_index)
            .and_modify(|min_sequence| *min_sequence = (*min_sequence).min(sequence))
            .or_insert(sequence);

        if current_trip != Some(trip_index) {
            if let Some(previous_trip) = current_trip {
                flush_trip_stop_run(
                    previous_trip,
                    &mut current_buffer,
                    &mut seen_flushed,
                    &mut parsed_trips.pattern_accumulators,
                    &parsed_trips.trip_to_pattern,
                    &parsed_trips.trip_ids,
                );
            }
            current_trip = Some(trip_index);
        }
        current_buffer.push((sequence, stop_index));
    }

    if let Some(previous_trip) = current_trip {
        flush_trip_stop_run(
            previous_trip,
            &mut current_buffer,
            &mut seen_flushed,
            &mut parsed_trips.pattern_accumulators,
            &parsed_trips.trip_to_pattern,
            &parsed_trips.trip_ids,
        );
    }

    Ok(())
}

fn read_shapes(
    archive: &mut ZipArchive<BufReader<File>>,
    profile: &FeedProfile,
    zip_path: &Path,
    needed_shapes: &ByteIndexMap,
    stats: &mut GtfsLoadStats,
) -> MatcherResult<ShapePointsList> {
    let mut shapes: Vec<Vec<(u32, [f64; 2])>> = vec![Vec::new(); needed_shapes.len()];
    if needed_shapes.is_empty() {
        return Ok(shapes);
    }
    let Some(shapes_entry) = find_zip_entry_name(archive, "shapes.txt") else {
        return Ok(shapes);
    };

    let mut reader = open_csv_reader(archive, &shapes_entry, &profile.id, zip_path)?;
    let headers = reader
        .byte_headers()
        .map_err(|error| {
            MatcherError::gtfs(&profile.id, zip_path, "shapes.txt", error.to_string())
        })?
        .clone();
    let columns = header_index_map(&headers);
    let shape_id_column = columns.get("shape_id").copied();
    let lat_column = columns.get("shape_pt_lat").copied();
    let lng_column = columns.get("shape_pt_lon").copied();
    let sequence_column = columns.get("shape_pt_sequence").copied();

    let mut record = ByteRecord::new();
    while reader.read_byte_record(&mut record).map_err(|error| {
        MatcherError::gtfs(&profile.id, zip_path, "shapes.txt", error.to_string())
    })? {
        let shape_bytes = field_bytes(&record, shape_id_column);
        let Some(&shape_index) = needed_shapes.get(shape_bytes) else {
            continue;
        };
        let lat = parse_f64_bytes(field_bytes(&record, lat_column));
        let lng = parse_f64_bytes(field_bytes(&record, lng_column));
        let (Some(lat), Some(lng)) = (lat, lng) else {
            stats.malformed_shape_rows += 1;
            continue;
        };
        if !is_valid_wgs84(lng, lat) {
            stats.malformed_shape_rows += 1;
            continue;
        }
        let sequence = parse_u32_bytes(field_bytes(&record, sequence_column)).unwrap_or(0);
        shapes[shape_index as usize].push((sequence, [lng, lat]));
    }

    for points in &mut shapes {
        points.sort_unstable_by_key(|(sequence, _)| *sequence);
    }

    Ok(shapes)
}

fn materialize_stops(
    pattern_accumulators: &[PatternAccumulator],
    active_routes: &[ActiveRoute],
    raw_stops: &[RawStop],
    profile: &FeedProfile,
    stats: &mut GtfsLoadStats,
) -> MaterializedStops {
    let mut stop_modes_seen: FastHashSet<(u32, TransitMode)> = FastHashSet::default();
    let mut stops = Vec::new();
    let mut ignored_stop_keys: FastHashSet<(u32, TransitMode)> = FastHashSet::default();
    let mut resolved_stop_points: FastHashMap<(u32, TransitMode), [f64; 2]> = FastHashMap::default();

    for pattern in pattern_accumulators {
        let mode = active_routes[pattern.route_index as usize].mode;
        for &stop_index in pattern.union_stops.keys() {
            if !stop_modes_seen.insert((stop_index, mode)) {
                continue;
            }
            let raw = &raw_stops[stop_index as usize];
            let mut stop_name = raw.stop_name.clone();
            let mut stop_code = raw.stop_code.clone();
            let mut platform_code = raw.platform_code.clone();
            let mut parent_station = raw.parent_station.clone();
            let mut stop_lng = raw.point[0];
            let mut stop_lat = raw.point[1];

            let initial_code = if !stop_code.is_empty() {
                Some(stop_code.as_str())
            } else if !platform_code.is_empty() {
                Some(platform_code.as_str())
            } else {
                None
            };

            if profile.overrides.is_stop_ignored(
                &raw.stop_id,
                &raw.stop_name,
                initial_code,
                mode,
                raw.point,
            ) {
                ignored_stop_keys.insert((stop_index, mode));
                continue;
            }

            if let Some(new_point) = profile.overrides.stop_coords_override(
                &raw.stop_id,
                &raw.stop_name,
                initial_code,
                mode,
                raw.point,
            ) {
                stop_lng = new_point[0];
                stop_lat = new_point[1];
            }
            if let Some(new_name) = profile.overrides.stop_name_override(
                &raw.stop_id,
                &raw.stop_name,
                initial_code,
                mode,
                raw.point,
            ) {
                stop_name = new_name.to_string();
            }
            if let Some(new_code) = profile.overrides.stop_code_override(
                &raw.stop_id,
                &raw.stop_name,
                initial_code,
                mode,
                raw.point,
            ) {
                stop_code = new_code.to_string();
            }

            let mut mutable = MutableGtfsStop {
                stop_id: &raw.stop_id,
                stop_name: &mut stop_name,
                stop_code: &mut stop_code,
                platform_code: &mut platform_code,
                parent_station: &mut parent_station,
                stop_lat: &mut stop_lat,
                stop_lng: &mut stop_lng,
            };
            if !profile.hooks.adjust_gtfs_stop(&mut mutable, mode) {
                ignored_stop_keys.insert((stop_index, mode));
                continue;
            }
            if !is_valid_wgs84(stop_lng, stop_lat) {
                stats.malformed_stop_rows += 1;
                ignored_stop_keys.insert((stop_index, mode));
                continue;
            }

            resolved_stop_points.insert((stop_index, mode), [stop_lng, stop_lat]);
            let (clean_name, clean_code) = profile.names.clean_stop_name_and_code(
                &stop_name,
                &stop_code,
                &platform_code,
                &profile.config.stop_names,
            );
            stops.push(GtfsStopEntry {
                stop_id: raw.stop_id.clone(),
                raw_name: stop_name,
                clean_name,
                clean_code,
                parent_station: (!parent_station.is_empty()).then_some(parent_station),
                point: [stop_lng, stop_lat],
                mode,
            });
        }
    }

    stops.sort_unstable_by(|left, right| {
        left.stop_id
            .cmp(&right.stop_id)
            .then_with(|| left.mode.cmp(&right.mode))
    });
    stats.stops_loaded = stops.len();

    MaterializedStops {
        stops,
        ignored_stop_keys,
        resolved_stop_points,
    }
}

fn build_ordered_stop_indices(
    pattern: &mut PatternAccumulator,
    mode: TransitMode,
    raw_stops: &[RawStop],
    ignored_stop_keys: &FastHashSet<(u32, TransitMode)>,
) -> Vec<u32> {
    let mut ordered_indices: Vec<u32> = Vec::with_capacity(pattern.union_stops.len());
    let mut included: FastHashSet<u32> = FastHashSet::default();

    if !pattern.had_interleaved {
        pattern
            .best_trip_stops
            .sort_unstable_by_key(|(sequence, _)| *sequence);
        for &(_, stop_index) in &pattern.best_trip_stops {
            if !ignored_stop_keys.contains(&(stop_index, mode)) && included.insert(stop_index) {
                ordered_indices.push(stop_index);
            }
        }
    }

    let mut extra_stops: Vec<(u32, u32)> = pattern
        .union_stops
        .iter()
        .filter(|&(&stop_index, _)| {
            !included.contains(&stop_index) && !ignored_stop_keys.contains(&(stop_index, mode))
        })
        .map(|(&stop_index, &min_sequence)| (min_sequence, stop_index))
        .collect();
    extra_stops.sort_unstable_by(|left, right| {
        left.0.cmp(&right.0).then_with(|| {
            raw_stops[left.1 as usize]
                .stop_id
                .cmp(&raw_stops[right.1 as usize].stop_id)
        })
    });
    for (_, stop_index) in extra_stops {
        ordered_indices.push(stop_index);
    }

    ordered_indices
}

fn materialize_patterns(
    pattern_accumulators: Vec<PatternAccumulator>,
    active_routes: &[ActiveRoute],
    raw_stops: &[RawStop],
    needed_shapes: &FastHashMap<Box<[u8]>, u32>,
    shapes: &[Vec<(u32, [f64; 2])>],
    materialized_stops: &MaterializedStops,
    profile: &FeedProfile,
) -> Vec<GtfsRoutePattern> {
    let mut patterns = Vec::with_capacity(pattern_accumulators.len());

    for mut pattern in pattern_accumulators {
        if pattern.union_stops.is_empty() {
            continue;
        }
        let route = &active_routes[pattern.route_index as usize];
        let ordered_indices = build_ordered_stop_indices(
            &mut pattern,
            route.mode,
            raw_stops,
            &materialized_stops.ignored_stop_keys,
        );
        if ordered_indices.is_empty() {
            continue;
        }

        let ignore_shape = profile.overrides.is_shape_ignored(
            &route.route_id,
            &route.short_name,
            &route.agency_id,
            &pattern.shape_id,
            Some(route.mode),
        );
        let force_raw_gtfs_shape = profile.overrides.uses_raw_gtfs_shape(
            &route.route_id,
            &route.short_name,
            &route.agency_id,
            &pattern.shape_id,
            Some(route.mode),
        );

        let mut points: Vec<[f64; 2]> = if !ignore_shape
            && !pattern.shape_id.is_empty()
            && let Some(&shape_index) = needed_shapes.get(pattern.shape_id.as_bytes())
            && shapes[shape_index as usize].len() >= 2
        {
            shapes[shape_index as usize]
                .iter()
                .map(|&(_, point)| point)
                .collect()
        } else {
            ordered_indices
                .iter()
                .map(|&stop_index| {
                    materialized_stops
                        .resolved_stop_points
                        .get(&(stop_index, route.mode))
                        .copied()
                        .unwrap_or(raw_stops[stop_index as usize].point)
                })
                .collect()
        };

        if let Some(adjusted) = profile.hooks.adjust_route_shape(
            &route.route_id,
            &route.short_name,
            route.mode,
            &points,
        ) {
            points = adjusted;
        }
        if points.len() < 2 {
            continue;
        }

        let ordered_stop_ids: Vec<String> = ordered_indices
            .into_iter()
            .map(|stop_index| raw_stops[stop_index as usize].stop_id.clone())
            .collect();

        patterns.push(GtfsRoutePattern {
            route_id: route.route_id.clone(),
            agency_id: route.agency_id.clone(),
            route_short_name: route.short_name.clone(),
            route_long_name: route.long_name.clone(),
            headsign: pattern.headsign,
            shape_id: pattern.shape_id,
            mode: route.mode,
            points,
            ordered_stop_ids,
            force_raw_gtfs_shape,
        });
    }

    patterns.sort_unstable_by(|left, right| {
        left.route_id
            .cmp(&right.route_id)
            .then_with(|| left.shape_id.cmp(&right.shape_id))
    });
    patterns
}

fn compute_feed_bounding_box(
    stops: &[GtfsStopEntry],
    patterns: &[GtfsRoutePattern],
    profile: &FeedProfile,
    stats: &mut GtfsLoadStats,
) -> BoundingBox {
    let stop_points: Vec<[f64; 2]> = stops.iter().map(|stop| stop.point).collect();
    let (mut bbox, excluded) = compute_outlier_filtered_bbox(&stop_points);
    stats.outlier_stops_excluded_from_bbox = excluded;
    if !bbox.is_valid() {
        let shape_points: Vec<[f64; 2]> = patterns
            .iter()
            .flat_map(|pattern| pattern.points.iter().copied())
            .collect();
        let (shape_bbox, _) = compute_outlier_filtered_bbox(&shape_points);
        bbox = shape_bbox;
    }
    bbox.expand(profile.config.bbox_margin_deg)
}
