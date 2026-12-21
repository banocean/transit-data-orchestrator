use std::collections::HashMap;

use crate::{CanonicalStopId, Csr, FeedId, JunctionId, RouteId, SegmentId, TransitMode};

use super::{GtfsRouteRef, JunctionNode, RouteRecord, RouteRegistry, TrackSegment};

/// Mutable route graph builder.
pub struct RouteRegistryBuilder {
    junctions: Vec<JunctionNode>,
    osm_to_junction: HashMap<i64, JunctionId>,
    segments: Vec<TrackSegment>,
    chain_to_segment: HashMap<(TransitMode, Vec<i64>), SegmentId>,
    routes: Vec<RouteRecord>,
    route_refs: Vec<Vec<GtfsRouteRef>>,
    route_segments: Vec<Vec<SegmentId>>,
    route_stops: Vec<Vec<CanonicalStopId>>,
    corridor_to_route: HashMap<(TransitMode, Vec<SegmentId>), RouteId>,
}

impl RouteRegistryBuilder {
    pub fn new() -> Self {
        Self {
            junctions: Vec::new(),
            osm_to_junction: HashMap::new(),
            segments: Vec::new(),
            chain_to_segment: HashMap::new(),
            routes: Vec::new(),
            route_refs: Vec::new(),
            route_segments: Vec::new(),
            route_stops: Vec::new(),
            corridor_to_route: HashMap::new(),
        }
    }

    pub fn junction_count(&self) -> usize {
        self.junctions.len()
    }

    pub fn segment_count(&self) -> usize {
        self.segments.len()
    }

    pub fn route_count(&self) -> usize {
        self.routes.len()
    }

    pub fn total_gtfs_route_refs(&self) -> usize {
        self.route_refs.iter().map(Vec::len).sum()
    }

    pub fn get_or_insert_junction(&mut self, osm_node_id: i64, point: [f64; 2]) -> JunctionId {
        if let Some(&id) = self.osm_to_junction.get(&osm_node_id) {
            return id;
        }
        let id = JunctionId(self.junctions.len() as u32);
        self.junctions.push(JunctionNode {
            id,
            osm_node_id,
            point,
        });
        self.osm_to_junction.insert(osm_node_id, id);
        id
    }

    pub fn segment_by_chain(&self, mode: TransitMode, chain: &[i64]) -> Option<SegmentId> {
        self.chain_to_segment.get(&(mode, chain.to_vec())).copied()
    }

    pub fn insert_segment(
        &mut self,
        mode: TransitMode,
        from: JunctionId,
        to: JunctionId,
        osm_node_ids: Vec<i64>,
        bezier_coords: Vec<[f64; 2]>,
        way_names: Vec<String>,
    ) -> SegmentId {
        let id = SegmentId(self.segments.len() as u32);
        self.chain_to_segment
            .insert((mode, osm_node_ids.clone()), id);
        self.segments.push(TrackSegment {
            id,
            mode,
            from,
            to,
            osm_node_ids,
            bezier_coords,
            way_names,
        });
        id
    }

    /// Inserts a canonical route or merges `gtfs_ref` into an existing canonical route
    /// when another feed/pattern traverses the exact same `(mode, segments)` corridor.
    pub fn upsert_route(
        &mut self,
        mut record: RouteRecord,
        gtfs_ref: GtfsRouteRef,
        segments: Vec<SegmentId>,
        stops: Vec<CanonicalStopId>,
    ) -> (RouteId, bool) {
        let key = (record.mode, segments.clone());
        if let Some(&existing_id) = self.corridor_to_route.get(&key) {
            self.link_gtfs_route(existing_id, gtfs_ref);
            return (existing_id, false);
        }
        let id = RouteId(self.routes.len() as u32);
        record.id = id;
        self.corridor_to_route.insert(key, id);
        self.routes.push(record);
        self.route_refs.push(vec![gtfs_ref]);
        self.route_segments.push(segments);
        self.route_stops.push(stops);
        (id, true)
    }

    pub fn link_gtfs_route(&mut self, id: RouteId, gtfs_ref: GtfsRouteRef) {
        let Some(list) = self.route_refs.get_mut(id.0 as usize) else {
            return;
        };
        if !list.iter().any(|existing_ref| {
            existing_ref.feed == gtfs_ref.feed
                && existing_ref.gtfs_route_id == gtfs_ref.gtfs_route_id
                && existing_ref.gtfs_shape_id == gtfs_ref.gtfs_shape_id
        }) {
            list.push(gtfs_ref);
        }
    }

    pub fn route(&self, id: RouteId) -> Option<&RouteRecord> {
        self.routes.get(id.0 as usize)
    }

    pub fn finalize(self, stop_count: usize) -> RouteRegistry {
        let mut segment_routes: Vec<Vec<RouteId>> = vec![Vec::new(); self.segments.len()];
        let mut stop_routes: Vec<Vec<RouteId>> = vec![Vec::new(); stop_count];

        for (route_index, segments) in self.route_segments.iter().enumerate() {
            let route_id = RouteId(route_index as u32);
            for segment_id in segments {
                let list = &mut segment_routes[segment_id.0 as usize];
                if list.last() != Some(&route_id) {
                    list.push(route_id);
                }
            }
        }
        for (route_index, stops) in self.route_stops.iter().enumerate() {
            let route_id = RouteId(route_index as u32);
            for stop_id in stops {
                if let Some(list) = stop_routes.get_mut(stop_id.0 as usize) {
                    if !list.contains(&route_id) {
                        list.push(route_id);
                    }
                }
            }
        }

        let mut gtfs_route_index: Vec<((FeedId, String), RouteId)> = Vec::new();
        let mut short_name_index: Vec<(String, RouteId)> = Vec::new();
        for (route_index, refs) in self.route_refs.iter().enumerate() {
            let route_id = RouteId(route_index as u32);
            for gtfs_ref in refs {
                gtfs_route_index.push(((gtfs_ref.feed, gtfs_ref.gtfs_route_id.clone()), route_id));
                let normalized = gtfs_ref.route_short_name.trim().to_lowercase();
                if !normalized.is_empty() {
                    short_name_index.push((normalized, route_id));
                }
            }
        }
        gtfs_route_index.sort_unstable();
        gtfs_route_index.dedup();
        short_name_index.sort_unstable();
        short_name_index.dedup();

        let mut junction_osm_index: Vec<(i64, JunctionId)> =
            self.osm_to_junction.into_iter().collect();
        junction_osm_index.sort_unstable();

        RouteRegistry::from_parts(
            self.junctions.into_boxed_slice(),
            self.segments.into_boxed_slice(),
            self.routes.into_boxed_slice(),
            Csr::from_vecs(self.route_refs),
            Csr::from_vecs(self.route_segments),
            Csr::from_vecs(self.route_stops),
            Csr::from_vecs(segment_routes),
            Csr::from_vecs(stop_routes),
            gtfs_route_index.into_boxed_slice(),
            short_name_index.into_boxed_slice(),
            junction_osm_index.into_boxed_slice(),
        )
    }
}

impl Default for RouteRegistryBuilder {
    fn default() -> Self {
        Self::new()
    }
}
