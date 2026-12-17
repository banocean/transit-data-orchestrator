use serde::{Deserialize, Serialize};

use crate::{CanonicalStopId, SegmentId};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct BBox2D {
    pub min_lon: f64,
    pub min_lat: f64,
    pub max_lon: f64,
    pub max_lat: f64,
}

impl BBox2D {
    #[inline]
    pub fn from_point(pt: [f64; 2]) -> Self {
        Self {
            min_lon: pt[0],
            min_lat: pt[1],
            max_lon: pt[0],
            max_lat: pt[1],
        }
    }

    pub fn from_points(pts: &[[f64; 2]]) -> Self {
        let mut b = Self {
            min_lon: f64::INFINITY,
            min_lat: f64::INFINITY,
            max_lon: f64::NEG_INFINITY,
            max_lat: f64::NEG_INFINITY,
        };
        for &p in pts {
            b.min_lon = b.min_lon.min(p[0]);
            b.min_lat = b.min_lat.min(p[1]);
            b.max_lon = b.max_lon.max(p[0]);
            b.max_lat = b.max_lat.max(p[1]);
        }
        b
    }

    #[inline]
    pub fn intersects(&self, other: &Self) -> bool {
        self.min_lon <= other.max_lon
            && self.max_lon >= other.min_lon
            && self.min_lat <= other.max_lat
            && self.max_lat >= other.min_lat
    }

    #[inline]
    pub fn contains_point(&self, pt: [f64; 2]) -> bool {
        pt[0] >= self.min_lon
            && pt[0] <= self.max_lon
            && pt[1] >= self.min_lat
            && pt[1] <= self.max_lat
    }
}

#[inline]
pub fn dist_m_approx(a: [f64; 2], b: [f64; 2]) -> f64 {
    let lat_rad = (a[1] + b[1]) * 0.5 * std::f64::consts::PI / 180.0;
    let dx = (a[0] - b[0]) * 111_320.0 * lat_rad.cos();
    let dy = (a[1] - b[1]) * 110_540.0;
    (dx * dx + dy * dy).sqrt()
}

/// Douglas-Peucker polyline simplification (tolerance in meters) for low-zoom viewport responses.
pub fn simplify_polyline(pts: &[[f64; 2]], tolerance_m: f64) -> Vec<[f64; 2]> {
    if pts.len() <= 2 || tolerance_m <= 0.0 {
        return pts.to_vec();
    }
    let mut keep = vec![false; pts.len()];
    keep[0] = true;
    keep[pts.len() - 1] = true;

    let mut stack = vec![(0usize, pts.len() - 1)];
    while let Some((start, end)) = stack.pop() {
        if end <= start + 1 {
            continue;
        }
        let a = pts[start];
        let b = pts[end];
        let mut max_d = 0.0f64;
        let mut max_i = start;
        for (i, &p) in pts.iter().enumerate().take(end).skip(start + 1) {
            let d = point_to_seg_dist_m(p, a, b);
            if d > max_d {
                max_d = d;
                max_i = i;
            }
        }
        if max_d > tolerance_m {
            keep[max_i] = true;
            stack.push((start, max_i));
            stack.push((max_i, end));
        }
    }

    pts.iter()
        .enumerate()
        .filter_map(|(i, &p)| keep[i].then_some(p))
        .collect()
}

fn point_to_seg_dist_m(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let cos_lat = ((a[1] + b[1]) * 0.5 * std::f64::consts::PI / 180.0).cos();
    let (ax, ay) = (a[0] * cos_lat, a[1]);
    let (bx, by) = (b[0] * cos_lat, b[1]);
    let (px, py) = (p[0] * cos_lat, p[1]);
    let (dx, dy) = (bx - ax, by - ay);
    let len2 = dx * dx + dy * dy;
    let t = if len2 == 0.0 {
        0.0
    } else {
        (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0)
    };
    let proj = [a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1])];
    dist_m_approx(p, proj)
}

