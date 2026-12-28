use std::collections::HashMap;
use std::hash::BuildHasher;

pub use transit_registry::ShapeGeom;

const METERS_PER_DEG_LNG_EQUATOR: f64 = 111_320.0;
const METERS_PER_DEG_LAT: f64 = 110_540.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BBox {
    pub min_lng: f64,
    pub min_lat: f64,
    pub max_lng: f64,
    pub max_lat: f64,
}

impl BBox {
    pub fn empty() -> Self {
        Self {
            min_lng: f64::INFINITY,
            min_lat: f64::INFINITY,
            max_lng: f64::NEG_INFINITY,
            max_lat: f64::NEG_INFINITY,
        }
    }

    pub fn is_valid(&self) -> bool {
        self.min_lng.is_finite()
            && self.min_lat.is_finite()
            && self.max_lng.is_finite()
            && self.max_lat.is_finite()
            && self.min_lng <= self.max_lng
            && self.min_lat <= self.max_lat
    }

    pub fn include(&mut self, point: [f64; 2]) {
        self.min_lng = self.min_lng.min(point[0]);
        self.min_lat = self.min_lat.min(point[1]);
        self.max_lng = self.max_lng.max(point[0]);
        self.max_lat = self.max_lat.max(point[1]);
    }

    pub fn include_bbox(&mut self, other: BBox) {
        if other.is_valid() {
            self.include([other.min_lng, other.min_lat]);
            self.include([other.max_lng, other.max_lat]);
        }
    }

    pub fn expand(self, degrees: f64) -> Self {
        if !self.is_valid() {
            return self;
        }
        Self {
            min_lng: self.min_lng - degrees,
            min_lat: self.min_lat - degrees,
            max_lng: self.max_lng + degrees,
            max_lat: self.max_lat + degrees,
        }
    }

    #[inline]
    pub fn contains(&self, lng: f64, lat: f64) -> bool {
        lng >= self.min_lng
            && lng <= self.max_lng
            && lat >= self.min_lat
            && lat <= self.max_lat
    }

    pub fn center(&self) -> [f64; 2] {
        if !self.is_valid() {
            return [0.0, 0.0];
        }
        [
            (self.min_lng + self.max_lng) * 0.5,
            (self.min_lat + self.max_lat) * 0.5,
        ]
    }
}

/// Local tangent-plane equirectangular projection in meters centered on a region's latitude.
///
/// Indexing R-Trees in local metric coordinates eliminates the 2x east-west degree distortion
/// at northern latitudes (e.g. Helsinki 60.2 deg N, Oslo 59.9 deg N), guaranteeing that R-Tree
/// nearest-neighbor ordering is true metric distance.
#[derive(Debug, Clone, Copy)]
pub struct LocalProjection {
    origin_lng: f64,
    origin_lat: f64,
    scale_x: f64,
    scale_y: f64,
}

impl LocalProjection {
    pub fn from_center(center: [f64; 2]) -> Self {
        let lat_rad = center[1].to_radians();
        Self {
            origin_lng: center[0],
            origin_lat: center[1],
            scale_x: METERS_PER_DEG_LNG_EQUATOR * lat_rad.cos().max(0.05),
            scale_y: METERS_PER_DEG_LAT,
        }
    }

    pub fn from_bbox(bbox: BBox) -> Self {
        Self::from_center(bbox.center())
    }

    #[inline]
    pub fn project(&self, lng_lat: [f64; 2]) -> [f64; 2] {
        [
            (lng_lat[0] - self.origin_lng) * self.scale_x,
            (lng_lat[1] - self.origin_lat) * self.scale_y,
        ]
    }

    #[inline]
    pub fn unproject(&self, xy_m: [f64; 2]) -> [f64; 2] {
        [
            self.origin_lng + xy_m[0] / self.scale_x,
            self.origin_lat + xy_m[1] / self.scale_y,
        ]
    }

