use std::collections::HashMap;
use std::hash::BuildHasher;

use transit_registry::ShapeGeom;

use super::primitives::{centroid_of, dist_m, project_point_to_segment};
use super::projection::BBox;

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
        let geom = ShapeGeom::Polygon(vec![outer, hole]);
        // Inside outer ring, outside hole -> 0m
        assert_eq!(point_to_shape_dist_m([21.001, 52.001], &geom), 0.0);
        // Inside inner hole -> positive distance to hole boundary
        assert!(point_to_shape_dist_m([21.005, 52.005], &geom) > 50.0);
    }
}
