use std::collections::HashSet;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use csv::ByteRecord;
use zip::ZipArchive;

use crate::config::hooks::RawRouteInfo;
use crate::config::{CrossFeedRules, FeedProfile};
use crate::error::{MatcherError, MatcherResult};
use crate::fast_hash::FastHashMap;
use crate::geo::is_valid_wgs84;

use super::super::csv_reader::{
    field_bytes, field_str, find_zip_entry_name, header_index_map, open_csv_reader,
    parse_f64_bytes, parse_u32_bytes,
};
use super::super::types::{GtfsLoadStats, RouteDecision, evaluate_route};
use super::{ActiveRoute, ByteIndexMap, ParsedTrips, PatternAccumulator, RawStop, ShapePointsList};

pub(super) fn read_raw_stops(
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
    let mut stop_id_to_index: ByteIndexMap = FastHashMap::default();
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

pub(super) fn read_active_routes(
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
    let mut route_id_to_index: ByteIndexMap = FastHashMap::default();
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

pub(super) fn read_trips_and_patterns(
    archive: &mut ZipArchive<BufReader<File>>,
    profile: &FeedProfile,
    zip_path: &Path,
    route_id_to_index: &ByteIndexMap,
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
    let mut trip_id_to_index: ByteIndexMap = FastHashMap::default();
    let mut trip_to_pattern: Vec<u32> = Vec::new();
    let mut trip_ids: Vec<String> = Vec::new();
    let mut needed_shapes: ByteIndexMap = FastHashMap::default();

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

pub(super) fn read_stop_times(
    archive: &mut ZipArchive<BufReader<File>>,
    profile: &FeedProfile,
    zip_path: &Path,
    stop_id_to_index: &ByteIndexMap,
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
    let mut last_trip_bytes: Vec<u8> = Vec::new();
    let mut last_trip_lookup: Option<u32> = None;
    let mut record = ByteRecord::new();

    while reader.read_byte_record(&mut record).map_err(|error| {
        MatcherError::gtfs(&profile.id, zip_path, "stop_times.txt", error.to_string())
    })? {
        let trip_bytes = field_bytes(&record, trip_id_column);
        let trip_index = if !last_trip_bytes.is_empty() && trip_bytes == last_trip_bytes.as_slice()
        {
            match last_trip_lookup {
                Some(idx) => idx,
                None => continue,
            }
        } else {
            last_trip_bytes.clear();
            last_trip_bytes.extend_from_slice(trip_bytes);
            last_trip_lookup = parsed_trips.trip_id_to_index.get(trip_bytes).copied();
            match last_trip_lookup {
                Some(idx) => idx,
                None => continue,
            }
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

pub(super) fn read_shapes(
    archive: &mut ZipArchive<BufReader<File>>,
    profile: &FeedProfile,
    zip_path: &Path,
    needed_shapes: &ByteIndexMap,
    stats: &mut GtfsLoadStats,
) -> MatcherResult<ShapePointsList> {
    let mut shapes: ShapePointsList = vec![Vec::new(); needed_shapes.len()];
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

    let mut last_shape_bytes: Vec<u8> = Vec::new();
    let mut last_shape_lookup: Option<u32> = None;
    let mut record = ByteRecord::new();
    while reader.read_byte_record(&mut record).map_err(|error| {
        MatcherError::gtfs(&profile.id, zip_path, "shapes.txt", error.to_string())
    })? {
        let shape_bytes = field_bytes(&record, shape_id_column);
        let shape_index =
            if !last_shape_bytes.is_empty() && shape_bytes == last_shape_bytes.as_slice() {
                match last_shape_lookup {
                    Some(idx) => idx,
                    None => continue,
                }
            } else {
                last_shape_bytes.clear();
                last_shape_bytes.extend_from_slice(shape_bytes);
                last_shape_lookup = needed_shapes.get(shape_bytes).copied();
                match last_shape_lookup {
                    Some(idx) => idx,
                    None => continue,
                }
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
