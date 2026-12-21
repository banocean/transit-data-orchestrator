use serde::{Deserialize, Serialize};

use crate::{CanonicalStopId, Csr, FeedId, JunctionId, RouteId, SegmentId};

use super::{GtfsRouteRef, JunctionNode, RouteRecord, TrackSegment};

/// Immutable route graph backed by flat slices and CSR arrays.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct RouteRegistry {
    junctions: Box<[JunctionNode]>,
    segments: Box<[TrackSegment]>,
    routes: Box<[RouteRecord]>,
    route_refs: Csr<GtfsRouteRef>,
    route_segments: Csr<SegmentId>,
    route_stops: Csr<CanonicalStopId>,
    segment_routes: Csr<RouteId>,
    stop_routes: Csr<RouteId>,
    gtfs_route_index: Box<[((FeedId, String), RouteId)]>,
    short_name_index: Box<[(String, RouteId)]>,
    junction_osm_index: Box<[(i64, JunctionId)]>,
}

fn approx_dist_m(a: [f64; 2], b: [f64; 2]) -> f64 {
    let lat_rad = (a[1] + b[1]) * 0.5 * std::f64::consts::PI / 180.0;
    let delta_x = (a[0] - b[0]) * 111_320.0 * lat_rad.cos();
    let delta_y = (a[1] - b[1]) * 110_540.0;
    (delta_x * delta_x + delta_y * delta_y).sqrt()
}

/// Rounds a sharp corner right at a junction seam (`prev -> junction -> next`) using a
/// sagitta-bounded quadratic Bezier fillet so 3+/4-way intersection turns are also smooth.
fn append_junction_fillet(
    output: &mut Vec<[f64; 2]>,
    next_point: [f64; 2],
    max_offset_meters: f64,
    max_leg_meters: f64,
) {
    if output.len() < 2 {
        if output.last() != Some(&next_point) {
            output.push(next_point);
        }
        return;
    }
    let junction_point = *output.last().unwrap();
    let previous_point = output[output.len() - 2];
    let target_point = next_point;

    let distance_prev = approx_dist_m(previous_point, junction_point);
    let distance_next = approx_dist_m(junction_point, target_point);
    if distance_prev < 1.5 || distance_next < 1.5 {
        if output.last() != Some(&target_point) {
            output.push(target_point);
        }
        return;
    }

    let cos_lat = (junction_point[1] * std::f64::consts::PI / 180.0).cos();
    let incoming_vec = [
        (junction_point[0] - previous_point[0]) * cos_lat,
        junction_point[1] - previous_point[1],
    ];
    let outgoing_vec = [
        (target_point[0] - junction_point[0]) * cos_lat,
        target_point[1] - junction_point[1],
    ];
    let incoming_norm =
        (incoming_vec[0] * incoming_vec[0] + incoming_vec[1] * incoming_vec[1]).sqrt();
    let outgoing_norm =
        (outgoing_vec[0] * outgoing_vec[0] + outgoing_vec[1] * outgoing_vec[1]).sqrt();
    if incoming_norm < 1e-12 || outgoing_norm < 1e-12 {
        output.push(target_point);
        return;
    }
    let cos_theta = ((incoming_vec[0] * outgoing_vec[0] + incoming_vec[1] * outgoing_vec[1])
        / (incoming_norm * outgoing_norm))
        .clamp(-1.0, 1.0);
    if cos_theta > 0.996 {
        output.push(target_point);
        return;
    }

    let angle_radians = cos_theta.acos();
    let half_sin = (angle_radians * 0.5).sin().max(1e-4);
    let desired_leg = (2.0 * max_offset_meters / half_sin).min(max_leg_meters);
    let ratio_prev = (desired_leg / distance_prev).min(0.45);
    let ratio_next = (desired_leg / distance_next).min(0.45);

    let fillet_start = [
        junction_point[0] + (previous_point[0] - junction_point[0]) * ratio_prev,
        junction_point[1] + (previous_point[1] - junction_point[1]) * ratio_prev,
    ];
    let fillet_end = [
        junction_point[0] + (target_point[0] - junction_point[0]) * ratio_next,
        junction_point[1] + (target_point[1] - junction_point[1]) * ratio_next,
    ];

    output.pop();
    let steps = ((angle_radians / (std::f64::consts::PI / 20.0)).ceil() as usize).clamp(6, 16);
    for step in 0..=steps {
        let parameter = step as f64 / steps as f64;
        let inverse_parameter = 1.0 - parameter;
        let coord = [
            inverse_parameter * inverse_parameter * fillet_start[0]
                + 2.0 * inverse_parameter * parameter * junction_point[0]
                + parameter * parameter * fillet_end[0],
            inverse_parameter * inverse_parameter * fillet_start[1]
                + 2.0 * inverse_parameter * parameter * junction_point[1]
                + parameter * parameter * fillet_end[1],
        ];
        if output.last() != Some(&coord) {
            output.push(coord);
        }
    }
    if output.last() != Some(&target_point) {
        output.push(target_point);
    }
}

