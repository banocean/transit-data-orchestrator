use serde::{Deserialize, Serialize};

use crate::{CanonicalStopId, SegmentId};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct BBox2D {
    pub min_lng: f64,
    pub min_lat: f64,
    pub max_lng: f64,
    pub max_lat: f64,
}

impl BBox2D {
    #[inline]
    pub fn from_point(point: [f64; 2]) -> Self {
        Self {
            min_lng: point[0],
            min_lat: point[1],
            max_lng: point[0],
            max_lat: point[1],
        }
    }

    pub fn from_points(points: &[[f64; 2]]) -> Self {
        let mut bbox = Self {
            min_lng: f64::INFINITY,
            min_lat: f64::INFINITY,
            max_lng: f64::NEG_INFINITY,
            max_lat: f64::NEG_INFINITY,
        };
        for &point in points {
            bbox.min_lng = bbox.min_lng.min(point[0]);
            bbox.min_lat = bbox.min_lat.min(point[1]);
            bbox.max_lng = bbox.max_lng.max(point[0]);
            bbox.max_lat = bbox.max_lat.max(point[1]);
        }
        bbox
    }

    #[inline]
    pub fn intersects(&self, other: &Self) -> bool {
        self.min_lng <= other.max_lng
            && self.max_lng >= other.min_lng
            && self.min_lat <= other.max_lat
            && self.max_lat >= other.min_lat
    }

    #[inline]
    pub fn contains_point(&self, point: [f64; 2]) -> bool {
        point[0] >= self.min_lng
            && point[0] <= self.max_lng
            && point[1] >= self.min_lat
            && point[1] <= self.max_lat
    }
}

#[inline]
pub fn dist_m_approx(a: [f64; 2], b: [f64; 2]) -> f64 {
    let lat_rad = (a[1] + b[1]) * 0.5 * std::f64::consts::PI / 180.0;
    let delta_x = (a[0] - b[0]) * 111_320.0 * lat_rad.cos();
    let delta_y = (a[1] - b[1]) * 110_540.0;
    (delta_x * delta_x + delta_y * delta_y).sqrt()
}

/// Douglas-Peucker polyline simplification (tolerance in meters) for low-zoom viewport responses.
pub fn simplify_polyline(points: &[[f64; 2]], tolerance_meters: f64) -> Vec<[f64; 2]> {
    if points.len() <= 2 || tolerance_meters <= 0.0 {
        return points.to_vec();
    }
    let mut keep = vec![false; points.len()];
    keep[0] = true;
    keep[points.len() - 1] = true;

    let mut stack = vec![(0usize, points.len() - 1)];
    while let Some((start, end)) = stack.pop() {
        if end <= start + 1 {
            continue;
        }
        let start_point = points[start];
        let end_point = points[end];
        let mut max_distance = 0.0f64;
        let mut max_index = start;
        for (index, &point) in points.iter().enumerate().take(end).skip(start + 1) {
            let distance = point_to_segment_dist_m(point, start_point, end_point);
            if distance > max_distance {
                max_distance = distance;
                max_index = index;
            }
        }
        if max_distance > tolerance_meters {
            keep[max_index] = true;
            stack.push((start, max_index));
            stack.push((max_index, end));
        }
    }

    points
        .iter()
        .enumerate()
        .filter_map(|(index, &point)| keep[index].then_some(point))
        .collect()
}

fn point_to_segment_dist_m(point: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let cos_lat = ((a[1] + b[1]) * 0.5 * std::f64::consts::PI / 180.0).cos();
    let (a_x, a_y) = (a[0] * cos_lat, a[1]);
    let (b_x, b_y) = (b[0] * cos_lat, b[1]);
    let (point_x, point_y) = (point[0] * cos_lat, point[1]);
    let (delta_x, delta_y) = (b_x - a_x, b_y - a_y);
    let length_squared = delta_x * delta_x + delta_y * delta_y;
    let projection_ratio = if length_squared == 0.0 {
        0.0
    } else {
        (((point_x - a_x) * delta_x + (point_y - a_y) * delta_y) / length_squared)
            .clamp(0.0, 1.0)
    };
    let projected = [
        a[0] + projection_ratio * (b[0] - a[0]),
        a[1] + projection_ratio * (b[1] - a[1]),
    ];
    dist_m_approx(point, projected)
}