/// Flat, zero-dependency, read-only spatial index built during `.finalize()`.
/// Uses a sorted longitude-interval sweep (fast O(log n + k) bbox queries with flat cache-friendly slices).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct SpatialIndex {
    /// Stops sorted by `pt[0]` (longitude) for binary-search bbox & radius queries.
    stops_by_lon: Box<[(f64, f64, CanonicalStopId)]>,
    /// Segments sorted by `bbox.min_lon` with prefix `max_lon_so_far` for fast interval pruning.
    segments_by_min_lon: Box<[(BBox2D, f64, SegmentId)]>,
}

impl SpatialIndex {
    pub fn build<'a>(
        stops: impl Iterator<Item = (CanonicalStopId, [f64; 2])>,
        segments: impl Iterator<Item = (SegmentId, &'a [[f64; 2]])>,
    ) -> Self {
        let mut stops_by_lon: Vec<(f64, f64, CanonicalStopId)> = stops
            .map(|(id, pt)| (pt[0], pt[1], id))
            .collect();
        stops_by_lon.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));

        let mut seg_boxes: Vec<(BBox2D, SegmentId)> = segments
            .filter(|(_, pts)| !pts.is_empty())
            .map(|(id, pts)| (BBox2D::from_points(pts), id))
            .collect();
        seg_boxes.sort_unstable_by(|a, b| a.0.min_lon.total_cmp(&b.0.min_lon));

        let mut running_max_lon = f64::NEG_INFINITY;
        let segments_by_min_lon: Vec<(BBox2D, f64, SegmentId)> = seg_boxes
            .into_iter()
            .map(|(bb, id)| {
                running_max_lon = running_max_lon.max(bb.max_lon);
                (bb, running_max_lon, id)
            })
            .collect();

        Self {
            stops_by_lon: stops_by_lon.into_boxed_slice(),
            segments_by_min_lon: segments_by_min_lon.into_boxed_slice(),
        }
    }

    pub fn stops_in_bbox(&self, bbox: BBox2D, limit: usize) -> Vec<CanonicalStopId> {
        let start = self
            .stops_by_lon
            .partition_point(|&(lon, _, _)| lon < bbox.min_lon);
        let mut out = Vec::new();
        for &(lon, lat, id) in &self.stops_by_lon[start..] {
            if lon > bbox.max_lon {
                break;
            }
            if lat >= bbox.min_lat && lat <= bbox.max_lat {
                out.push(id);
                if out.len() >= limit {
                    break;
                }
            }
        }
        out
    }

    pub fn stops_nearby(
        &self,
        lon: f64,
        lat: f64,
        radius_m: f64,
        limit: usize,
    ) -> Vec<(CanonicalStopId, f64)> {
        let dlat = radius_m / 110_540.0;
        let cos_lat = (lat * std::f64::consts::PI / 180.0).cos().abs().max(0.05);
        let dlon = radius_m / (111_320.0 * cos_lat);
        let start = self
            .stops_by_lon
            .partition_point(|&(slon, _, _)| slon < lon - dlon);
        let mut hits = Vec::new();
        for &(slon, slat, id) in &self.stops_by_lon[start..] {
            if slon > lon + dlon {
                break;
            }
            if slat < lat - dlat || slat > lat + dlat {
                continue;
            }
            let d = dist_m_approx([lon, lat], [slon, slat]);
            if d <= radius_m {
                hits.push((id, d));
            }
        }
        hits.sort_unstable_by(|a, b| a.1.total_cmp(&b.1));
        hits.truncate(limit);
        hits
    }

    pub fn segments_in_bbox(&self, bbox: BBox2D, limit: usize) -> Vec<SegmentId> {
        // Any segment with min_lon > bbox.max_lon cannot intersect
        let end = self
            .segments_by_min_lon
            .partition_point(|&(bb, _, _)| bb.min_lon <= bbox.max_lon);
        let mut out = Vec::new();
        // Walk backwards from `end` and stop early as soon as `running_max_lon < bbox.min_lon`!
        for &(bb, max_lon_prefix, id) in self.segments_by_min_lon[..end].iter().rev() {
            if max_lon_prefix < bbox.min_lon {
                break;
            }
            if bb.intersects(&bbox) {
                out.push(id);
                if out.len() >= limit {
                    break;
                }
            }
        }
        out
    }
}
