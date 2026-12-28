mod readers;

use std::collections::HashSet;
use std::fs::File;
use std::io::BufReader;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use transit_registry::schedules::{ScheduleStore, ScheduleStoreBuilder};
use transit_registry::{CanonicalStopId, FeedId, RouteId, TransitMode, TransitRegistry};
use zip::ZipArchive;

use crate::config::{CrossFeedRules, FeedProfile};
use crate::error::{MatcherError, MatcherResult};
use crate::fast_hash::FastHashMap;

use super::csv_reader::parse_u32_bytes;
use readers::{
    FrequencyWindow, ScheduleTripMeta, StopTarget, TemplateStopTime, read_calendar_dates,
    read_calendars, read_frequencies, read_schedule_routes, read_schedule_stop_times,
    read_schedule_trips,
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

/// Parses GTFS `HH:MM:SS` (including `>= 24:00:00` overnight trips and single-digit hours).
#[inline]
pub fn parse_gtfs_time_sec(bytes: &[u8]) -> Option<u32> {
    let mut parts = bytes.split(|&byte| byte == b':');
    let hours = parse_u32_bytes(parts.next()?)?;
    let minutes = parse_u32_bytes(parts.next()?)?;
    let seconds = parse_u32_bytes(parts.next()?)?;
    if parts.next().is_some() || minutes >= 60 || seconds >= 60 {
        return None;
    }
    hours
        .checked_mul(3600)?
        .checked_add(minutes * 60)?
        .checked_add(seconds)
}

/// Streams GTFS timetables directly into [`ScheduleStoreBuilder`], applying per-feed rules
/// and expanding `frequencies.txt` templates into concrete departures.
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
        load_feed_schedule(
            feed_id,
            profile,
            zip_path,
            registry,
            cross_feed,
            active_feeds,
            &mut builder,
            &mut next_service_id,
            &mut stats,
        )?;
    }

    Ok((builder.finalize(), stats))
}

#[allow(clippy::too_many_arguments)]
fn load_feed_schedule(
    feed_id: FeedId,
    profile: &FeedProfile,
    zip_path: &Path,
    registry: &TransitRegistry,
    cross_feed: &CrossFeedRules,
    active_feeds: &HashSet<String>,
    builder: &mut ScheduleStoreBuilder,
    next_service_id: &mut u32,
    stats: &mut ScheduleLoadStats,
) -> MatcherResult<()> {
    let stop_lookup = build_stop_lookup(feed_id, registry, builder);
    if stop_lookup.is_empty() {
        return Ok(());
    }
    let route_lookup = build_route_lookup(feed_id, registry);

    let file = File::open(zip_path).map_err(|error| MatcherError::io(zip_path, error))?;
    let mut archive = ZipArchive::new(BufReader::new(file))
        .map_err(|error| MatcherError::gtfs(&profile.id, zip_path, "<zip>", error.to_string()))?;

    let mut service_id_map = FastHashMap::default();
    let mut feed_calendars = Vec::new();
    read_calendars(
        &mut archive,
        profile,
        zip_path,
        &mut service_id_map,
        &mut feed_calendars,
        next_service_id,
        stats,
    )?;
    read_calendar_dates(
        &mut archive,
        profile,
        zip_path,
        &mut service_id_map,
        &mut feed_calendars,
        next_service_id,
        stats,
    )?;

    let Some(active_routes) = read_schedule_routes(
        &mut archive,
        profile,
        zip_path,
        &route_lookup,
        cross_feed,
        active_feeds,
    )?
    else {
        return Ok(());
    };

    let frequencies_by_trip = read_frequencies(&mut archive, profile, zip_path, stats)?;
    let Some(trips_map) = read_schedule_trips(
        &mut archive,
        feed_id,
        profile,
        zip_path,
        &active_routes,
        &frequencies_by_trip,
        &mut service_id_map,
        &mut feed_calendars,
        next_service_id,
        builder,
    )?
    else {
        return Ok(());
    };

    stats.calendars_loaded += feed_calendars.len();
    builder.calendars.extend(feed_calendars);

    let Some(frequency_templates) = read_schedule_stop_times(
        &mut archive,
        profile,
        zip_path,
        &trips_map,
        &stop_lookup,
        builder,
        stats,
    )?
    else {
        return Ok(());
    };

    expand_frequency_templates(
        feed_id,
        frequency_templates,
        &trips_map,
        &frequencies_by_trip,
        builder,
        stats,
    );
    stats.feeds_loaded += 1;
    Ok(())
}