/// Flat, zero-dependency, read-only spatial index built during `.finalize()`.
/// Uses a sorted longitude-interval sweep (fast O(log n + k) bbox queries with flat cache-friendly slices).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct SpatialIndex {
    /// Stops sorted by `point[0]` (longitude) for binary-search bbox & radius queries.
    stops_by_lng: Box<[(f64, f64, CanonicalStopId)]>,
    /// Segments sorted by `bbox.min_lng` with prefix `max_lng_so_far` for fast interval pruning.
    segments_by_min_lng: Box<[(BBox2D, f64, SegmentId)]>,
}

impl SpatialIndex {
    pub fn build<'a>(
        stops: impl Iterator<Item = (CanonicalStopId, [f64; 2])>,
        segments: impl Iterator<Item = (SegmentId, &'a [[f64; 2]])>,
    ) -> Self {
        let mut stops_by_lng: Vec<(f64, f64, CanonicalStopId)> = stops
            .map(|(id, point)| (point[0], point[1], id))
            .collect();
        stops_by_lng.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));

        let mut segment_boxes: Vec<(BBox2D, SegmentId)> = segments
            .filter(|(_, points)| !points.is_empty())
            .map(|(id, points)| (BBox2D::from_points(points), id))
            .collect();
        segment_boxes.sort_unstable_by(|a, b| a.0.min_lng.total_cmp(&b.0.min_lng));

        let mut running_max_lng = f64::NEG_INFINITY;
        let segments_by_min_lng: Vec<(BBox2D, f64, SegmentId)> = segment_boxes
            .into_iter()
            .map(|(bbox, id)| {
                running_max_lng = running_max_lng.max(bbox.max_lng);
                (bbox, running_max_lng, id)
            })
            .collect();

        Self {
            stops_by_lng: stops_by_lng.into_boxed_slice(),
            segments_by_min_lng: segments_by_min_lng.into_boxed_slice(),
        }
    }

    pub fn stops_in_bbox(&self, bbox: BBox2D, limit: usize) -> Vec<CanonicalStopId> {
        if limit == 0 {
            return Vec::new();
        }
        let start = self
            .stops_by_lng
            .partition_point(|&(lng, _, _)| lng < bbox.min_lng);
        let mut output = Vec::new();
        for &(lng, lat, id) in &self.stops_by_lng[start..] {
            if lng > bbox.max_lng {
                break;
            }
            if lat >= bbox.min_lat && lat <= bbox.max_lat {
                output.push(id);
                if output.len() >= limit {
                    break;
                }
            }
        }
        output
    }

    pub fn stops_nearby(
        &self,
        lng: f64,
        lat: f64,
        radius_meters: f64,
        limit: usize,
    ) -> Vec<(CanonicalStopId, f64)> {
        let delta_lat = radius_meters / 110_540.0;
        let cos_lat = (lat * std::f64::consts::PI / 180.0)
            .cos()
            .abs()
            .max(0.05);
        let delta_lng = radius_meters / (111_320.0 * cos_lat);
        let start = self
            .stops_by_lng
            .partition_point(|&(stop_lng, _, _)| stop_lng < lng - delta_lng);
        let mut hits = Vec::new();
        for &(stop_lng, stop_lat, id) in &self.stops_by_lng[start..] {
            if stop_lng > lng + delta_lng {
                break;
            }
            if stop_lat < lat - delta_lat || stop_lat > lat + delta_lat {
                continue;
            }
            let distance = dist_m_approx([lng, lat], [stop_lng, stop_lat]);
            if distance <= radius_meters {
                hits.push((id, distance));
            }
        }
        hits.sort_unstable_by(|a, b| a.1.total_cmp(&b.1));
        hits.truncate(limit);
        hits
    }

    pub fn segments_in_bbox(&self, bbox: BBox2D, limit: usize) -> Vec<SegmentId> {
        if limit == 0 {
            return Vec::new();
        }
        // Any segment with min_lng > bbox.max_lng cannot intersect
        let end = self
            .segments_by_min_lng
            .partition_point(|&(segment_bbox, _, _)| segment_bbox.min_lng <= bbox.max_lng);
        let mut output = Vec::new();
        // Walk backwards from `end` and stop early as soon as `running_max_lng < bbox.min_lng`!
        for &(segment_bbox, max_lng_prefix, id) in self.segments_by_min_lng[..end].iter().rev() {
            if max_lng_prefix < bbox.min_lng {
                break;
            }
            if segment_bbox.intersects(&bbox) {
                output.push(id);
                if output.len() >= limit {
                    break;
                }
            }
        }
        output
    }
}
