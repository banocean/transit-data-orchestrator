use serde::{Deserialize, Serialize};

use crate::{CanonicalStopId, Csr, FeedId, JunctionId, RouteId, SegmentId};

use super::{GtfsRouteRef, JunctionNode, RouteRecord, TrackSegment};

/// Phase 2 (Finalized / Immutable) route graph backed by flat slices and CSR arrays.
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
    let dx = (a[0] - b[0]) * 111_320.0 * lat_rad.cos();
    let dy = (a[1] - b[1]) * 110_540.0;
    (dx * dx + dy * dy).sqrt()
}

/// Rounds a sharp corner right at a junction seam (`prev -> junction -> next`) using a
/// sagitta-bounded quadratic Bezier fillet so 3+/4-way intersection turns are also smooth.
fn append_junction_fillet(
    out: &mut Vec<[f64; 2]>,
    next_pt: [f64; 2],
    max_offset_m: f64,
    max_leg_m: f64,
) {
    if out.len() < 2 {
        if out.last() != Some(&next_pt) {
            out.push(next_pt);
        }
        return;
    }
    let p1 = *out.last().unwrap();
    let p0 = out[out.len() - 2];
    let p2 = next_pt;

    let d1 = approx_dist_m(p0, p1);
    let d2 = approx_dist_m(p1, p2);
    if d1 < 1.5 || d2 < 1.5 {
        if out.last() != Some(&p2) {
            out.push(p2);
        }
        return;
    }

    let cos_lat = (p1[1] * std::f64::consts::PI / 180.0).cos();
    let v1 = [(p1[0] - p0[0]) * cos_lat, p1[1] - p0[1]];
    let v2 = [(p2[0] - p1[0]) * cos_lat, p2[1] - p1[1]];
    let n1 = (v1[0] * v1[0] + v1[1] * v1[1]).sqrt();
    let n2 = (v2[0] * v2[0] + v2[1] * v2[1]).sqrt();
    if n1 < 1e-12 || n2 < 1e-12 {
        out.push(p2);
        return;
    }
    let cos_theta = ((v1[0] * v2[0] + v1[1] * v2[1]) / (n1 * n2)).clamp(-1.0, 1.0);
    if cos_theta > 0.996 {
        out.push(p2);
        return;
    }

    let angle_rad = cos_theta.acos();
    let half_sin = (angle_rad * 0.5).sin().max(1e-4);
    let desired_leg = (2.0 * max_offset_m / half_sin).min(max_leg_m);
    let t1 = (desired_leg / d1).min(0.45);
    let t2 = (desired_leg / d2).min(0.45);

    let a = [p1[0] + (p0[0] - p1[0]) * t1, p1[1] + (p0[1] - p1[1]) * t1];
    let b = [p1[0] + (p2[0] - p1[0]) * t2, p1[1] + (p2[1] - p1[1]) * t2];

    out.pop();
    let steps = ((angle_rad / (std::f64::consts::PI / 20.0)).ceil() as usize).clamp(6, 16);
    for s in 0..=steps {
        let t = s as f64 / steps as f64;
        let u = 1.0 - t;
        let coord = [
            u * u * a[0] + 2.0 * u * t * p1[0] + t * t * b[0],
            u * u * a[1] + 2.0 * u * t * p1[1] + t * t * b[1],
        ];
        if out.last() != Some(&coord) {
            out.push(coord);
        }
    }
    if out.last() != Some(&p2) {
        out.push(p2);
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
        let start = self.gtfs_route_index.partition_point(|((f, r), _)| {
            f.cmp(&feed)
                .then_with(|| r.as_str().cmp(gtfs_route_id))
                .is_lt()
        });
        self.gtfs_route_index[start..]
            .iter()
            .take_while(|((f, r), _)| *f == feed && r.as_str() == gtfs_route_id)
            .map(|&(_, rid)| rid)
            .collect()
    }

    pub fn routes_by_short_name(&self, short_name: &str) -> Vec<RouteId> {
        let norm = short_name.trim().to_lowercase();
        let start = self
            .short_name_index
            .partition_point(|(n, _)| n.as_str() < norm.as_str());
        self.short_name_index[start..]
            .iter()
            .take_while(|(n, _)| n.as_str() == norm.as_str())
            .map(|&(_, rid)| rid)
            .collect()
    }

    pub fn junction_by_osm(&self, osm_node_id: i64) -> Option<JunctionId> {
        self.junction_osm_index
            .binary_search_by_key(&osm_node_id, |&(o, _)| o)
            .ok()
            .map(|i| self.junction_osm_index[i].1)
    }

    /// Concatenates a list of segments' Bezier geometry and smoothly rounds junction-boundary turns.
    pub fn segments_coords(&self, segs: &[SegmentId]) -> Vec<[f64; 2]> {
        let mut out: Vec<[f64; 2]> = Vec::new();
        for &sid in segs {
            if let Some(seg) = self.segment(sid) {
                let (max_off, max_leg) = if seg.mode.is_rail_like() {
                    (2.0, 12.0)
                } else {
                    (1.5, 10.0)
                };
                let mut at_seam = !out.is_empty();
                for &pt in &seg.bezier_coords {
                    if out.last() == Some(&pt) {
                        continue;
                    }
                    if at_seam {
                        append_junction_fillet(&mut out, pt, max_off, max_leg);
                        at_seam = false;
                    } else {
                        out.push(pt);
                    }
                }
            }
        }
        out
    }

    pub fn reconstruct_route_coords(&self, id: RouteId) -> Vec<[f64; 2]> {
        self.segments_coords(self.route_segments(id))
    }
}
