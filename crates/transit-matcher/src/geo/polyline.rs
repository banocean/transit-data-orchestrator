use super::primitives::distance_meters;

pub fn subsample_shape(points: &[[f64; 2]], step_meters: f64) -> Vec<[f64; 2]> {
    if points.len() <= 2 {
        return points.to_vec();
    }

    let mut output = vec![points[0]];
    let mut accumulated_meters = 0.0;

    for window in points.windows(2) {
        accumulated_meters += distance_meters(window[0], window[1]);
        if accumulated_meters >= step_meters {
            output.push(window[1]);
            accumulated_meters = 0.0;
        }
    }

    if output.last() != points.last() {
        output.push(*points.last().unwrap());
    }

    output
}

fn deduplicate_close_points(raw_points: &[[f64; 2]], min_spacing_meters: f64) -> Vec<[f64; 2]> {
    let mut filtered = Vec::with_capacity(raw_points.len());
    filtered.push(raw_points[0]);

    for &point in &raw_points[1..raw_points.len() - 1] {
        if distance_meters(*filtered.last().unwrap(), point) >= min_spacing_meters {
            filtered.push(point);
        }
    }

    let last_point = raw_points[raw_points.len() - 1];
    if filtered.last() != Some(&last_point) {
        filtered.push(last_point);
    }

    filtered
}

fn append_quadratic_bezier_arc(
    start: [f64; 2],
    control: [f64; 2],
    end: [f64; 2],
    steps: usize,
    output: &mut Vec<[f64; 2]>,
) {
    for step in 0..=steps {
        let progress = step as f64 / steps as f64;
        let remaining = 1.0 - progress;

        let coordinate = [
            remaining * remaining * start[0]
                + 2.0 * remaining * progress * control[0]
                + progress * progress * end[0],
            remaining * remaining * start[1]
                + 2.0 * remaining * progress * control[1]
                + progress * progress * end[1],
        ];

        if output.last() != Some(&coordinate) {
            output.push(coordinate);
        }
    }
}

/// Smooths sharp OSM polyline corners using C1-continuous quadratic Bezier arcs,
/// bounded by `offset = (L/2) * sin(theta/2) <= max_offset_meters` so curves stay inside
/// streets and tracks.
pub fn smooth_path_bezier_points(
    raw_points: &[[f64; 2]],
    max_offset_meters: f64,
    max_leg_meters: f64,
) -> Vec<[f64; 2]> {
    if raw_points.len() < 3 {
        return raw_points.to_vec();
    }

    let points = deduplicate_close_points(raw_points, 1.5);
    if points.len() < 3 {
        return points;
    }

    let mut output = Vec::with_capacity(points.len() * 4);
    output.push(points[0]);

    for index in 1..points.len() - 1 {
        let previous = points[index - 1];
        let current = points[index];
        let next = points[index + 1];

        let distance_from_previous = distance_meters(previous, current);
        let distance_to_next = distance_meters(current, next);
        if distance_from_previous < 1e-3 || distance_to_next < 1e-3 {
            continue;
        }

        let lat_cosine = current[1].to_radians().cos();
        let incoming_vector = [
            (current[0] - previous[0]) * lat_cosine,
            current[1] - previous[1],
        ];
        let outgoing_vector = [(next[0] - current[0]) * lat_cosine, next[1] - current[1]];

        let incoming_length = (incoming_vector[0] * incoming_vector[0]
            + incoming_vector[1] * incoming_vector[1])
            .sqrt();
        let outgoing_length = (outgoing_vector[0] * outgoing_vector[0]
            + outgoing_vector[1] * outgoing_vector[1])
            .sqrt();

        if incoming_length < 1e-12 || outgoing_length < 1e-12 {
            output.push(current);
            continue;
        }

        let dot_product =
            incoming_vector[0] * outgoing_vector[0] + incoming_vector[1] * outgoing_vector[1];
        let turn_cosine = (dot_product / (incoming_length * outgoing_length)).clamp(-1.0, 1.0);

        if turn_cosine > 0.9994 {
            output.push(current);
            continue;
        }

        let turn_angle_radians = turn_cosine.acos();
        let half_angle_sine = (turn_angle_radians * 0.5).sin().max(1e-4);
        let desired_leg_meters = (2.0 * max_offset_meters / half_angle_sine).min(max_leg_meters);

        let incoming_ratio = (desired_leg_meters / distance_from_previous).min(0.45);
        let outgoing_ratio = (desired_leg_meters / distance_to_next).min(0.45);

        let arc_start = [
            current[0] + (previous[0] - current[0]) * incoming_ratio,
            current[1] + (previous[1] - current[1]) * incoming_ratio,
        ];
        let arc_end = [
            current[0] + (next[0] - current[0]) * outgoing_ratio,
            current[1] + (next[1] - current[1]) * outgoing_ratio,
        ];

        let steps =
            ((turn_angle_radians / (std::f64::consts::PI / 20.0)).ceil() as usize).clamp(6, 16);
        append_quadratic_bezier_arc(arc_start, current, arc_end, steps, &mut output);
    }

    let last_point = points[points.len() - 1];
    if output.last() != Some(&last_point) {
        output.push(last_point);
    }

    output
}
