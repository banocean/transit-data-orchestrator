use serde::Serialize;

use crate::platforms::PlatformRecord;
use crate::routes::GtfsRouteRef;
use crate::stations::{StationBuilding, StationExit, StationPassage};
use crate::stops::{GtfsStopRef, StopPlacement};
use crate::{
    CanonicalStopId, FeedId, PlatformId, RouteId, StationId, TransitMode, TransitRegistry,
};

#[derive(Debug, Clone, Serialize)]
pub struct StopSummary {
    pub id: CanonicalStopId,
    pub display_name: String,
    pub stop_code: Option<String>,
    pub modes: Vec<TransitMode>,
    pub point: [f64; 2],
    pub station_id: Option<StationId>,
    pub feeds: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StopDetail {
    pub id: CanonicalStopId,
    pub display_name: String,
    pub stop_code: Option<String>,
    pub osm_name: Option<String>,
    pub modes: Vec<TransitMode>,
    pub point: [f64; 2],
    pub placement: StopPlacement,
    pub station_id: Option<StationId>,
    pub platform_ids: Vec<PlatformId>,
    pub aliases: Vec<String>,
    pub gtfs_refs: Vec<GtfsStopRef>,
    pub connected_stop_ids: Vec<CanonicalStopId>,
    pub route_ids: Vec<RouteId>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RouteSummary {
    pub id: RouteId,
    pub mode: TransitMode,
    pub display_name: String,
    pub headsign: String,
    pub stop_count: usize,
    pub segment_count: usize,
    pub feeds: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RouteDetail {
    pub id: RouteId,
    pub mode: TransitMode,
    pub display_name: String,
    pub headsign: String,
    pub osm_names: Vec<String>,
    pub gtfs_refs: Vec<GtfsRouteRef>,
    pub stops: Vec<StopSummary>,
    pub coordinates: Vec<[f64; 2]>,
    pub snap_failures: usize,
    pub route_gaps: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct StationDetail {
    pub id: StationId,
    pub name: String,
    pub center: [f64; 2],
    pub stops: Vec<StopSummary>,
    pub platforms: Vec<PlatformRecord>,
    pub buildings: Vec<StationBuilding>,
    pub passages: Vec<StationPassage>,
    pub exits: Vec<StationExit>,
}

/// Transport-agnostic query endpoints over a finalized `&TransitRegistry`
/// (ready to mount behind Axum/Actix/gRPC handlers without touching registry internals).
pub struct QueryApi<'a> {
    registry: &'a TransitRegistry,
}

impl<'a> QueryApi<'a> {
    pub fn new(registry: &'a TransitRegistry) -> Self {
        Self { registry }
    }

    fn feed_names_for_stop(&self, id: CanonicalStopId) -> Vec<String> {
        let mut names: Vec<String> = self
            .registry
            .stops
            .gtfs_refs(id)
            .iter()
            .filter_map(|gtfs_ref| self.registry.feed_name(gtfs_ref.feed).map(str::to_string))
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    fn feed_names_for_route(&self, id: RouteId) -> Vec<String> {
        let mut names: Vec<String> = self
            .registry
            .routes
            .gtfs_refs(id)
            .iter()
            .filter_map(|gtfs_ref| self.registry.feed_name(gtfs_ref.feed).map(str::to_string))
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    fn stop_summary(&self, id: CanonicalStopId) -> Option<StopSummary> {
        let stop = self.registry.stops.get(id)?;
        Some(StopSummary {
            id: stop.id,
            display_name: stop.display_name.clone(),
            stop_code: stop.stop_code.clone(),
            modes: stop.modes.clone(),
            point: stop.point,
            station_id: stop.station_id,
            feeds: self.feed_names_for_stop(id),
        })
    }

    fn route_summary(&self, id: RouteId) -> Option<RouteSummary> {
        let route = self.registry.routes.route(id)?;
        Some(RouteSummary {
            id: route.id,
            mode: route.mode,
            display_name: route.display_name.clone(),
            headsign: route.headsign.clone(),
            stop_count: self.registry.routes.route_stops(id).len(),
            segment_count: self.registry.routes.route_segments(id).len(),
            feeds: self.feed_names_for_route(id),
        })
    }

    /// `GET /stops/:id`
    pub fn get_stop(&self, id: CanonicalStopId) -> Option<StopDetail> {
        let stop = self.registry.stops.get(id)?;
        Some(StopDetail {
            id: stop.id,
            display_name: stop.display_name.clone(),
            stop_code: stop.stop_code.clone(),
            osm_name: stop.osm_name.clone(),
            modes: stop.modes.clone(),
            point: stop.point,
            placement: stop.placement,
            station_id: stop.station_id,
            platform_ids: self.registry.stops.platform_ids(id).to_vec(),
            aliases: self.registry.stops.aliases(id).to_vec(),
            gtfs_refs: self.registry.stops.gtfs_refs(id).to_vec(),
            connected_stop_ids: self.registry.stops.connected(id).to_vec(),
            route_ids: self.registry.routes.routes_for_stop(id).to_vec(),
        })
    }

    /// `GET /feeds/:feed_id/stops/:gtfs_stop_id`
    pub fn get_stop_by_gtfs(&self, feed: FeedId, gtfs_stop_id: &str) -> Option<StopDetail> {
        let id = self.registry.stops.id_by_gtfs(feed, gtfs_stop_id)?;
        self.get_stop(id)
    }

    /// `GET /stops/search?q=...&limit=...`
    pub fn search_stops(&self, query: &str, limit: usize) -> Vec<StopSummary> {
        let exact = self.registry.stops.ids_by_alias(query);
        if !exact.is_empty() {
            return exact
                .into_iter()
                .take(limit)
                .filter_map(|id| self.stop_summary(id))
                .collect();
        }
        let normalized_query = query.trim().to_lowercase();
        if normalized_query.is_empty() {
            return Vec::new();
        }
        self.registry
            .stops
            .as_slice()
            .iter()
            .filter(|stop| {
                stop.display_name.to_lowercase().contains(&normalized_query)
                    || self
                        .registry
                        .stops
                        .aliases(stop.id)
                        .iter()
                        .any(|alias| alias.contains(&normalized_query))
            })
            .take(limit)
            .filter_map(|stop| self.stop_summary(stop.id))
            .collect()
    }

    /// `GET /stops/:id/routes`
    pub fn get_routes_for_stop(&self, id: CanonicalStopId) -> Vec<RouteSummary> {
        self.registry
            .routes
            .routes_for_stop(id)
            .iter()
            .filter_map(|&route_id| self.route_summary(route_id))
            .collect()
    }

    /// `GET /routes?name=...&mode=...`
    pub fn find_routes(
        &self,
        short_name: &str,
        mode_filter: Option<TransitMode>,
    ) -> Vec<RouteSummary> {
        self.registry
            .routes
            .routes_by_short_name(short_name)
            .into_iter()
            .filter(|&route_id| {
                mode_filter.is_none_or(|mode| {
                    self.registry
                        .routes
                        .route(route_id)
                        .is_some_and(|route| route.mode == mode)
                })
            })
            .filter_map(|route_id| self.route_summary(route_id))
            .collect()
    }

    /// `GET /routes/:id` (includes Bezier-smoothed geometry + ordered canonical stops)
    pub fn get_route(&self, id: RouteId) -> Option<RouteDetail> {
        let route = self.registry.routes.route(id)?;
        let stops = self
            .registry
            .routes
            .route_stops(id)
            .iter()
            .filter_map(|&stop_id| self.stop_summary(stop_id))
            .collect();
        Some(RouteDetail {
            id: route.id,
            mode: route.mode,
            display_name: route.display_name.clone(),
            headsign: route.headsign.clone(),
            osm_names: route.osm_names.clone(),
            gtfs_refs: self.registry.routes.gtfs_refs(id).to_vec(),
            stops,
            coordinates: self.registry.routes.reconstruct_route_coords(id),
            snap_failures: route.snap_failures,
            route_gaps: route.route_gaps,
        })
    }

    /// `GET /stations/:id` (full station anatomy: stops, platforms, buildings, passages, exits)
    pub fn get_station(&self, id: StationId) -> Option<StationDetail> {
        let station = self.registry.stations.get(id)?;
        let stops = self
            .registry
            .stations
            .stop_ids(id)
            .iter()
            .filter_map(|&stop_id| self.stop_summary(stop_id))
            .collect();
        let platforms = self
            .registry
            .stations
            .platform_ids(id)
            .iter()
            .filter_map(|&platform_id| self.registry.platforms.get(platform_id).cloned())
            .collect();
        let buildings = self
            .registry
            .stations
            .building_indices(id)
            .iter()
            .filter_map(|&index| self.registry.stations.buildings().get(index as usize).cloned())
            .collect();
        let passages = self
            .registry
            .stations
            .passage_indices(id)
            .iter()
            .filter_map(|&index| self.registry.stations.passages().get(index as usize).cloned())
            .collect();
        let exits = self
            .registry
            .stations
            .exit_indices(id)
            .iter()
            .filter_map(|&index| self.registry.stations.exits().get(index as usize).cloned())
            .collect();
        Some(StationDetail {
            id: station.id,
            name: station.name.clone(),
            center: station.center,
            stops,
            platforms,
            buildings,
            passages,
            exits,
        })
    }
}