impl RouteRegistry {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_parts(
        junctions: Box<[JunctionNode]>,
        segments: Box<[TrackSegment]>,
        routes: Box<[RouteRecord]>,
        route_refs: Csr<GtfsRouteRef>,
        route_segments: Csr<SegmentId>,
        route_stops: Csr<CanonicalStopId>,
        segment_routes: Csr<RouteId>,
        stop_routes: Csr<RouteId>,
        gtfs_route_index: Box<[((FeedId, String), RouteId)]>,
        short_name_index: Box<[(String, RouteId)]>,
        junction_osm_index: Box<[(i64, JunctionId)]>,
    ) -> Self {
        Self {
            junctions,
            segments,
            routes,
            route_refs,
            route_segments,
            route_stops,
            segment_routes,
            stop_routes,
            gtfs_route_index,
            short_name_index,
            junction_osm_index,
        }
    }

    #[inline]
    pub fn junctions(&self) -> &[JunctionNode] {
        &self.junctions
    }

    #[inline]
    pub fn segments(&self) -> &[TrackSegment] {
        &self.segments
    }

    #[inline]
    pub fn routes(&self) -> &[RouteRecord] {
        &self.routes
    }

    #[inline]
    pub fn junction(&self, id: JunctionId) -> Option<&JunctionNode> {
        self.junctions.get(id.0 as usize)
    }

    #[inline]
    pub fn segment(&self, id: SegmentId) -> Option<&TrackSegment> {
        self.segments.get(id.0 as usize)
    }

    #[inline]
    pub fn route(&self, id: RouteId) -> Option<&RouteRecord> {
        self.routes.get(id.0 as usize)
    }

    #[inline]
    pub fn gtfs_refs(&self, id: RouteId) -> &[GtfsRouteRef] {
        self.route_refs.get(id.0 as usize)
    }

    #[inline]
    pub fn route_segments(&self, id: RouteId) -> &[SegmentId] {
        self.route_segments.get(id.0 as usize)
    }

    #[inline]
    pub fn route_stops(&self, id: RouteId) -> &[CanonicalStopId] {
        self.route_stops.get(id.0 as usize)
    }

    #[inline]
    pub fn routes_for_segment(&self, id: SegmentId) -> &[RouteId] {
        self.segment_routes.get(id.0 as usize)
    }

    #[inline]
    pub fn routes_for_stop(&self, id: CanonicalStopId) -> &[RouteId] {
        self.stop_routes.get(id.0 as usize)
    }

    pub fn routes_by_gtfs(&self, feed: FeedId, gtfs_route_id: &str) -> Vec<RouteId> {
        let start = self
            .gtfs_route_index
            .partition_point(|((entry_feed, entry_route_id), _)| {
                entry_feed
                    .cmp(&feed)
                    .then_with(|| entry_route_id.as_str().cmp(gtfs_route_id))
                    .is_lt()
            });
        self.gtfs_route_index[start..]
            .iter()
            .take_while(|((entry_feed, entry_route_id), _)| {
                *entry_feed == feed && entry_route_id.as_str() == gtfs_route_id
            })
            .map(|&(_, route_id)| route_id)
            .collect()
    }

    pub fn routes_by_short_name(&self, short_name: &str) -> Vec<RouteId> {
        let normalized = short_name.trim().to_lowercase();
        let start = self
            .short_name_index
            .partition_point(|(name, _)| name.as_str() < normalized.as_str());
        self.short_name_index[start..]
            .iter()
            .take_while(|(name, _)| name.as_str() == normalized.as_str())
            .map(|&(_, route_id)| route_id)
            .collect()
    }

    pub fn junction_by_osm(&self, osm_node_id: i64) -> Option<JunctionId> {
        self.junction_osm_index
            .binary_search_by_key(&osm_node_id, |&(entry_osm_id, _)| entry_osm_id)
            .ok()
            .map(|index| self.junction_osm_index[index].1)
    }

    /// Concatenates a list of segments' Bezier geometry and smoothly rounds junction-boundary turns.
    pub fn segments_coords(&self, segments: &[SegmentId]) -> Vec<[f64; 2]> {
        let mut output: Vec<[f64; 2]> = Vec::new();
        for &segment_id in segments {
            if let Some(segment) = self.segment(segment_id) {
                let (max_offset, max_leg) = if segment.mode.is_rail_like() {
                    (2.0, 12.0)
                } else {
                    (1.5, 10.0)
                };
                let mut at_seam = !output.is_empty();
                for &point in &segment.bezier_coords {
                    if output.last() == Some(&point) {
                        continue;
                    }
                    if at_seam {
                        append_junction_fillet(&mut output, point, max_offset, max_leg);
                        at_seam = false;
                    } else {
                        output.push(point);
                    }
                }
            }
        }
        output
    }

    pub fn reconstruct_route_coords(&self, id: RouteId) -> Vec<[f64; 2]> {
        self.segments_coords(self.route_segments(id))
    }
}