    #[inline]
    pub fn dist_m(&self, a_xy: [f64; 2], b_xy: [f64; 2]) -> f64 {
        let dx = a_xy[0] - b_xy[0];
        let dy = a_xy[1] - b_xy[1];
        (dx * dx + dy * dy).sqrt()
    }

    /// Multiplicative safety factor (`>= 1.0`) for east-west projected search radii at `lat`.
    ///
    /// On wide-latitude extracts (e.g. Norway `58°–71°N`), `scale_x` at the bbox midpoint can
    /// exceed the true east-west scale at the northern edge by ~25%. Scaling projected R-Tree
    /// search windows by this factor guarantees zero false misses while exact `dist_m` filters hits.
    #[inline]
    pub fn search_radius_factor(&self, lat: f64) -> f64 {
        let local_scale_x = METERS_PER_DEG_LNG_EQUATOR * lat.to_radians().cos().max(0.05);
        (self.scale_x / local_scale_x).max(1.0) * 1.02
    }
}

/// Validates that a WGS84 coordinate is finite, in range, and not the common `(0.0, 0.0)` sentinel.
#[inline]
pub fn is_valid_wgs84(lng: f64, lat: f64) -> bool {
    lng.is_finite()
        && lat.is_finite()
        && (-180.0..=180.0).contains(&lng)
        && (-90.0..=90.0).contains(&lat)
        && !(lng.abs() < 1e-6 && lat.abs() < 1e-6)
}

#[inline]
pub fn dist_m(a: [f64; 2], b: [f64; 2]) -> f64 {
    let lat_radians = (a[1] + b[1]) * 0.5 * std::f64::consts::PI / 180.0;
    let delta_x = (a[0] - b[0]) * METERS_PER_DEG_LNG_EQUATOR * lat_radians.cos();
    let delta_y = (a[1] - b[1]) * METERS_PER_DEG_LAT;
    (delta_x * delta_x + delta_y * delta_y).sqrt()
}

#[inline]
pub fn unit_vec_m(a: [f64; 2], b: [f64; 2]) -> Option<[f64; 2]> {
    let lat_radians = (a[1] + b[1]) * 0.5 * std::f64::consts::PI / 180.0;
    let delta_x = (b[0] - a[0]) * METERS_PER_DEG_LNG_EQUATOR * lat_radians.cos();
    let delta_y = (b[1] - a[1]) * METERS_PER_DEG_LAT;
    let length = (delta_x * delta_x + delta_y * delta_y).sqrt();
    if length < 1e-3 {
        None
    } else {
        Some([delta_x / length, delta_y / length])
    }
}

#[inline]
pub fn unit_vec_xy(a: [f64; 2], b: [f64; 2]) -> Option<[f64; 2]> {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let length = (dx * dx + dy * dy).sqrt();
    if length < 1e-3 {
        None
    } else {
        Some([dx / length, dy / length])
    }
}

pub fn project_point_to_segment(
    point: [f64; 2],
    start: [f64; 2],
    end: [f64; 2],
) -> ([f64; 2], f64) {
    let cos_lat = ((start[1] + end[1]) * 0.5 * std::f64::consts::PI / 180.0).cos();
    let (start_x, start_y) = (start[0] * cos_lat, start[1]);
    let (end_x, end_y) = (end[0] * cos_lat, end[1]);
    let (point_x, point_y) = (point[0] * cos_lat, point[1]);
    let (delta_x, delta_y) = (end_x - start_x, end_y - start_y);
    let length_squared = delta_x * delta_x + delta_y * delta_y;
    let factor = if length_squared == 0.0 {
        0.0
    } else {
        (((point_x - start_x) * delta_x + (point_y - start_y) * delta_y) / length_squared)
            .clamp(0.0, 1.0)
    };
    let projected = [
        start[0] + factor * (end[0] - start[0]),
        start[1] + factor * (end[1] - start[1]),
    ];
    (projected, dist_m(point, projected))
}

