use std::collections::HashMap;
use std::hash::BuildHasher;

use transit_registry::ShapeGeom;

use super::primitives::{centroid_of, distance_meters, project_point_to_segment};
use super::projection::BoundingBox;

pub fn point_in_ring(point: [f64; 2], ring: &[[f64; 2]]) -> bool {
    let mut inside = false;
    let mut previous_index = ring.len().saturating_sub(1);

    for index in 0..ring.len() {
        let current_x = ring[index][0];
        let current_y = ring[index][1];
        let previous_x = ring[previous_index][0];
        let previous_y = ring[previous_index][1];

        let crosses_lat = (current_y > point[1]) != (previous_y > point[1]);
        if crosses_lat {
            let intersection_x = (previous_x - current_x) * (point[1] - current_y)
                / (previous_y - current_y)
                + current_x;
            if point[0] < intersection_x {
                inside = !inside;
            }
        }

        previous_index = index;
    }

    inside
}

fn min_ring_edge_distance_meters(point: [f64; 2], ring: &[[f64; 2]]) -> f64 {
    ring.windows(2)
        .map(|window| project_point_to_segment(point, window[0], window[1]).1)
        .min_by(f64::total_cmp)
        .unwrap_or(f64::INFINITY)
}

/// Returns `0.0` if `point` is inside a polygon (and not inside an inner hole),
/// otherwise the minimum distance (meters) to the polygon boundary / hole edge or linestring.
pub fn point_to_shape_distance_meters(point: [f64; 2], geometry: &ShapeGeom) -> f64 {
    match geometry {
        ShapeGeom::Polygon(rings) if !rings.is_empty() => {
            if point_in_ring(point, &rings[0]) {
                // If inside an inner cutout ring, distance is to that hole's boundary.
                for hole in &rings[1..] {
                    if point_in_ring(point, hole) {
                        return min_ring_edge_distance_meters(point, hole);
                    }
                }

                return 0.0;
            }

            min_ring_edge_distance_meters(point, &rings[0])
        }
        ShapeGeom::LineString(points) if points.len() >= 2 => {
            min_ring_edge_distance_meters(point, points)
        }
        ShapeGeom::LineString(points) if !points.is_empty() => distance_meters(point, points[0]),
        _ => f64::INFINITY,
    }
}

pub fn shape_bounding_box(geometry: &ShapeGeom) -> BoundingBox {
    let mut bounding_box = BoundingBox::empty();

    match geometry {
        ShapeGeom::Polygon(rings) => {
            if let Some(outer_ring) = rings.first() {
                for &point in outer_ring {
                    bounding_box.include(point);
                }
            }
        }
        ShapeGeom::LineString(points) => {
            for &point in points {
                bounding_box.include(point);
            }
        }
    }

    bounding_box
}

fn linestring_midpoint(points: &[[f64; 2]]) -> [f64; 2] {
    let total_length_meters: f64 = points
        .windows(2)
        .map(|window| distance_meters(window[0], window[1]))
        .sum();
    let half_length_meters = total_length_meters * 0.5;
    let mut accumulated_meters = 0.0;

    for window in points.windows(2) {
        let segment_length_meters = distance_meters(window[0], window[1]);
        if accumulated_meters + segment_length_meters >= half_length_meters
            && segment_length_meters > 1e-6
        {
            let interpolation_factor =
                (half_length_meters - accumulated_meters) / segment_length_meters;

            return [
                window[0][0] + interpolation_factor * (window[1][0] - window[0][0]),
                window[0][1] + interpolation_factor * (window[1][1] - window[0][1]),
            ];
        }

        accumulated_meters += segment_length_meters;
    }

    points[points.len() / 2]
}

pub fn shape_center(geometry: &ShapeGeom) -> [f64; 2] {
    match geometry {
        ShapeGeom::Polygon(rings) if !rings.is_empty() => {
            let outer_ring = &rings[0];
            let unique_vertices = if outer_ring.len() > 1 && outer_ring.first() == outer_ring.last()
            {
                &outer_ring[..outer_ring.len() - 1]
            } else {
                &outer_ring[..]
            };

            centroid_of(unique_vertices)
        }
        ShapeGeom::LineString(points) if points.len() >= 2 => linestring_midpoint(points),
        ShapeGeom::LineString(points) if !points.is_empty() => points[0],
        _ => [0.0, 0.0],
    }
}

/// Stitches unordered OSM multipolygon way chains into closed coordinate rings.
pub fn stitch_rings<S: BuildHasher>(
    mut ways: Vec<Vec<i64>>,
    node_coordinates: &HashMap<i64, [f64; 2], S>,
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

            let end_node_id = *chain.last().unwrap();
            let matching_way_index = ways.iter().position(|way| {
                way.first() == Some(&end_node_id) || way.last() == Some(&end_node_id)
            });

            match matching_way_index {
                Some(index) => {
                    let mut segment = ways.swap_remove(index);
                    if segment.last() == Some(&end_node_id) {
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

        // Only emit intact rings where all vertices resolved in `node_coordinates`.
        if chain
            .iter()
            .all(|node_id| node_coordinates.contains_key(node_id))
        {
            let ring: Vec<[f64; 2]> = chain
                .iter()
                .map(|node_id| node_coordinates[node_id])
                .collect();
            rings.push(ring);
        }
    }

    rings
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let geometry = ShapeGeom::Polygon(vec![outer, hole]);

        // Inside outer ring, outside hole -> 0m
        assert_eq!(
            point_to_shape_distance_meters([21.001, 52.001], &geometry),
            0.0
        );

        // Inside inner hole -> positive distance to hole boundary
        assert!(point_to_shape_distance_meters([21.005, 52.005], &geometry) > 50.0);
    }
}
