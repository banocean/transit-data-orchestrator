use std::collections::HashSet;
use std::fs::File;
use std::io::BufReader;
use std::num::NonZeroU32;
use std::path::Path;

use csv::ByteRecord;
use transit_registry::schedules::{ScheduleStoreBuilder, ServiceCalendar};
use transit_registry::{CanonicalStopId, FeedId, RouteId, TransitMode};
use zip::ZipArchive;

use crate::config::hooks::RawRouteInfo;
use crate::config::{CrossFeedRules, FeedProfile};
use crate::error::{MatcherError, MatcherResult};
use crate::fast_hash::FastHashMap;

use super::super::csv_reader::{
    field_bytes, field_str, find_zip_entry_name, header_index_map, open_csv_reader, parse_u32_bytes,
};
use super::super::types::{RouteDecision, evaluate_route};
use super::{ScheduleLoadStats, parse_gtfs_time_sec};

pub(super) type StopTarget = (CanonicalStopId, Option<NonZeroU32>);
pub(super) type ScheduleRouteMap = FastHashMap<Box<[u8]>, (Option<RouteId>, String, TransitMode)>;
pub(super) type FrequencyTemplateMap = FastHashMap<Box<[u8]>, Vec<TemplateStopTime>>;

#[derive(Debug, Clone)]
pub(super) struct ScheduleTripMeta {
    pub trip_index: u32,
    pub service_id: u32,
    pub trip_id: String,
    pub route_id: Option<RouteId>,
    pub route_short_name: String,
    pub headsign: String,
    pub mode: TransitMode,
    pub has_frequencies: bool,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct FrequencyWindow {
    pub start_sec: u32,
    pub end_sec: u32,
    pub headway_sec: u32,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct TemplateStopTime {
    pub stop_id: CanonicalStopId,
    pub arrival_sec: u32,
    pub departure_sec: u32,
    pub platform_code: Option<NonZeroU32>,
    pub sequence: u32,
    pub pickup_disabled: bool,
}

fn get_or_create_calendar(
    raw_service_id: &[u8],
    service_id_map: &mut FastHashMap<Box<[u8]>, usize>,
    calendars: &mut Vec<ServiceCalendar>,
    next_service_id: &mut u32,
) -> usize {
    if let Some(&index) = service_id_map.get(raw_service_id) {
        return index;
    }
    let index = calendars.len();
    let service_id = *next_service_id;
    *next_service_id += 1;
    calendars.push(ServiceCalendar {
        service_id,
        weekday_mask: 0,
        start_date: 0,
        end_date: 0,
        added_dates: Vec::new(),
        removed_dates: Vec::new(),
    });
    service_id_map.insert(raw_service_id.to_vec().into_boxed_slice(), index);
    index
}

pub(super) fn read_calendars(
    archive: &mut ZipArchive<BufReader<File>>,
    profile: &FeedProfile,
    zip_path: &Path,
    service_id_map: &mut FastHashMap<Box<[u8]>, usize>,
    calendars: &mut Vec<ServiceCalendar>,
    next_service_id: &mut u32,
    stats: &mut ScheduleLoadStats,
) -> MatcherResult<()> {
    let Some(entry) = find_zip_entry_name(archive, "calendar.txt") else {
        return Ok(());
    };
    let mut reader = open_csv_reader(archive, &entry, &profile.id, zip_path)?;
    let headers = reader
        .byte_headers()
        .map_err(|error| {
            MatcherError::gtfs(&profile.id, zip_path, "calendar.txt", error.to_string())
        })?
        .clone();
    let columns = header_index_map(&headers);
    let service_id_column = columns.get("service_id").copied();
    let day_columns = [
        columns.get("monday").copied(),
        columns.get("tuesday").copied(),
        columns.get("wednesday").copied(),
        columns.get("thursday").copied(),
        columns.get("friday").copied(),
        columns.get("saturday").copied(),
        columns.get("sunday").copied(),
    ];
    let start_date_column = columns.get("start_date").copied();
    let end_date_column = columns.get("end_date").copied();

    let mut record = ByteRecord::new();
    while reader.read_byte_record(&mut record).map_err(|error| {
        MatcherError::gtfs(&profile.id, zip_path, "calendar.txt", error.to_string())
    })? {
        let service_bytes = field_bytes(&record, service_id_column);
        if service_bytes.is_empty() {
            stats.malformed_rows += 1;
            continue;
        }
        let Some(start_date) = parse_u32_bytes(field_bytes(&record, start_date_column)) else {
            stats.malformed_rows += 1;
            continue;
        };
        let Some(end_date) = parse_u32_bytes(field_bytes(&record, end_date_column)) else {
            stats.malformed_rows += 1;
            continue;
        };
        let mut weekday_mask = 0u8;
        for (bit, day_column) in day_columns.iter().enumerate() {
            if field_bytes(&record, *day_column) == b"1" {
                weekday_mask |= 1u8 << bit;
            }
        }
        let index =
            get_or_create_calendar(service_bytes, service_id_map, calendars, next_service_id);
        calendars[index].weekday_mask = weekday_mask;
        calendars[index].start_date = start_date;
        calendars[index].end_date = end_date;
    }

    Ok(())
}

pub(super) fn read_calendar_dates(
    archive: &mut ZipArchive<BufReader<File>>,
    profile: &FeedProfile,
    zip_path: &Path,
    service_id_map: &mut FastHashMap<Box<[u8]>, usize>,
    calendars: &mut Vec<ServiceCalendar>,
    next_service_id: &mut u32,
    stats: &mut ScheduleLoadStats,
) -> MatcherResult<()> {
    let Some(entry) = find_zip_entry_name(archive, "calendar_dates.txt") else {
        return Ok(());
    };
    let mut reader = open_csv_reader(archive, &entry, &profile.id, zip_path)?;
    let headers = reader
        .byte_headers()
        .map_err(|error| {
            MatcherError::gtfs(
                &profile.id,
                zip_path,
                "calendar_dates.txt",
                error.to_string(),
            )
        })?
        .clone();
    let columns = header_index_map(&headers);
    let service_id_column = columns.get("service_id").copied();
    let date_column = columns.get("date").copied();
    let exception_type_column = columns.get("exception_type").copied();

    let mut record = ByteRecord::new();
    while reader.read_byte_record(&mut record).map_err(|error| {
        MatcherError::gtfs(
            &profile.id,
            zip_path,
            "calendar_dates.txt",
            error.to_string(),
        )
    })? {
        let service_bytes = field_bytes(&record, service_id_column);
        if service_bytes.is_empty() {
            stats.malformed_rows += 1;
            continue;
        }
        let Some(date) = parse_u32_bytes(field_bytes(&record, date_column)) else {
            stats.malformed_rows += 1;
            continue;
        };
        let exception_type = parse_u32_bytes(field_bytes(&record, exception_type_column)).unwrap_or(0);
        let index =
            get_or_create_calendar(service_bytes, service_id_map, calendars, next_service_id);
        match exception_type {
            1 => calendars[index].added_dates.push(date),
            2 => calendars[index].removed_dates.push(date),
            _ => stats.malformed_rows += 1,
        }
    }

    Ok(())
}

pub(super) fn read_schedule_routes(
    archive: &mut ZipArchive<BufReader<File>>,
    profile: &FeedProfile,
    zip_path: &Path,
    route_lookup: &FastHashMap<Box<[u8]>, RouteId>,
    cross_feed: &CrossFeedRules,
    active_feeds: &HashSet<String>,
) -> MatcherResult<Option<ScheduleRouteMap>> {
    let Some(routes_entry) = find_zip_entry_name(archive, "routes.txt") else {
        return Ok(None);
    };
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

    let mut active_routes: FastHashMap<Box<[u8]>, (Option<RouteId>, String, TransitMode)> =
        FastHashMap::default();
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
        if let RouteDecision::Keep(mode) = evaluate_route(profile, &raw_info, cross_feed, active_feeds)
        {
            let display_short = if !short_name.is_empty() {
                short_name
            } else if !long_name.is_empty() {
                long_name
            } else {
                route_id.clone()
            };
            let key = route_id.as_bytes().to_vec().into_boxed_slice();
            let registry_route_id = route_lookup.get(key.as_ref()).copied();
            active_routes.insert(key, (registry_route_id, display_short, mode));
        }
    }

    Ok(Some(active_routes))
}

pub(super) fn read_frequencies(
    archive: &mut ZipArchive<BufReader<File>>,
    profile: &FeedProfile,
    zip_path: &Path,
    stats: &mut ScheduleLoadStats,
) -> MatcherResult<FastHashMap<Box<[u8]>, Vec<FrequencyWindow>>> {
    let mut frequencies_by_trip: FastHashMap<Box<[u8]>, Vec<FrequencyWindow>> =
        FastHashMap::default();
    let Some(entry) = find_zip_entry_name(archive, "frequencies.txt") else {
        return Ok(frequencies_by_trip);
    };
    let mut reader = open_csv_reader(archive, &entry, &profile.id, zip_path)?;
    let headers = reader
        .byte_headers()
        .map_err(|error| {
            MatcherError::gtfs(&profile.id, zip_path, "frequencies.txt", error.to_string())
        })?
        .clone();
    let columns = header_index_map(&headers);
    let trip_id_column = columns.get("trip_id").copied();
    let start_time_column = columns.get("start_time").copied();
    let end_time_column = columns.get("end_time").copied();
    let headway_column = columns.get("headway_secs").copied();

    let mut record = ByteRecord::new();
    while reader.read_byte_record(&mut record).map_err(|error| {
        MatcherError::gtfs(&profile.id, zip_path, "frequencies.txt", error.to_string())
    })? {
        let trip_bytes = field_bytes(&record, trip_id_column);
        let start_sec = parse_gtfs_time_sec(field_bytes(&record, start_time_column));
        let end_sec = parse_gtfs_time_sec(field_bytes(&record, end_time_column));
        let headway_sec = parse_u32_bytes(field_bytes(&record, headway_column));
        match (start_sec, end_sec, headway_sec) {
            (Some(start), Some(end), Some(headway))
                if !trip_bytes.is_empty() && headway > 0 && start < end =>
            {
                frequencies_by_trip
                    .entry(trip_bytes.to_vec().into_boxed_slice())
                    .or_default()
                    .push(FrequencyWindow {
                        start_sec: start,
                        end_sec: end,
                        headway_sec: headway,
                    });
            }
            _ => stats.malformed_rows += 1,
        }
    }

    Ok(frequencies_by_trip)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn read_schedule_trips(
    archive: &mut ZipArchive<BufReader<File>>,
    feed_id: FeedId,
    profile: &FeedProfile,
    zip_path: &Path,
    active_routes: &ScheduleRouteMap,
    frequencies_by_trip: &FastHashMap<Box<[u8]>, Vec<FrequencyWindow>>,
    service_id_map: &mut FastHashMap<Box<[u8]>, usize>,
    calendars: &mut Vec<ServiceCalendar>,
    next_service_id: &mut u32,
    builder: &mut ScheduleStoreBuilder,
) -> MatcherResult<Option<FastHashMap<Box<[u8]>, ScheduleTripMeta>>> {
    let Some(trips_entry) = find_zip_entry_name(archive, "trips.txt") else {
        return Ok(None);
    };
    let mut reader = open_csv_reader(archive, &trips_entry, &profile.id, zip_path)?;
    let headers = reader
        .byte_headers()
        .map_err(|error| MatcherError::gtfs(&profile.id, zip_path, "trips.txt", error.to_string()))?
        .clone();
    let columns = header_index_map(&headers);
    let trip_id_column = columns.get("trip_id").copied();
    let route_id_column = columns.get("route_id").copied();
    let service_id_column = columns.get("service_id").copied();
    let headsign_column = columns.get("trip_headsign").copied();

    let mut trips_map: FastHashMap<Box<[u8]>, ScheduleTripMeta> = FastHashMap::default();
    let mut record = ByteRecord::new();

    while reader.read_byte_record(&mut record).map_err(|error| {
        MatcherError::gtfs(&profile.id, zip_path, "trips.txt", error.to_string())
    })? {
        let route_bytes = field_bytes(&record, route_id_column);
        let Some((route_id, route_short_name, mode)) = active_routes.get(route_bytes) else {
            continue;
        };
        let trip_bytes = field_bytes(&record, trip_id_column);
        if trip_bytes.is_empty() {
            continue;
        }
        let service_bytes = field_bytes(&record, service_id_column);
        let service_id = if !service_bytes.is_empty() {
            let calendar_index =
                get_or_create_calendar(service_bytes, service_id_map, calendars, next_service_id);
            calendars[calendar_index].service_id
        } else {
            u32::MAX
        };
        let trip_id = String::from_utf8_lossy(trip_bytes).trim().to_string();
        let headsign = field_str(&record, headsign_column);
        let has_frequencies = frequencies_by_trip.contains_key(trip_bytes);
        let trip_index = if !has_frequencies {
            builder.intern_trip(
                feed_id,
                service_id,
                &trip_id,
                *route_id,
                route_short_name,
                &headsign,
                *mode,
            )
        } else {
            u32::MAX
        };
        trips_map.insert(
            trip_bytes.to_vec().into_boxed_slice(),
            ScheduleTripMeta {
                trip_index,
                service_id,
                trip_id,
                route_id: *route_id,
                route_short_name: route_short_name.clone(),
                headsign,
                mode: *mode,
                has_frequencies,
            },
        );
    }

    Ok(Some(trips_map))
}

pub(super) fn read_schedule_stop_times(
    archive: &mut ZipArchive<BufReader<File>>,
    profile: &FeedProfile,
    zip_path: &Path,
    trips_map: &FastHashMap<Box<[u8]>, ScheduleTripMeta>,
    stop_lookup: &FastHashMap<Box<[u8]>, Vec<(TransitMode, StopTarget)>>,
    builder: &mut ScheduleStoreBuilder,
    stats: &mut ScheduleLoadStats,
) -> MatcherResult<Option<FrequencyTemplateMap>> {
    let Some(stop_times_entry) = find_zip_entry_name(archive, "stop_times.txt") else {
        return Ok(None);
    };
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
    let arrival_column = columns.get("arrival_time").copied();
    let departure_column = columns.get("departure_time").copied();
    let sequence_column = columns.get("stop_sequence").copied();
    let pickup_type_column = columns.get("pickup_type").copied();

    let mut frequency_templates: FastHashMap<Box<[u8]>, Vec<TemplateStopTime>> =
        FastHashMap::default();
    let mut last_trip_bytes: Vec<u8> = Vec::new();
    let mut last_trip_meta: Option<&ScheduleTripMeta> = None;
    let mut record = ByteRecord::new();

    while reader.read_byte_record(&mut record).map_err(|error| {
        MatcherError::gtfs(&profile.id, zip_path, "stop_times.txt", error.to_string())
    })? {
        let trip_bytes = field_bytes(&record, trip_id_column);
        let trip_meta = if !last_trip_bytes.is_empty() && trip_bytes == last_trip_bytes.as_slice() {
            match last_trip_meta {
                Some(meta) => meta,
                None => {
                    stats.unmatched_trip_rows += 1;
                    continue;
                }
            }
        } else {
            last_trip_bytes.clear();
            last_trip_bytes.extend_from_slice(trip_bytes);
            last_trip_meta = trips_map.get(trip_bytes);
            match last_trip_meta {
                Some(meta) => meta,
                None => {
                    stats.unmatched_trip_rows += 1;
                    continue;
                }
            }
        };
        let pickup_disabled = field_bytes(&record, pickup_type_column) == b"1";
        if pickup_disabled && !trip_meta.has_frequencies {
            continue;
        }
        let stop_bytes = field_bytes(&record, stop_id_column);
        let Some(targets) = stop_lookup.get(stop_bytes) else {
            stats.unmatched_stop_rows += 1;
            continue;
        };
        let (canonical_stop_id, platform_code) = targets
            .iter()
            .find(|(mode, _)| *mode == trip_meta.mode)
            .or_else(|| targets.first())
            .map(|&(_, target)| target)
            .unwrap();

        let departure_bytes = field_bytes(&record, departure_column);
        let arrival_bytes = field_bytes(&record, arrival_column);
        let departure_sec =
            parse_gtfs_time_sec(departure_bytes).or_else(|| parse_gtfs_time_sec(arrival_bytes));
        let arrival_sec = parse_gtfs_time_sec(arrival_bytes).or(departure_sec);
        let (Some(departure_sec), Some(arrival_sec)) = (departure_sec, arrival_sec) else {
            stats.malformed_rows += 1;
            continue;
        };

        if trip_meta.has_frequencies {
            let sequence = parse_u32_bytes(field_bytes(&record, sequence_column)).unwrap_or(0);
            frequency_templates
                .entry(trip_bytes.to_vec().into_boxed_slice())
                .or_default()
                .push(TemplateStopTime {
                    stop_id: canonical_stop_id,
                    arrival_sec,
                    departure_sec,
                    platform_code,
                    sequence,
                    pickup_disabled,
                });
        } else {
            builder.push_departure(
                canonical_stop_id,
                trip_meta.trip_index,
                departure_sec,
                arrival_sec,
                platform_code,
            );
            stats.departures_loaded += 1;
        }
    }

    Ok(Some(frequency_templates))
}