#[inline]
pub fn project_point_to_segment_xy(
    point: [f64; 2],
    start: [f64; 2],
    end: [f64; 2],
) -> ([f64; 2], f64) {
    let dx = end[0] - start[0];
    let dy = end[1] - start[1];
    let len_sq = dx * dx + dy * dy;
    let factor = if len_sq == 0.0 {
        0.0
    } else {
        (((point[0] - start[0]) * dx + (point[1] - start[1]) * dy) / len_sq).clamp(0.0, 1.0)
    };
    let projected = [start[0] + factor * dx, start[1] + factor * dy];
    let rx = point[0] - projected[0];
    let ry = point[1] - projected[1];
    (projected, (rx * rx + ry * ry).sqrt())
}

pub fn centroid_of(points: &[[f64; 2]]) -> [f64; 2] {
    let (sum_x, sum_y) = points.iter().fold((0.0, 0.0), |accumulator, point| {
        (accumulator.0 + point[0], accumulator.1 + point[1])
    });
    let count = points.len().max(1) as f64;
    [sum_x / count, sum_y / count]
}

pub fn point_in_ring(point: [f64; 2], ring: &[[f64; 2]]) -> bool {
    let mut inside = false;
    let mut prev_index = ring.len().saturating_sub(1);
    for index in 0..ring.len() {
        let (curr_x, curr_y) = (ring[index][0], ring[index][1]);
        let (prev_x, prev_y) = (ring[prev_index][0], ring[prev_index][1]);
        if ((curr_y > point[1]) != (prev_y > point[1]))
            && (point[0]
                < (prev_x - curr_x) * (point[1] - curr_y) / (prev_y - curr_y) + curr_x)
        {
            inside = !inside;
        }
        prev_index = index;
    }
    inside
}

fn min_ring_edge_dist_m(point: [f64; 2], ring: &[[f64; 2]]) -> f64 {
    ring.windows(2)
        .map(|window| project_point_to_segment(point, window[0], window[1]).1)
        .min_by(f64::total_cmp)
        .unwrap_or(f64::INFINITY)
}

/// Returns `0.0` if `point` is inside a polygon (and not inside an inner hole),
/// otherwise the minimum distance (meters) to the polygon boundary / hole edge or linestring.
pub fn point_to_shape_dist_m(point: [f64; 2], geometry: &ShapeGeom) -> f64 {
    match geometry {
        ShapeGeom::Polygon(rings) if !rings.is_empty() => {
            if point_in_ring(point, &rings[0]) {
                // If inside an inner cutout ring, distance is to that hole's boundary.
                for hole in &rings[1..] {
                    if point_in_ring(point, hole) {
                        return min_ring_edge_dist_m(point, hole);
                    }
                }
                return 0.0;
            }
            min_ring_edge_dist_m(point, &rings[0])
        }
        ShapeGeom::LineString(points) if points.len() >= 2 => min_ring_edge_dist_m(point, points),
        ShapeGeom::LineString(points) if !points.is_empty() => dist_m(point, points[0]),
        _ => f64::INFINITY,
    }
}

pub fn shape_bbox(geometry: &ShapeGeom) -> BBox {
    let mut bbox = BBox::empty();
    match geometry {
        ShapeGeom::Polygon(rings) => {
            if let Some(outer) = rings.first() {
                for &pt in outer {
                    bbox.include(pt);
                }
            }
        }
        ShapeGeom::LineString(points) => {
            for &pt in points {
                bbox.include(pt);
            }
        }
    }
    bbox
}

pub fn shape_center(geometry: &ShapeGeom) -> [f64; 2] {
    match geometry {
        ShapeGeom::Polygon(rings) if !rings.is_empty() => {
            let outer = &rings[0];
            let slice = if outer.len() > 1 && outer.first() == outer.last() {
                &outer[..outer.len() - 1]
            } else {
                &outer[..]
            };
            centroid_of(slice)
        }
        ShapeGeom::LineString(points) if points.len() >= 2 => {
            let total: f64 = points
                .windows(2)
                .map(|window| dist_m(window[0], window[1]))
                .sum();
            let half = total * 0.5;
            let mut accumulated = 0.0;
            for window in points.windows(2) {
                let segment = dist_m(window[0], window[1]);
                if accumulated + segment >= half && segment > 1e-6 {
                    let factor = (half - accumulated) / segment;
                    return [
                        window[0][0] + factor * (window[1][0] - window[0][0]),
                        window[0][1] + factor * (window[1][1] - window[0][1]),
                    ];
                }
                accumulated += segment;
            }
            points[points.len() / 2]
        }
        ShapeGeom::LineString(points) if !points.is_empty() => points[0],
        _ => [0.0, 0.0],
    }
}

