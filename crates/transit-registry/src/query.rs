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
    pub pt: [f64; 2],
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
    pub pt: [f64; 2],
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
    pub coords: Vec<[f64; 2]>,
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
    reg: &'a TransitRegistry,
}

impl<'a> QueryApi<'a> {
    pub fn new(reg: &'a TransitRegistry) -> Self {
        Self { reg }
    }

    fn feed_names_for_stop(&self, id: CanonicalStopId) -> Vec<String> {
        let mut names: Vec<String> = self
            .reg
            .stops
            .gtfs_refs(id)
            .iter()
            .filter_map(|r| self.reg.feed_name(r.feed).map(str::to_string))
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    fn feed_names_for_route(&self, id: RouteId) -> Vec<String> {
        let mut names: Vec<String> = self
            .reg
            .routes
            .gtfs_refs(id)
            .iter()
            .filter_map(|r| self.reg.feed_name(r.feed).map(str::to_string))
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    fn stop_summary(&self, id: CanonicalStopId) -> Option<StopSummary> {
        let s = self.reg.stops.get(id)?;
        Some(StopSummary {
            id: s.id,
            display_name: s.display_name.clone(),
            stop_code: s.stop_code.clone(),
            modes: s.modes.clone(),
            pt: s.pt,
            station_id: s.station_id,
            feeds: self.feed_names_for_stop(id),
        })
    }

    fn route_summary(&self, id: RouteId) -> Option<RouteSummary> {
        let r = self.reg.routes.route(id)?;
        Some(RouteSummary {
            id: r.id,
            mode: r.mode,
            display_name: r.display_name.clone(),
            headsign: r.headsign.clone(),
            stop_count: self.reg.routes.route_stops(id).len(),
            segment_count: self.reg.routes.route_segments(id).len(),
            feeds: self.feed_names_for_route(id),
        })
    }

    /// `GET /stops/:id`
    pub fn get_stop(&self, id: CanonicalStopId) -> Option<StopDetail> {
        let s = self.reg.stops.get(id)?;
        Some(StopDetail {
            id: s.id,
            display_name: s.display_name.clone(),
            stop_code: s.stop_code.clone(),
            osm_name: s.osm_name.clone(),
            modes: s.modes.clone(),
            pt: s.pt,
            placement: s.placement.clone(),
            station_id: s.station_id,
            platform_ids: self.reg.stops.platform_ids(id).to_vec(),
            aliases: self.reg.stops.aliases(id).to_vec(),
            gtfs_refs: self.reg.stops.gtfs_refs(id).to_vec(),
            connected_stop_ids: self.reg.stops.connected(id).to_vec(),
            route_ids: self.reg.routes.routes_for_stop(id).to_vec(),
        })
    }

    /// `GET /feeds/:feed_id/stops/:gtfs_stop_id`
    pub fn get_stop_by_gtfs(&self, feed: FeedId, gtfs_stop_id: &str) -> Option<StopDetail> {
        let id = self.reg.stops.id_by_gtfs(feed, gtfs_stop_id)?;
        self.get_stop(id)
    }

    /// `GET /stops/search?q=...&limit=...`
    pub fn search_stops(&self, query: &str, limit: usize) -> Vec<StopSummary> {
        let exact = self.reg.stops.ids_by_alias(query);
        if !exact.is_empty() {
            return exact
                .into_iter()
                .take(limit)
                .filter_map(|id| self.stop_summary(id))
                .collect();
        }
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        self.reg
            .stops
            .as_slice()
            .iter()
            .filter(|s| {
                s.display_name.to_lowercase().contains(&q)
                    || self
                        .reg
                        .stops
                        .aliases(s.id)
                        .iter()
                        .any(|a| a.contains(&q))
            })
            .take(limit)
            .filter_map(|s| self.stop_summary(s.id))
            .collect()
    }

    /// `GET /stops/:id/routes`
    pub fn get_routes_for_stop(&self, id: CanonicalStopId) -> Vec<RouteSummary> {
        self.reg
            .routes
            .routes_for_stop(id)
            .iter()
            .filter_map(|&rid| self.route_summary(rid))
            .collect()
    }

    /// `GET /routes?name=...&mode=...`
    pub fn find_routes(
        &self,
        short_name: &str,
        mode_filter: Option<TransitMode>,
    ) -> Vec<RouteSummary> {
        self.reg
            .routes
            .routes_by_short_name(short_name)
            .into_iter()
            .filter(|&rid| {
                mode_filter.is_none_or(|m| {
                    self.reg
                        .routes
                        .route(rid)
                        .is_some_and(|r| r.mode == m)
                })
            })
            .filter_map(|rid| self.route_summary(rid))
            .collect()
    }

    /// `GET /routes/:id` (includes Bezier-smoothed geometry + ordered canonical stops)
    pub fn get_route(&self, id: RouteId) -> Option<RouteDetail> {
        let r = self.reg.routes.route(id)?;
        let stops = self
            .reg
            .routes
            .route_stops(id)
            .iter()
            .filter_map(|&cid| self.stop_summary(cid))
            .collect();
        Some(RouteDetail {
            id: r.id,
            mode: r.mode,
            display_name: r.display_name.clone(),
            headsign: r.headsign.clone(),
            osm_names: r.osm_names.clone(),
            gtfs_refs: self.reg.routes.gtfs_refs(id).to_vec(),
            stops,
            coords: self.reg.routes.reconstruct_route_coords(id),
            snap_failures: r.snap_failures,
            route_gaps: r.route_gaps,
        })
    }

    /// `GET /stations/:id` (full station anatomy: stops, platforms, buildings, passages, exits)
    pub fn get_station(&self, id: StationId) -> Option<StationDetail> {
        let st = self.reg.stations.get(id)?;
        let stops = self
            .reg
            .stations
            .stop_ids(id)
            .iter()
            .filter_map(|&cid| self.stop_summary(cid))
            .collect();
        let platforms = self
            .reg
            .stations
            .platform_ids(id)
            .iter()
            .filter_map(|&pid| self.reg.platforms.get(pid).cloned())
            .collect();
        let buildings = self
            .reg
            .stations
            .building_indices(id)
            .iter()
            .filter_map(|&i| self.reg.stations.buildings().get(i as usize).cloned())
            .collect();
        let passages = self
            .reg
            .stations
            .passage_indices(id)
            .iter()
            .filter_map(|&i| self.reg.stations.passages().get(i as usize).cloned())
            .collect();
        let exits = self
            .reg
            .stations
            .exit_indices(id)
            .iter()
            .filter_map(|&i| self.reg.stations.exits().get(i as usize).cloned())
            .collect();
        Some(StationDetail {
            id: st.id,
            name: st.name.clone(),
            center: st.center,
            stops,
            platforms,
            buildings,
            passages,
            exits,
        })
    }
}
