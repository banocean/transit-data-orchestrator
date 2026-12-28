use std::collections::HashMap;

use transit_registry::{CanonicalStopId, FeedId, StationId, TransitRegistryBuilder};

use crate::config::CrossFeedRules;
use crate::fast_hash::FastHashMap;
use crate::geo::{cell_coords, distance_meters, uniform_grid_step};

use super::PendingStop;
use super::helpers::pending_matches_selector;

/// Per-canonical-stop metadata retained for grouping and linking visually related stops
/// (shared station, shared GTFS `parent_station`, or shared stop-group key).
pub(super) struct CanonicalStopGroupMeta {
    pub stop_id: CanonicalStopId,
    pub point: [f64; 2],
    pub related_stop_radius_m: f64,
    pub station_id: Option<StationId>,
    pub group_keys: Vec<String>,
    pub parent_stations: Vec<(FeedId, String)>,
    pub member_indices: Vec<usize>,
}

pub(super) fn link_related_stops(
    pending: &[PendingStop],
    stop_groups: &[CanonicalStopGroupMeta],
    cross_feed: &CrossFeedRules,
    builder: &mut TransitRegistryBuilder,
) {
    link_cross_feed_related_stops(pending, stop_groups, cross_feed, builder);
    link_same_station_stops(stop_groups, builder);
    link_parent_station_stops(stop_groups, builder);
    link_group_key_stops(stop_groups, builder);
}

fn link_cross_feed_related_stops(
    pending: &[PendingStop],
    stop_groups: &[CanonicalStopGroupMeta],
    cross_feed: &CrossFeedRules,
    builder: &mut TransitRegistryBuilder,
) {
    for rule in &cross_feed.link_related_stops {
        let left_stops: Vec<CanonicalStopId> = stop_groups
            .iter()
            .filter(|meta| {
                meta.member_indices.iter().any(|&index| {
                    let stop = &pending[index];
                    stop.feed_name == rule.rule.left.feed_id
                        && pending_matches_selector(stop, &rule.rule.left.selector)
                })
            })
            .map(|meta| meta.stop_id)
            .collect();
        let right_stops: Vec<CanonicalStopId> = stop_groups
            .iter()
            .filter(|meta| {
                meta.member_indices.iter().any(|&index| {
                    let stop = &pending[index];
                    stop.feed_name == rule.rule.right.feed_id
                        && pending_matches_selector(stop, &rule.rule.right.selector)
                })
            })
            .map(|meta| meta.stop_id)
            .collect();
        if !left_stops.is_empty() && !right_stops.is_empty() {
            rule.record_hit();
            for &left in &left_stops {
                for &right in &right_stops {
                    builder.stops.connect(left, right);
                }
            }
        }
    }
}

fn link_same_station_stops(
    stop_groups: &[CanonicalStopGroupMeta],
    builder: &mut TransitRegistryBuilder,
) {
    let mut by_station: FastHashMap<StationId, Vec<CanonicalStopId>> = FastHashMap::default();
    for meta in stop_groups {
        if let Some(station_id) = meta.station_id {
            by_station.entry(station_id).or_default().push(meta.stop_id);
        }
    }
    for group in by_station.values() {
        for index in 0..group.len() {
            for &other in &group[index + 1..] {
                builder.stops.connect(group[index], other);
            }
        }
    }
}

fn link_parent_station_stops(
    stop_groups: &[CanonicalStopGroupMeta],
    builder: &mut TransitRegistryBuilder,
) {
    let mut by_parent: HashMap<(FeedId, String), Vec<usize>> = HashMap::new();
    for (index, meta) in stop_groups.iter().enumerate() {
        for parent_station in &meta.parent_stations {
            by_parent
                .entry(parent_station.clone())
                .or_default()
                .push(index);
        }
    }
    for group in by_parent.values() {
        for pos_left in 0..group.len() {
            let left = &stop_groups[group[pos_left]];
            for &right_index in &group[pos_left + 1..] {
                let right = &stop_groups[right_index];
                let radius = left.related_stop_radius_m.max(right.related_stop_radius_m);
                if distance_meters(left.point, right.point) <= radius {
                    builder.stops.connect(left.stop_id, right.stop_id);
                }
            }
        }
    }
}

fn link_group_key_stops(
    stop_groups: &[CanonicalStopGroupMeta],
    builder: &mut TransitRegistryBuilder,
) {
    let max_radius = stop_groups
        .iter()
        .map(|meta| meta.related_stop_radius_m)
        .fold(0.0_f64, f64::max);
    if max_radius <= 0.0 {
        return;
    }

    let (lng_deg, lat_deg) =
        uniform_grid_step(stop_groups.iter().map(|meta| meta.point), max_radius);
    let mut group_grid: HashMap<(String, i64, i64), Vec<usize>> = HashMap::new();
    for (index, meta) in stop_groups.iter().enumerate() {
        if meta.related_stop_radius_m <= 0.0 {
            continue;
        }
        let (cell_x, cell_y) = cell_coords(meta.point, lng_deg, lat_deg);
        for key in &meta.group_keys {
            group_grid
                .entry((key.clone(), cell_x, cell_y))
                .or_default()
                .push(index);
        }
    }

    for (index, meta) in stop_groups.iter().enumerate() {
        if meta.related_stop_radius_m <= 0.0 {
            continue;
        }
        let (cell_x, cell_y) = cell_coords(meta.point, lng_deg, lat_deg);
        for key in &meta.group_keys {
            for dx in -1..=1 {
                for dy in -1..=1 {
                    let Some(bucket) = group_grid.get(&(key.clone(), cell_x + dx, cell_y + dy))
                    else {
                        continue;
                    };
                    for &other_index in bucket {
                        if other_index <= index {
                            continue;
                        }
                        let other = &stop_groups[other_index];
                        let radius = meta.related_stop_radius_m.min(other.related_stop_radius_m);
                        if distance_meters(meta.point, other.point) <= radius {
                            builder.stops.connect(meta.stop_id, other.stop_id);
                        }
                    }
                }
            }
        }
    }
}