/// Stitches unordered OSM multipolygon way chains into closed coordinate rings.
pub fn stitch_rings<S: BuildHasher>(
    mut ways: Vec<Vec<i64>>,
    coords: &HashMap<i64, [f64; 2], S>,
) -> Vec<Vec<[f64; 2]>> {
    let mut rings = Vec::new();
    while let Some(mut chain) = ways.pop() {
        if chain.len() < 2 {
            continue;
        }
        loop {
            if chain.first() == chain.last() && chain.len() >= 4 {
                break;
            }
            let end = *chain.last().unwrap();
            let next_index = ways
                .iter()
                .position(|way| way.first() == Some(&end) || way.last() == Some(&end));
            match next_index {
                Some(index) => {
                    let mut segment = ways.swap_remove(index);
                    if segment.last() == Some(&end) {
                        segment.reverse();
                    }
                    chain.extend_from_slice(&segment[1..]);
                }
                None => break,
            }
        }
        if chain.len() < 4 || chain.first() != chain.last() {
            continue;
        }
        // Only emit intact rings where all vertices resolved in `coords`.
        if chain.iter().all(|node_id| coords.contains_key(node_id)) {
            let ring: Vec<[f64; 2]> = chain.iter().map(|node_id| coords[node_id]).collect();
            rings.push(ring);
        }
    }
    rings
}

pub fn subsample_shape(points: &[[f64; 2]], step_m: f64) -> Vec<[f64; 2]> {
    if points.len() <= 2 {
        return points.to_vec();
    }
    let mut output = vec![points[0]];
    let mut accumulated = 0.0;
    for window in points.windows(2) {
        accumulated += dist_m(window[0], window[1]);
        if accumulated >= step_m {
            output.push(window[1]);
            accumulated = 0.0;
        }
    }
    if output.last() != points.last() {
        output.push(*points.last().unwrap());
    }
    output
}

