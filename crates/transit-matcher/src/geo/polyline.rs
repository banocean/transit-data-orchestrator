use super::primitives::dist_m;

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
