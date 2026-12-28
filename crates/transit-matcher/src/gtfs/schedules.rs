use std::collections::HashSet;
use std::fs::File;
use std::io::BufReader;
use std::path::PathBuf;

use csv::ByteRecord;
use transit_registry::schedules::{ScheduleStore, ScheduleStoreBuilder, ServiceCalendar};
use transit_registry::{CanonicalStopId, FeedId, RouteId, TransitMode, TransitRegistry};
use zip::ZipArchive;

use crate::config::hooks::RawRouteInfo;
use crate::config::{CrossFeedRules, FeedProfile};
use crate::error::{MatcherError, MatcherResult};
use crate::fast_hash::FastHashMap;

use super::{
    RouteDecision, evaluate_route, field_bytes, field_str, find_zip_entry_name, header_index_map,
    open_csv_reader, parse_u32_bytes,
};

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ScheduleLoadStats {
    pub feeds_loaded: usize,
    pub calendars_loaded: usize,
    pub departures_loaded: usize,
    pub frequency_departures_expanded: usize,
    pub malformed_rows: usize,
    pub unmatched_stop_rows: usize,
    pub unmatched_trip_rows: usize,
}

/// Parses GTFS `HH:MM:SS` (supporting `>= 24:00:00` overnight trips and single-digit hours)
/// directly from raw UTF-8/ASCII bytes without allocating.
#[inline]
pub fn parse_gtfs_time_sec(bytes: &[u8]) -> Option<u32> {
    let mut parts = bytes.split(|&b| b == b':');
    let hours = parse_u32_bytes(parts.next()?)?;
    let mins = parse_u32_bytes(parts.next()?)?;
    let secs = parse_u32_bytes(parts.next()?)?;
    if parts.next().is_some() || mins >= 60 || secs >= 60 {
        return None;
    }
    hours
        .checked_mul(3600)?
        .checked_add(mins * 60)?
        .checked_add(secs)
}

#[derive(Debug, Clone)]
struct ScheduleTripMeta {
    trip_index: u32,
    service_id: u32,
    trip_id: String,
    route_id: Option<RouteId>,
    route_short_name: String,
    headsign: String,
    mode: TransitMode,
    has_frequencies: bool,
}

#[derive(Debug, Clone, Copy)]
struct FrequencyWindow {
    start_sec: u32,
    end_sec: u32,
    headway_sec: u32,
}

#[derive(Debug, Clone, Copy)]
struct TemplateStopTime {
    stop_id: CanonicalStopId,
    arrival_sec: u32,
    departure_sec: u32,
    platform_code: Option<std::num::NonZeroU32>,
    sequence: u32,
    pickup_disabled: bool,
}