fn build_stop_lookup(
    feed_id: FeedId,
    registry: &TransitRegistry,
    builder: &mut ScheduleStoreBuilder,
) -> FastHashMap<Box<[u8]>, Vec<(TransitMode, StopTarget)>> {
    let mut stop_lookup: FastHashMap<Box<[u8]>, Vec<(TransitMode, StopTarget)>> =
        FastHashMap::default();
    for stop in registry.stops.as_slice() {
        for gtfs_ref in registry.stops.gtfs_refs(stop.id) {
            if gtfs_ref.feed == feed_id {
                let platform_code: Option<NonZeroU32> = gtfs_ref
                    .stop_code
                    .as_deref()
                    .or(stop.stop_code.as_deref())
                    .and_then(|code| builder.intern_platform_code(code));
                let target: (CanonicalStopId, Option<NonZeroU32>) = (stop.id, platform_code);
                let entry = stop_lookup
                    .entry(gtfs_ref.gtfs_stop_id.as_bytes().to_vec().into_boxed_slice())
                    .or_default();
                for &mode in &stop.modes {
                    if !entry.iter().any(|(existing_mode, _)| *existing_mode == mode) {
                        entry.push((mode, target));
                    }
                }
            }
        }
    }
    stop_lookup
}

fn build_route_lookup(feed_id: FeedId, registry: &TransitRegistry) -> FastHashMap<Box<[u8]>, RouteId> {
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
    route_lookup
}

