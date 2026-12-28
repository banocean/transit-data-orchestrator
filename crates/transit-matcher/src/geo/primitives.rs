use super::{METERS_PER_DEGREE_LAT, METERS_PER_DEGREE_LNG_EQUATOR};

#[inline]
pub fn distance_meters(from: [f64; 2], to: [f64; 2]) -> f64 {
    let mean_lat_radians = ((from[1] + to[1]) * 0.5).to_radians();
    let delta_x = (from[0] - to[0]) * METERS_PER_DEGREE_LNG_EQUATOR * mean_lat_radians.cos();
    let delta_y = (from[1] - to[1]) * METERS_PER_DEGREE_LAT;

    (delta_x * delta_x + delta_y * delta_y).sqrt()
}

#[inline]
pub fn unit_vector_meters(from: [f64; 2], to: [f64; 2]) -> Option<[f64; 2]> {
    let mean_lat_radians = ((from[1] + to[1]) * 0.5).to_radians();
    let delta_x = (to[0] - from[0]) * METERS_PER_DEGREE_LNG_EQUATOR * mean_lat_radians.cos();
    let delta_y = (to[1] - from[1]) * METERS_PER_DEGREE_LAT;
    let length = (delta_x * delta_x + delta_y * delta_y).sqrt();

    if length < 1e-3 {
        None
    } else {
        Some([delta_x / length, delta_y / length])
    }
}

#[inline]
pub fn unit_vector_xy(from: [f64; 2], to: [f64; 2]) -> Option<[f64; 2]> {
    let delta_x = to[0] - from[0];
    let delta_y = to[1] - from[1];
    let length = (delta_x * delta_x + delta_y * delta_y).sqrt();

    if length < 1e-3 {
        None
    } else {
        Some([delta_x / length, delta_y / length])
    }
}

pub fn project_point_to_segment(
    point: [f64; 2],
    start: [f64; 2],
    end: [f64; 2],
) -> ([f64; 2], f64) {
    let lat_cosine = ((start[1] + end[1]) * 0.5).to_radians().cos();

    let start_x = start[0] * lat_cosine;
    let start_y = start[1];
    let end_x = end[0] * lat_cosine;
    let end_y = end[1];
    let point_x = point[0] * lat_cosine;
    let point_y = point[1];

    let delta_x = end_x - start_x;
    let delta_y = end_y - start_y;
    let length_squared = delta_x * delta_x + delta_y * delta_y;

    let factor = if length_squared == 0.0 {
        0.0
    } else {
        let dot_product = (point_x - start_x) * delta_x + (point_y - start_y) * delta_y;
        (dot_product / length_squared).clamp(0.0, 1.0)
    };

    let projected = [
        start[0] + factor * (end[0] - start[0]),
        start[1] + factor * (end[1] - start[1]),
    ];

    (projected, distance_meters(point, projected))
}

#[inline]
pub fn project_point_to_segment_xy(
    point: [f64; 2],
    start: [f64; 2],
    end: [f64; 2],
) -> ([f64; 2], f64) {
    let delta_x = end[0] - start[0];
    let delta_y = end[1] - start[1];
    let length_squared = delta_x * delta_x + delta_y * delta_y;

    let factor = if length_squared == 0.0 {
        0.0
    } else {
        let dot_product = (point[0] - start[0]) * delta_x + (point[1] - start[1]) * delta_y;
        (dot_product / length_squared).clamp(0.0, 1.0)
    };

    let projected = [start[0] + factor * delta_x, start[1] + factor * delta_y];
    let offset_x = point[0] - projected[0];
    let offset_y = point[1] - projected[1];

    (
        projected,
        (offset_x * offset_x + offset_y * offset_y).sqrt(),
    )
}

pub fn centroid_of(points: &[[f64; 2]]) -> [f64; 2] {
    let (sum_x, sum_y) = points.iter().fold((0.0, 0.0), |accumulator, point| {
        (accumulator.0 + point[0], accumulator.1 + point[1])
    });

    let count = points.len().max(1) as f64;
    [sum_x / count, sum_y / count]
}