/// Streams GTFS timetables directly into [`ScheduleStoreBuilder`] using per-feed `&FeedProfile`
/// (honoring `override_route_mode`, `ignore_route`, `suppress_agency`, `classify_route_mode`,
/// and `frequencies.txt` expansion).
pub fn load_schedules(
    feeds: &[(FeedId, &FeedProfile, PathBuf)],
    registry: &TransitRegistry,
    cross_feed: &CrossFeedRules,
    active_feeds: &HashSet<String>,
) -> MatcherResult<(ScheduleStore, ScheduleLoadStats)> {
    let mut builder = ScheduleStoreBuilder::new(registry.stops.len());
    let mut stats = ScheduleLoadStats::default();
    let mut next_service_id: u32 = 0;

    for &(feed_id, profile, ref zip_path) in feeds {
        // Pre-index feed-local `gtfs_stop_id` -> mode-aware `(CanonicalStopId, platform_code)`
        // so multi-mode stops route departures to the exact canonical stop with ZERO per-row
        // heap allocations or string interning during `stop_times.txt` streaming.
        type StopTarget = (CanonicalStopId, Option<std::num::NonZeroU32>);
        let mut stop_lookup: FastHashMap<Box<[u8]>, Vec<(TransitMode, StopTarget)>> =
            FastHashMap::default();
        for stop in registry.stops.as_slice() {
            for gtfs_ref in registry.stops.gtfs_refs(stop.id) {
                if gtfs_ref.feed == feed_id {
                    let plat_code = gtfs_ref
                        .stop_code
                        .as_deref()
                        .or(stop.stop_code.as_deref())
                        .and_then(|code| builder.intern_platform_code(code));
                    let target = (stop.id, plat_code);
                    let entry = stop_lookup
                        .entry(gtfs_ref.gtfs_stop_id.as_bytes().to_vec().into_boxed_slice())
                        .or_default();
                    for &mode in &stop.modes {
                        if !entry.iter().any(|(m, _)| *m == mode) {
                            entry.push((mode, target));
                        }
                    }
                }
            }
        }
        if stop_lookup.is_empty() {
            continue;
        }

        let mut route_lookup: FastHashMap<Box<[u8]>, RouteId> = FastHashMap::default();
        for route in registry.routes.routes() {
            for gtfs_ref in registry.routes.gtfs_refs(route.id) {
                if gtfs_ref.feed == feed_id {
                    route_lookup
                        .entry(gtfs_ref.gtfs_route_id.as_bytes().to_vec().into_boxed_slice())
                        .or_insert(route.id);
                }
            }
        }

        let file = File::open(zip_path).map_err(|err| MatcherError::io(zip_path, err))?;
        let mut archive = ZipArchive::new(BufReader::new(file))
            .map_err(|err| MatcherError::gtfs(&profile.id, zip_path, "<zip>", err.to_string()))?;

        // 1. Parse calendar.txt + calendar_dates.txt -> ServiceCalendar
        let mut service_id_map: FastHashMap<Box<[u8]>, usize> = FastHashMap::default();
        let mut feed_calendars: Vec<ServiceCalendar> = Vec::new();
        let get_or_create_calendar =
            |raw_id: &[u8],
             map: &mut FastHashMap<Box<[u8]>, usize>,
             cals: &mut Vec<ServiceCalendar>,
             next_id: &mut u32|
             -> usize {
                if let Some(&idx) = map.get(raw_id) {
                    return idx;
                }
                let idx = cals.len();
                let sid = *next_id;
                *next_id += 1;
                cals.push(ServiceCalendar {
                    service_id: sid,
                    weekday_mask: 0,
                    start_date: 0,
                    end_date: 0,
                    added_dates: Vec::new(),
                    removed_dates: Vec::new(),
                });
                map.insert(raw_id.to_vec().into_boxed_slice(), idx);
                idx
            };

        if let Some(cal_entry) = find_zip_entry_name(&mut archive, "calendar.txt") {
            let mut reader = open_csv_reader(&mut archive, &cal_entry, &profile.id, zip_path)?;
            let headers = reader
                .byte_headers()
                .map_err(|err| {
                    MatcherError::gtfs(&profile.id, zip_path, "calendar.txt", err.to_string())
                })?
                .clone();
            let cols = header_index_map(&headers);
            let col_sid = cols.get("service_id").copied();
            let day_cols = [
                cols.get("monday").copied(),
                cols.get("tuesday").copied(),
                cols.get("wednesday").copied(),
                cols.get("thursday").copied(),
                cols.get("friday").copied(),
                cols.get("saturday").copied(),
                cols.get("sunday").copied(),
            ];
            let col_start = cols.get("start_date").copied();
            let col_end = cols.get("end_date").copied();

            let mut rec = ByteRecord::new();
            while reader.read_byte_record(&mut rec).map_err(|err| {
                MatcherError::gtfs(&profile.id, zip_path, "calendar.txt", err.to_string())
            })? {
                let sid_bytes = field_bytes(&rec, col_sid);
                if sid_bytes.is_empty() {
                    stats.malformed_rows += 1;
                    continue;
                }
                let Some(start_date) = parse_u32_bytes(field_bytes(&rec, col_start)) else {
                    stats.malformed_rows += 1;
                    continue;
                };
                let Some(end_date) = parse_u32_bytes(field_bytes(&rec, col_end)) else {
                    stats.malformed_rows += 1;
                    continue;
                };
                let mut mask = 0u8;
                for (bit, day_col) in day_cols.iter().enumerate() {
                    if field_bytes(&rec, *day_col) == b"1" {
                        mask |= 1u8 << bit;
                    }
                }
                let idx = get_or_create_calendar(
                    sid_bytes,
                    &mut service_id_map,
                    &mut feed_calendars,
                    &mut next_service_id,
                );
                feed_calendars[idx].weekday_mask = mask;
                feed_calendars[idx].start_date = start_date;
                feed_calendars[idx].end_date = end_date;
            }
        }

        if let Some(cd_entry) = find_zip_entry_name(&mut archive, "calendar_dates.txt") {
            let mut reader = open_csv_reader(&mut archive, &cd_entry, &profile.id, zip_path)?;
            let headers = reader
                .byte_headers()
                .map_err(|err| {
                    MatcherError::gtfs(&profile.id, zip_path, "calendar_dates.txt", err.to_string())
                })?
                .clone();
            let cols = header_index_map(&headers);
            let col_sid = cols.get("service_id").copied();
            let col_date = cols.get("date").copied();
            let col_exc = cols.get("exception_type").copied();

            let mut rec = ByteRecord::new();
            while reader.read_byte_record(&mut rec).map_err(|err| {
                MatcherError::gtfs(&profile.id, zip_path, "calendar_dates.txt", err.to_string())
            })? {
                let sid_bytes = field_bytes(&rec, col_sid);
                if sid_bytes.is_empty() {
                    stats.malformed_rows += 1;
                    continue;
                }
                let Some(date) = parse_u32_bytes(field_bytes(&rec, col_date)) else {
                    stats.malformed_rows += 1;
                    continue;
                };
                let exc = parse_u32_bytes(field_bytes(&rec, col_exc)).unwrap_or(0);
                let idx = get_or_create_calendar(
                    sid_bytes,
                    &mut service_id_map,
                    &mut feed_calendars,
                    &mut next_service_id,
                );
                match exc {
                    1 => feed_calendars[idx].added_dates.push(date),
                    2 => feed_calendars[idx].removed_dates.push(date),
                    _ => stats.malformed_rows += 1,
                }
            }
        }

        // 2. Parse routes.txt using exact same per-feed rules as load_gtfs.
        let Some(routes_entry) = find_zip_entry_name(&mut archive, "routes.txt") else {
            continue;
        };
        let mut active_routes: FastHashMap<Box<[u8]>, (Option<RouteId>, String, TransitMode)> =
            FastHashMap::default();
        {
            let mut reader = open_csv_reader(&mut archive, &routes_entry, &profile.id, zip_path)?;
            let headers = reader
                .byte_headers()
                .map_err(|err| {
                    MatcherError::gtfs(&profile.id, zip_path, "routes.txt", err.to_string())
                })?
                .clone();
            let cols = header_index_map(&headers);
            let col_id = cols.get("route_id").copied();
            let col_agency = cols.get("agency_id").copied();
            let col_short = cols.get("route_short_name").copied();
            let col_long = cols.get("route_long_name").copied();
            let col_type = cols.get("route_type").copied();

            let mut rec = ByteRecord::new();
            while reader.read_byte_record(&mut rec).map_err(|err| {
                MatcherError::gtfs(&profile.id, zip_path, "routes.txt", err.to_string())
            })? {
                let route_id = field_str(&rec, col_id);
                if route_id.is_empty() {
                    continue;
                }
                let agency_id = field_str(&rec, col_agency);
                let short_name = field_str(&rec, col_short);
                let long_name = field_str(&rec, col_long);
                let route_type: i32 = std::str::from_utf8(field_bytes(&rec, col_type))
                    .ok()
                    .and_then(|s| s.trim().parse().ok())
                    .unwrap_or(-1);
                let raw_info = RawRouteInfo {
                    route_id: &route_id,
                    agency_id: &agency_id,
                    route_short_name: &short_name,
                    route_long_name: &long_name,
                    route_type,
                };
                if let RouteDecision::Keep(mode) =
                    evaluate_route(profile, &raw_info, cross_feed, active_feeds)
                {
                    let display_short = if !short_name.is_empty() {
                        short_name
                    } else if !long_name.is_empty() {
                        long_name
                    } else {
                        route_id.clone()
                    };
                    let key = route_id.as_bytes().to_vec().into_boxed_slice();
                    let reg_route_id = route_lookup.get(key.as_ref()).copied();
                    active_routes.insert(key, (reg_route_id, display_short, mode));
                }
            }
        }

        // 3. Parse frequencies.txt (optional) BEFORE stop_times.txt so we know which trips are frequency templates.
        let mut frequencies_by_trip: FastHashMap<Box<[u8]>, Vec<FrequencyWindow>> =
            FastHashMap::default();
        if let Some(freq_entry) = find_zip_entry_name(&mut archive, "frequencies.txt") {
            let mut reader = open_csv_reader(&mut archive, &freq_entry, &profile.id, zip_path)?;
            let headers = reader
                .byte_headers()
                .map_err(|err| {
                    MatcherError::gtfs(&profile.id, zip_path, "frequencies.txt", err.to_string())
                })?
                .clone();
            let cols = header_index_map(&headers);
            let col_trip = cols.get("trip_id").copied();
            let col_start = cols.get("start_time").copied();
            let col_end = cols.get("end_time").copied();
            let col_headway = cols.get("headway_secs").copied();

            let mut rec = ByteRecord::new();
            while reader.read_byte_record(&mut rec).map_err(|err| {
                MatcherError::gtfs(&profile.id, zip_path, "frequencies.txt", err.to_string())
            })? {
                let trip_bytes = field_bytes(&rec, col_trip);
                let start_sec = parse_gtfs_time_sec(field_bytes(&rec, col_start));
                let end_sec = parse_gtfs_time_sec(field_bytes(&rec, col_end));
                let headway_sec = parse_u32_bytes(field_bytes(&rec, col_headway));
                match (start_sec, end_sec, headway_sec) {
                    (Some(s), Some(e), Some(h)) if !trip_bytes.is_empty() && h > 0 && s < e => {
                        frequencies_by_trip
                            .entry(trip_bytes.to_vec().into_boxed_slice())
                            .or_default()
                            .push(FrequencyWindow {
                                start_sec: s,
                                end_sec: e,
                                headway_sec: h,
                            });
                    }
                    _ => stats.malformed_rows += 1,
                }
            }
        }

        // 4. Parse trips.txt and intern non-frequency trips directly into ScheduleStoreBuilder.
        let Some(trips_entry) = find_zip_entry_name(&mut archive, "trips.txt") else {
            continue;
        };
        let mut trips_map: FastHashMap<Box<[u8]>, ScheduleTripMeta> = FastHashMap::default();
        {
            let mut reader = open_csv_reader(&mut archive, &trips_entry, &profile.id, zip_path)?;
            let headers = reader
                .byte_headers()
                .map_err(|err| {
                    MatcherError::gtfs(&profile.id, zip_path, "trips.txt", err.to_string())
                })?
                .clone();
            let cols = header_index_map(&headers);
            let col_trip = cols.get("trip_id").copied();
            let col_route = cols.get("route_id").copied();
            let col_service = cols.get("service_id").copied();
            let col_headsign = cols.get("trip_headsign").copied();

            let mut rec = ByteRecord::new();
            while reader.read_byte_record(&mut rec).map_err(|err| {
                MatcherError::gtfs(&profile.id, zip_path, "trips.txt", err.to_string())
            })? {
                let route_bytes = field_bytes(&rec, col_route);
                let Some((route_id, route_short_name, mode)) = active_routes.get(route_bytes)
                else {
                    continue;
                };
                let trip_bytes = field_bytes(&rec, col_trip);
                if trip_bytes.is_empty() {
                    continue;
                }
                let service_bytes = field_bytes(&rec, col_service);
                let service_id = if !service_bytes.is_empty() {
                    let cal_idx = get_or_create_calendar(
                        service_bytes,
                        &mut service_id_map,
                        &mut feed_calendars,
                        &mut next_service_id,
                    );
                    feed_calendars[cal_idx].service_id
                } else {
                    u32::MAX
                };
                let trip_id = String::from_utf8_lossy(trip_bytes).trim().to_string();
                let headsign = field_str(&rec, col_headsign);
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
        }

        // Flush calendars for this feed into ScheduleStoreBuilder.
        stats.calendars_loaded += feed_calendars.len();
        builder.calendars.extend(feed_calendars);

        // 5. Stream stop_times.txt using ByteRecord directly into ScheduleStoreBuilder.
        let Some(st_entry) = find_zip_entry_name(&mut archive, "stop_times.txt") else {
            continue;
        };
        let mut freq_templates: FastHashMap<Box<[u8]>, Vec<TemplateStopTime>> =
            FastHashMap::default();
        {
            let mut reader = open_csv_reader(&mut archive, &st_entry, &profile.id, zip_path)?;
            let headers = reader
                .byte_headers()
                .map_err(|err| {
                    MatcherError::gtfs(&profile.id, zip_path, "stop_times.txt", err.to_string())
                })?
                .clone();
            let cols = header_index_map(&headers);
            let col_trip = cols.get("trip_id").copied();
            let col_stop = cols.get("stop_id").copied();
            let col_arr = cols.get("arrival_time").copied();
            let col_dep = cols.get("departure_time").copied();
            let col_seq = cols.get("stop_sequence").copied();
            let col_pickup = cols.get("pickup_type").copied();

            let mut rec = ByteRecord::new();
            while reader.read_byte_record(&mut rec).map_err(|err| {
                MatcherError::gtfs(&profile.id, zip_path, "stop_times.txt", err.to_string())
            })? {
                let trip_bytes = field_bytes(&rec, col_trip);
                let Some(trip_meta) = trips_map.get(trip_bytes) else {
                    stats.unmatched_trip_rows += 1;
                    continue;
                };
                let pickup_disabled = field_bytes(&rec, col_pickup) == b"1";
                // Skip drop-off-only stops (`pickup_type == 1`) from regular departures.
                if pickup_disabled && !trip_meta.has_frequencies {
                    continue;
                }
                let stop_bytes = field_bytes(&rec, col_stop);
                let Some(targets) = stop_lookup.get(stop_bytes) else {
                    stats.unmatched_stop_rows += 1;
                    continue;
                };
                let (canonical_stop_id, platform_code) = targets
                    .iter()
                    .find(|(m, _)| *m == trip_meta.mode)
                    .or_else(|| targets.first())
                    .map(|&(_, t)| t)
                    .unwrap();
                let dep_bytes = field_bytes(&rec, col_dep);
                let arr_bytes = field_bytes(&rec, col_arr);
                let dep_sec =
                    parse_gtfs_time_sec(dep_bytes).or_else(|| parse_gtfs_time_sec(arr_bytes));
                let arr_sec = parse_gtfs_time_sec(arr_bytes).or(dep_sec);
                let (Some(dep_sec), Some(arr_sec)) = (dep_sec, arr_sec) else {
                    stats.malformed_rows += 1;
                    continue;
                };

                if trip_meta.has_frequencies {
                    let seq = parse_u32_bytes(field_bytes(&rec, col_seq)).unwrap_or(0);
                    freq_templates
                        .entry(trip_bytes.to_vec().into_boxed_slice())
                        .or_default()
                        .push(TemplateStopTime {
                            stop_id: canonical_stop_id,
                            arrival_sec: arr_sec,
                            departure_sec: dep_sec,
                            platform_code,
                            sequence: seq,
                            pickup_disabled,
                        });
                } else {
                    builder.push_departure(
                        canonical_stop_id,
                        trip_meta.trip_index,
                        dep_sec,
                        arr_sec,
                        platform_code,
                    );
                    stats.departures_loaded += 1;
                }
            }
        }

        // 6. Expand frequencies.txt templates into concrete departures.
        for (trip_key, mut template) in freq_templates {
            let Some(trip_meta) = trips_map.get(trip_key.as_ref()) else {
                continue;
            };
            let Some(windows) = frequencies_by_trip.get(trip_key.as_ref()) else {
                continue;
            };
            if template.is_empty() {
                continue;
            }
            template.sort_unstable_by_key(|st| st.sequence);
            let base_sec = template[0].departure_sec.min(template[0].arrival_sec);

            for (win_idx, win) in windows.iter().enumerate() {
                let mut t = win.start_sec;
                let mut run_idx = 0u32;
                while t < win.end_sec {
                    let expanded_trip_id = format!("{}#f{}_{}", trip_meta.trip_id, win_idx, run_idx);
                    let trip_index = builder.intern_trip(
                        feed_id,
                        trip_meta.service_id,
                        &expanded_trip_id,
                        trip_meta.route_id,
                        &trip_meta.route_short_name,
                        &trip_meta.headsign,
                        trip_meta.mode,
                    );
                    for st in &template {
                        if st.pickup_disabled {
                            continue;
                        }
                        let dep_offset = st.departure_sec.saturating_sub(base_sec);
                        let arr_offset = st.arrival_sec.saturating_sub(base_sec);
                        builder.push_departure(
                            st.stop_id,
                            trip_index,
                            t.saturating_add(dep_offset),
                            t.saturating_add(arr_offset),
                            st.platform_code,
                        );
                        stats.departures_loaded += 1;
                        stats.frequency_departures_expanded += 1;
                    }
                    t = t.saturating_add(win.headway_sec);
                    run_idx += 1;
                }
            }
        }

        stats.feeds_loaded += 1;
    }

    Ok((builder.finalize(), stats))
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use transit_registry::TransitRegistryBuilder;
    use transit_registry::schedules::CalendarDate;
    use transit_registry::stops::{CanonicalStop, StopPlacement};
    use zip::write::SimpleFileOptions;

    use super::*;

    #[test]
    fn parses_standard_and_overnight_gtfs_times() {
        assert_eq!(parse_gtfs_time_sec(b"08:15:30"), Some(8 * 3600 + 15 * 60 + 30));
        assert_eq!(parse_gtfs_time_sec(b"7:05:00"), Some(7 * 3600 + 5 * 60));
        assert_eq!(parse_gtfs_time_sec(b"25:10:00"), Some(25 * 3600 + 10 * 60));
        assert_eq!(parse_gtfs_time_sec(b"08:65:00"), None);
        assert_eq!(parse_gtfs_time_sec(b"bad"), None);
    }

    #[test]
    fn expands_frequencies_and_reports_malformed_rows() {
        let dir = std::env::temp_dir().join(format!(
            "transit_matcher_sched_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let zip_path = dir.join("metro.zip");
        {
            let file = File::create(&zip_path).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let opts = SimpleFileOptions::default();

            zip.start_file("calendar_dates.txt", opts).unwrap();
            zip.write_all(b"\xef\xbb\xbfservice_id,date,exception_type\nSVC1,20260501,1\n")
                .unwrap();

            zip.start_file("routes.txt", opts).unwrap();
            zip.write_all(b"route_id,agency_id,route_short_name,route_long_name,route_type\nM1,WTP,M1,Metro M1,1\n")
                .unwrap();

            zip.start_file("trips.txt", opts).unwrap();
            zip.write_all(b"route_id,service_id,trip_id,trip_headsign\nM1,SVC1,T_FREQ,Kabaty\n")
                .unwrap();

            zip.start_file("frequencies.txt", opts).unwrap();
            zip.write_all(b"trip_id,start_time,end_time,headway_secs\nT_FREQ,08:00:00,08:15:00,300\n")
                .unwrap();

            zip.start_file("stop_times.txt", opts).unwrap();
            zip.write_all(
                b"trip_id,arrival_time,departure_time,stop_id,stop_sequence\n\
                  T_FREQ,00:00:00,00:00:00,A13,1\n\
                  T_FREQ,bad_time,bad_time,A13,2\n",
            )
            .unwrap();
            zip.finish().unwrap();
        }

        let mut reg_builder = TransitRegistryBuilder::new();
        let feed_id = reg_builder.register_feed("warsaw_wtp");
        let stop_id = reg_builder.stops.insert(CanonicalStop {
            id: CanonicalStopId(0),
            stable_id: 1,
            display_name: "Centrum".into(),
            stop_code: Some("a13".into()),
            osm_name: None,
            modes: vec![TransitMode::Subway],
            point: [21.01, 52.23],
            osm_edge: [0, 0],
            snap_distance_m: 0.0,
            placement: StopPlacement::OsmStationExact,
            platform_id: None,
            station_id: None,
            osm_way_name: None,
            level: None,
            layer: None,
        });
        reg_builder
            .stops
            .link_gtfs(stop_id, feed_id, "A13".into(), "Centrum".into(), Some("a13".into()));
        let registry = reg_builder.finalize();

        let profile = FeedProfile::new("warsaw_wtp");
        let active: HashSet<String> = ["warsaw_wtp".into()].into_iter().collect();
        let (store, stats) = load_schedules(
            &[(feed_id, &profile, zip_path.clone())],
            &registry,
            &CrossFeedRules::new(),
            &active,
        )
        .expect("load_schedules");

        // 08:00, 08:05, 08:10 -> 3 expanded departures!
        assert_eq!(stats.frequency_departures_expanded, 3);
        assert_eq!(stats.malformed_rows, 1);
        let deps = store.query_departures(
            stop_id,
            CalendarDate::from_yyyymmdd(20260501).unwrap(),
            8 * 3600,
            1800,
            10,
        );
        assert_eq!(deps.len(), 3);
        assert_eq!(deps[0].departure_sec, 8 * 3600);
        assert_eq!(deps[1].departure_sec, 8 * 3600 + 300);
        assert_eq!(deps[2].departure_sec, 8 * 3600 + 600);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