fn expand_frequency_templates(
    feed_id: FeedId,
    frequency_templates: FastHashMap<Box<[u8]>, Vec<TemplateStopTime>>,
    trips_map: &FastHashMap<Box<[u8]>, ScheduleTripMeta>,
    frequencies_by_trip: &FastHashMap<Box<[u8]>, Vec<FrequencyWindow>>,
    builder: &mut ScheduleStoreBuilder,
    stats: &mut ScheduleLoadStats,
) {
    for (trip_key, mut template) in frequency_templates {
        let Some(trip_meta) = trips_map.get(trip_key.as_ref()) else {
            continue;
        };
        let Some(windows) = frequencies_by_trip.get(trip_key.as_ref()) else {
            continue;
        };
        if template.is_empty() {
            continue;
        }
        template.sort_unstable_by_key(|stop_time| stop_time.sequence);
        let base_sec = template[0].departure_sec.min(template[0].arrival_sec);

        for (window_index, window) in windows.iter().enumerate() {
            let mut departure_base = window.start_sec;
            let mut run_index = 0u32;
            while departure_base < window.end_sec {
                let expanded_trip_id =
                    format!("{}#f{}_{}", trip_meta.trip_id, window_index, run_index);
                let trip_index = builder.intern_trip(
                    feed_id,
                    trip_meta.service_id,
                    &expanded_trip_id,
                    trip_meta.route_id,
                    &trip_meta.route_short_name,
                    &trip_meta.headsign,
                    trip_meta.mode,
                );
                for stop_time in &template {
                    if stop_time.pickup_disabled {
                        continue;
                    }
                    let departure_offset = stop_time.departure_sec.saturating_sub(base_sec);
                    let arrival_offset = stop_time.arrival_sec.saturating_sub(base_sec);
                    builder.push_departure(
                        stop_time.stop_id,
                        trip_index,
                        departure_base.saturating_add(departure_offset),
                        departure_base.saturating_add(arrival_offset),
                        stop_time.platform_code,
                    );
                    stats.departures_loaded += 1;
                    stats.frequency_departures_expanded += 1;
                }
                departure_base = departure_base.saturating_add(window.headway_sec);
                run_index += 1;
            }
        }
    }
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
        assert_eq!(
            parse_gtfs_time_sec(b"08:15:30"),
            Some(8 * 3600 + 15 * 60 + 30)
        );
        assert_eq!(parse_gtfs_time_sec(b"7:05:00"), Some(7 * 3600 + 5 * 60));
        assert_eq!(parse_gtfs_time_sec(b"25:10:00"), Some(25 * 3600 + 10 * 60));
        assert_eq!(parse_gtfs_time_sec(b"08:65:00"), None);
        assert_eq!(parse_gtfs_time_sec(b"bad"), None);
    }

    #[test]
    fn expands_frequencies_and_reports_malformed_rows() {
        let directory = std::env::temp_dir().join(format!(
            "transit_matcher_sched_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let zip_path = directory.join("metro.zip");
        {
            let file = File::create(&zip_path).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let options = SimpleFileOptions::default();

            zip.start_file("calendar_dates.txt", options).unwrap();
            zip.write_all(b"\xef\xbb\xbfservice_id,date,exception_type\nSVC1,20260501,1\n")
                .unwrap();

            zip.start_file("routes.txt", options).unwrap();
            zip.write_all(
                b"route_id,agency_id,route_short_name,route_long_name,route_type\nM1,WTP,M1,Metro M1,1\n",
            )
            .unwrap();

            zip.start_file("trips.txt", options).unwrap();
            zip.write_all(b"route_id,service_id,trip_id,trip_headsign\nM1,SVC1,T_FREQ,Kabaty\n")
                .unwrap();

            zip.start_file("frequencies.txt", options).unwrap();
            zip.write_all(
                b"trip_id,start_time,end_time,headway_secs\nT_FREQ,08:00:00,08:15:00,300\n",
            )
            .unwrap();

            zip.start_file("stop_times.txt", options).unwrap();
            zip.write_all(
                b"trip_id,arrival_time,departure_time,stop_id,stop_sequence\n\
                  T_FREQ,00:00:00,00:00:00,A13,1\n\
                  T_FREQ,bad_time,bad_time,A13,2\n",
            )
            .unwrap();
            zip.finish().unwrap();
        }

        let mut registry_builder = TransitRegistryBuilder::new();
        let feed_id = registry_builder.register_feed("warsaw_wtp");
        let stop_id = registry_builder.stops.insert(CanonicalStop {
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
        registry_builder.stops.link_gtfs(
            stop_id,
            feed_id,
            "A13".into(),
            "Centrum".into(),
            Some("a13".into()),
        );
        let registry = registry_builder.finalize();

        let profile = FeedProfile::new("warsaw_wtp");
        let active_feeds: HashSet<String> = ["warsaw_wtp".into()].into_iter().collect();
        let (store, stats) = load_schedules(
            &[(feed_id, &profile, zip_path.clone())],
            &registry,
            &CrossFeedRules::new(),
            &active_feeds,
        )
        .expect("load_schedules");

        assert_eq!(stats.frequency_departures_expanded, 3);
        assert_eq!(stats.malformed_rows, 1);
        let departures = store.query_departures(
            stop_id,
            CalendarDate::from_yyyymmdd(20260501).unwrap(),
            8 * 3600,
            1800,
            10,
        );
        assert_eq!(departures.len(), 3);
        assert_eq!(departures[0].departure_sec, 8 * 3600);
        assert_eq!(departures[1].departure_sec, 8 * 3600 + 300);
        assert_eq!(departures[2].departure_sec, 8 * 3600 + 600);

        let _ = std::fs::remove_dir_all(&directory);
    }
}
