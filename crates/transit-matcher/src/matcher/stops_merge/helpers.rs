use transit_registry::{OsmId, TransitMode};

use super::PendingStop;

/// Surface street modes may share bays/platforms, whereas rail/subway/ferry/aerial stay separate
/// canonical stops from street stops and connect as transfer siblings.
#[inline]
pub(super) fn modes_can_merge(left: TransitMode, right: TransitMode) -> bool {
    if left == right {
        return true;
    }
    let is_street = |mode: TransitMode| {
        matches!(
            mode,
            TransitMode::Tram | TransitMode::Bus | TransitMode::Trolleybus | TransitMode::CableTram
        )
    };
    is_street(left) && is_street(right)
}

/// Deterministic FNV-1a 64-bit hash used to compute rebuild-stable `CanonicalStop::stable_id`.
fn fnv1a_64(parts: &[&[u8]]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for &byte in *part {
            hash ^= byte as u64;
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

pub(super) fn compute_stable_id(
    primary_osm: Option<OsmId>,
    stop_code: Option<&str>,
    point: [f64; 2],
    normalized_name: &str,
    primary_mode: TransitMode,
) -> u64 {
    let code_lower = stop_code.map(|code| code.trim().to_ascii_lowercase());
    let code_bytes = code_lower.as_deref().unwrap_or("").as_bytes();
    if let Some(osm_id) = primary_osm {
        let (tag, id_bytes) = match osm_id {
            OsmId::Node(id) => (b"N".as_slice(), id.to_le_bytes()),
            OsmId::Way(id) => (b"W".as_slice(), id.to_le_bytes()),
            OsmId::Relation(id) => (b"R".as_slice(), id.to_le_bytes()),
        };
        return fnv1a_64(&[b"osm", tag, &id_bytes, code_bytes]);
    }
    let quantized_lng = ((point[0] * 1e5).round() as i64).to_le_bytes();
    let quantized_lat = ((point[1] * 1e5).round() as i64).to_le_bytes();
    fnv1a_64(&[
        b"geo",
        &quantized_lng,
        &quantized_lat,
        normalized_name.as_bytes(),
        primary_mode.as_str().as_bytes(),
        code_bytes,
    ])
}

pub(super) struct UnionFind {
    parent: Vec<usize>,
}

impl UnionFind {
    pub(super) fn new(count: usize) -> Self {
        Self {
            parent: (0..count).collect(),
        }
    }

    pub(super) fn find(&mut self, mut node: usize) -> usize {
        while self.parent[node] != node {
            let parent = self.parent[node];
            self.parent[node] = self.parent[parent];
            node = parent;
        }
        node
    }

    pub(super) fn union(&mut self, left: usize, right: usize) {
        let root_left = self.find(left);
        let root_right = self.find(right);
        if root_left != root_right {
            if root_left < root_right {
                self.parent[root_right] = root_left;
            } else {
                self.parent[root_left] = root_right;
            }
        }
    }
}

pub(super) fn pending_matches_selector(
    stop: &PendingStop,
    selector: &crate::config::StopSelector,
) -> bool {
    selector.matches(
        &stop.resolved.gtfs_stop_id,
        &stop.resolved.raw_name,
        stop.resolved.clean_code.as_deref(),
        stop.resolved.mode,
        stop.resolved.gtfs_point,
    ) || selector.matches(
        &stop.resolved.gtfs_stop_id,
        &stop.resolved.clean_name,
        stop.resolved.clean_code.as_deref(),
        stop.resolved.mode,
        stop.resolved.point,
    )
}

pub(super) fn uniform_grid_step(
    points: impl Iterator<Item = [f64; 2]>,
    radius_m: f64,
) -> (f64, f64) {
    let lat_deg = (radius_m / 110_540.0).max(1e-4);
    let min_cos = points
        .map(|point| point[1].to_radians().cos().abs())
        .fold(1.0_f64, f64::min)
        .max(0.15);
    let lng_deg = (radius_m / (111_320.0 * min_cos)).max(1e-4);
    (lng_deg, lat_deg)
}

#[inline]
pub(super) fn cell_coords(point: [f64; 2], lng_deg: f64, lat_deg: f64) -> (i64, i64) {
    (
        (point[0] / lng_deg).floor() as i64,
        (point[1] / lat_deg).floor() as i64,
    )
}

pub(super) fn ordered_pair(left: usize, right: usize) -> (usize, usize) {
    if left <= right {
        (left, right)
    } else {
        (right, left)
    }
}
