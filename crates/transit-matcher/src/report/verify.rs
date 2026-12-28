use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use transit_registry::schedules::ScheduleStore;
use transit_registry::{TransitMode, TransitRegistry};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationSummary {
    pub feeds: Vec<String>,
    pub routes: usize,
    pub stops: usize,
    pub stations: usize,
    pub platforms: usize,
    pub segments: usize,
    pub junctions: usize,
    pub buildings: usize,
    pub passages: usize,
    pub exits: usize,
    pub station_tracks: usize,
    pub departures: Option<usize>,
    pub calendars: Option<usize>,
    pub schedule_date_range: Option<(u32, u32)>,
    pub routes_by_mode: BTreeMap<String, usize>,
    pub stops_by_mode: BTreeMap<String, usize>,
    pub stops_by_placement: BTreeMap<String, usize>,
    pub snap_distance_p50_m: f64,
    pub snap_distance_p95_m: f64,
    pub snap_distance_max_m: f64,
    pub stops_with_platforms: usize,
    pub stops_with_stations: usize,
    pub stops_with_transfers: usize,
    pub orphan_stops_without_routes: usize,
    pub routes_with_gaps: usize,
    pub routes_with_zero_stops: usize,
    pub bus_stops_with_station_id: usize,
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

pub fn build_verification_summary(
    registry: &TransitRegistry,
    schedules: Option<&ScheduleStore>,
) -> VerificationSummary {
    let mut routes_by_mode: BTreeMap<String, usize> = BTreeMap::new();
    let mut routes_with_gaps = 0usize;
    let mut routes_with_zero_stops = 0usize;

    for route in registry.routes.routes() {
        *routes_by_mode
            .entry(route.mode.as_str().to_string())
            .or_insert(0) += 1;
        if route.route_gaps > 0 {
            routes_with_gaps += 1;
        }
        if registry.routes.route_stops(route.id).is_empty() {
            routes_with_zero_stops += 1;
        }
    }

    let mut stops_by_mode: BTreeMap<String, usize> = BTreeMap::new();
    let mut stops_by_placement: BTreeMap<String, usize> = BTreeMap::new();
    let mut snap_dists: Vec<f64> = Vec::with_capacity(registry.stops.len());
    let mut stops_with_platforms = 0usize;
    let mut stops_with_stations = 0usize;
    let mut stops_with_transfers = 0usize;
    let mut orphan_stops_without_routes = 0usize;
    let mut bus_stops_with_station_id = 0usize;

    for stop in registry.stops.as_slice() {
        for mode in &stop.modes {
            *stops_by_mode.entry(mode.as_str().to_string()).or_insert(0) += 1;
        }
        *stops_by_placement
            .entry(format!("{:?}", stop.placement))
            .or_insert(0) += 1;
        snap_dists.push(stop.snap_distance_m);

        if !registry.stops.platform_ids(stop.id).is_empty() {
            stops_with_platforms += 1;
        }
        if stop.station_id.is_some() {
            stops_with_stations += 1;
            if stop
                .modes
                .iter()
                .all(|m| matches!(m, TransitMode::Bus | TransitMode::Trolleybus))
            {
                bus_stops_with_station_id += 1;
            }
        }
        if !registry.stops.connected(stop.id).is_empty() {
            stops_with_transfers += 1;
        }
        if registry.routes.routes_for_stop(stop.id).is_empty() {
            orphan_stops_without_routes += 1;
        }
    }
    snap_dists.sort_unstable_by(f64::total_cmp);

    VerificationSummary {
        feeds: registry.feeds().to_vec(),
        routes: registry.routes.routes().len(),
        stops: registry.stops.len(),
        stations: registry.stations.len(),
        platforms: registry.platforms.len(),
        segments: registry.routes.segments().len(),
        junctions: registry.routes.junctions().len(),
        buildings: registry.stations.buildings().len(),
        passages: registry.stations.passages().len(),
        exits: registry.stations.exits().len(),
        station_tracks: registry.stations.station_tracks().len(),
        departures: schedules.map(ScheduleStore::departure_count),
        calendars: schedules.map(ScheduleStore::calendar_count),
        schedule_date_range: schedules.and_then(ScheduleStore::date_range),
        routes_by_mode,
        stops_by_mode,
        stops_by_placement,
        snap_distance_p50_m: percentile(&snap_dists, 0.50),
        snap_distance_p95_m: percentile(&snap_dists, 0.95),
        snap_distance_max_m: snap_dists.last().copied().unwrap_or(0.0),
        stops_with_platforms,
        stops_with_stations,
        stops_with_transfers,
        orphan_stops_without_routes,
        routes_with_gaps,
        routes_with_zero_stops,
        bus_stops_with_station_id,
    }
}

pub fn print_verification_report(
    registry: &TransitRegistry,
    schedules: Option<&ScheduleStore>,
    query: Option<&str>,
) {
    let summary = build_verification_summary(registry, schedules);
    println!("\n=== TransitRegistry Verification Report ===");
    println!("Feeds ({}): {:?}", summary.feeds.len(), summary.feeds);
    println!(
        "Totals: routes={} stops={} stations={} platforms={} segments={} junctions={}",
        summary.routes,
        summary.stops,
        summary.stations,
        summary.platforms,
        summary.segments,
        summary.junctions,
    );
    println!(
        "Anatomy: buildings={} passages={} exits={} station_tracks={}",
        summary.buildings, summary.passages, summary.exits, summary.station_tracks
    );
    if let Some(deps) = summary.departures {
        println!(
            "Schedules: departures={} calendars={} date_range={:?}",
            deps,
            summary.calendars.unwrap_or(0),
            summary.schedule_date_range
        );
    }
    println!("Routes by mode: {:?}", summary.routes_by_mode);
    println!("Stops by mode:  {:?}", summary.stops_by_mode);
    println!("Stop placement: {:?}", summary.stops_by_placement);
    println!(
        "Snap distance:  p50={:.1}m p95={:.1}m max={:.1}m",
        summary.snap_distance_p50_m, summary.snap_distance_p95_m, summary.snap_distance_max_m
    );
    println!(
        "Links/Quality:  with_platforms={} with_stations={} with_transfers={} | orphan_stops={} routes_with_gaps={} zero_stop_routes={} bus_with_station={}",
        summary.stops_with_platforms,
        summary.stops_with_stations,
        summary.stops_with_transfers,
        summary.orphan_stops_without_routes,
        summary.routes_with_gaps,
        summary.routes_with_zero_stops,
        summary.bus_stops_with_station_id,
    );

    if let Some(q) = query {
        let q_lower = q.trim().to_lowercase();
        println!("\n--- Query Inspector: '{q}' ---");
        let hits = registry.query().search_stops(q, 25);
        println!("Matching stops ({}):", hits.len());
        for hit in hits {
            let Some(detail) = registry.query().get_stop(hit.id) else {
                continue;
            };
            let plat_names: Vec<String> = detail
                .platform_ids
                .iter()
                .filter_map(|&pid| registry.platforms.get(pid))
                .map(|p| {
                    p.tags
                        .name
                        .clone()
                        .or_else(|| p.tags.ref_code.clone())
                        .unwrap_or_else(|| format!("{:?}", p.osm_key()))
                })
                .collect();
            let station_name = detail
                .station_id
                .and_then(|sid| registry.stations.get(sid))
                .map(|s| s.name.as_str())
                .unwrap_or("-");
            let connected_count = detail.connected_stop_ids.len();
            println!(
                "  [{}] '{}' code={:?} modes={:?} placement={:?} station='{}' platforms={:?} connected={} routes={} feeds={:?}",
                detail.id.0,
                detail.display_name,
                detail.stop_code,
                detail.modes,
                detail.placement,
                station_name,
                plat_names,
                connected_count,
                detail.route_ids.len(),
                hit.feeds,
            );
        }

        let matching_routes: Vec<_> = registry
            .routes
            .routes()
            .iter()
            .filter(|r| {
                r.display_name.to_lowercase().contains(&q_lower)
                    || r.headsign.to_lowercase().contains(&q_lower)
            })
            .take(10)
            .collect();
        if !matching_routes.is_empty() {
            println!("Matching routes (showing {}):", matching_routes.len());
            for r in matching_routes {
                println!(
                    "  [{}] '{}' -> '{}' mode={} stops={} segs={} gaps={}",
                    r.id.0,
                    r.display_name,
                    r.headsign,
                    r.mode.as_str(),
                    registry.routes.route_stops(r.id).len(),
                    registry.routes.route_segments(r.id).len(),
                    r.route_gaps
                );
            }
        }
    }
}