/// Smooths sharp OSM polyline corners using C1-continuous quadratic Bezier arcs,
/// bounded by `offset = (L/2) * sin(theta/2) <= max_offset_m` so curves stay inside streets/tracks.
pub fn smooth_path_bezier_pts(raw: &[[f64; 2]], max_offset_m: f64, max_leg_m: f64) -> Vec<[f64; 2]> {
    if raw.len() < 3 {
        return raw.to_vec();
    }
    let mut points: Vec<[f64; 2]> = Vec::with_capacity(raw.len());
    points.push(raw[0]);
    for &current in &raw[1..raw.len() - 1] {
        if dist_m(*points.last().unwrap(), current) >= 1.5 {
            points.push(current);
        }
    }
    let last = raw[raw.len() - 1];
    if points.last() != Some(&last) {
        points.push(last);
    }
    if points.len() < 3 {
        return points;
    }

    let mut output: Vec<[f64; 2]> = Vec::with_capacity(points.len() * 4);
    output.push(points[0]);

    for index in 1..points.len() - 1 {
        let prev = points[index - 1];
        let curr = points[index];
        let next = points[index + 1];
        let dist_prev = dist_m(prev, curr);
        let dist_next = dist_m(curr, next);
        if dist_prev < 1e-3 || dist_next < 1e-3 {
            continue;
        }

        let cos_lat = (curr[1] * std::f64::consts::PI / 180.0).cos();
        let vec_prev = [(curr[0] - prev[0]) * cos_lat, curr[1] - prev[1]];
        let vec_next = [(next[0] - curr[0]) * cos_lat, next[1] - curr[1]];
        let norm_prev = (vec_prev[0] * vec_prev[0] + vec_prev[1] * vec_prev[1]).sqrt();
        let norm_next = (vec_next[0] * vec_next[0] + vec_next[1] * vec_next[1]).sqrt();
        if norm_prev < 1e-12 || norm_next < 1e-12 {
            output.push(curr);
            continue;
        }
        let cos_theta =
            ((vec_prev[0] * vec_next[0] + vec_prev[1] * vec_next[1]) / (norm_prev * norm_next))
                .clamp(-1.0, 1.0);

        if cos_theta > 0.9994 {
            output.push(curr);
            continue;
        }

        let angle_rad = cos_theta.acos();
        let half_sin = (angle_rad * 0.5).sin().max(1e-4);
        let desired_leg = (2.0 * max_offset_m / half_sin).min(max_leg_m);
        let ratio_prev = (desired_leg / dist_prev).min(0.45);
        let ratio_next = (desired_leg / dist_next).min(0.45);

        let arc_start = [
            curr[0] + (prev[0] - curr[0]) * ratio_prev,
            curr[1] + (prev[1] - curr[1]) * ratio_prev,
        ];
        let arc_end = [
            curr[0] + (next[0] - curr[0]) * ratio_next,
            curr[1] + (next[1] - curr[1]) * ratio_next,
        ];

        let steps = ((angle_rad / (std::f64::consts::PI / 20.0)).ceil() as usize).clamp(6, 16);
        for step in 0..=steps {
            let param = step as f64 / steps as f64;
            let inv_param = 1.0 - param;
            let coord = [
                inv_param * inv_param * arc_start[0]
                    + 2.0 * inv_param * param * curr[0]
                    + param * param * arc_end[0],
                inv_param * inv_param * arc_start[1]
                    + 2.0 * inv_param * param * curr[1]
                    + param * param * arc_end[1],
            ];
            if output.last() != Some(&coord) {
                output.push(coord);
            }
        }
    }

    let end = points[points.len() - 1];
    if output.last() != Some(&end) {
        output.push(end);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_projection_is_metric_at_high_latitude() {
        let helsinki = [24.941, 60.171];
        let proj = LocalProjection::from_center(helsinki);
        let east = [24.941 + 0.002, 60.171];
        let north = [24.941, 60.171 + 0.001];
        let d_east_proj = proj.dist_m(proj.project(helsinki), proj.project(east));
        let d_north_proj = proj.dist_m(proj.project(helsinki), proj.project(north));
        assert!((d_east_proj - dist_m(helsinki, east)).abs() < 0.5);
        assert!((d_north_proj - dist_m(helsinki, north)).abs() < 0.5);
        let roundtrip = proj.unproject(proj.project(east));
        assert!((roundtrip[0] - east[0]).abs() < 1e-10);
        assert!((roundtrip[1] - east[1]).abs() < 1e-10);
    }

    #[test]
    fn polygon_distance_respects_inner_holes() {
        let outer = vec![
            [21.000, 52.000],
            [21.010, 52.000],
            [21.010, 52.010],
            [21.000, 52.010],
            [21.000, 52.000],
        ];
        let hole = vec![
            [21.003, 52.003],
            [21.007, 52.003],
            [21.007, 52.007],
            [21.003, 52.007],
            [21.003, 52.003],
        ];
        let geom = ShapeGeom::Polygon(vec![outer, hole]);
        // Inside outer ring, outside hole -> 0m
        assert_eq!(point_to_shape_dist_m([21.001, 52.001], &geom), 0.0);
        // Inside inner hole -> positive distance to hole boundary
        assert!(point_to_shape_dist_m([21.005, 52.005], &geom) > 50.0);
    }

    #[test]
    fn rejects_sentinel_and_nan_wgs84() {
        assert!(!is_valid_wgs84(0.0, 0.0));
        assert!(!is_valid_wgs84(f64::NAN, 52.0));
        assert!(!is_valid_wgs84(200.0, 52.0));
        assert!(is_valid_wgs84(21.012, 52.231));
    }
}
