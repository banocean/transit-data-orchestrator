use super::{METERS_PER_DEG_LAT, METERS_PER_DEG_LNG_EQUATOR};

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
