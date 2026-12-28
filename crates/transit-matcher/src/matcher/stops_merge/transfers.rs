use std::collections::HashMap;

use transit_registry::{CanonicalStopId, FeedId, StationId, TransitRegistryBuilder};

use crate::config::CrossFeedRules;
use crate::fast_hash::FastHashMap;
use crate::geo::distance_meters;

use super::PendingStop;
use super::helpers::{cell_coords, pending_matches_selector, uniform_grid_step};

pub(super) struct CanonicalTransferMeta {
    pub stop_id: CanonicalStopId,
    pub point: [f64; 2],
    pub transfer_radius_m: f64,
    pub station_id: Option<StationId>,
    pub group_keys: Vec<String>,
    pub parent_stations: Vec<(FeedId, String)>,
    pub member_indices: Vec<usize>,
}

pub(super) fn link_transfer_hubs(
    pending: &[PendingStop],
    transfer_metas: &[CanonicalTransferMeta],
    cross_feed: &CrossFeedRules,
    builder: &mut TransitRegistryBuilder,
) {
    link_cross_feed_transfers(pending, transfer_metas, cross_feed, builder);
    link_same_station_stops(transfer_metas, builder);
    link_parent_station_stops(transfer_metas, builder);
    link_group_key_stops(transfer_metas, builder);
}

fn link_cross_feed_transfers(
    pending: &[PendingStop],
    transfer_metas: &[CanonicalTransferMeta],
    cross_feed: &CrossFeedRules,
    builder: &mut TransitRegistryBuilder,
) {
    for rule in &cross_feed.link_transfers {
        let left_stops: Vec<CanonicalStopId> = transfer_metas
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
        let right_stops: Vec<CanonicalStopId> = transfer_metas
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
    transfer_metas: &[CanonicalTransferMeta],
    builder: &mut TransitRegistryBuilder,
) {
    let mut by_station: FastHashMap<StationId, Vec<CanonicalStopId>> = FastHashMap::default();
    for meta in transfer_metas {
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
    transfer_metas: &[CanonicalTransferMeta],
    builder: &mut TransitRegistryBuilder,
) {
    let mut by_parent: HashMap<(FeedId, String), Vec<usize>> = HashMap::new();
    for (index, meta) in transfer_metas.iter().enumerate() {
        for parent_station in &meta.parent_stations {
            by_parent
                .entry(parent_station.clone())
                .or_default()
                .push(index);
        }
    }
    for group in by_parent.values() {
        for pos_left in 0..group.len() {
            let left = &transfer_metas[group[pos_left]];
            for &right_index in &group[pos_left + 1..] {
                let right = &transfer_metas[right_index];
                let radius = left.transfer_radius_m.max(right.transfer_radius_m);
                if distance_meters(left.point, right.point) <= radius {
                    builder.stops.connect(left.stop_id, right.stop_id);
                }
            }
        }
    }
}

fn link_group_key_stops(
    transfer_metas: &[CanonicalTransferMeta],
    builder: &mut TransitRegistryBuilder,
) {
    let max_transfer_radius = transfer_metas
        .iter()
        .map(|meta| meta.transfer_radius_m)
        .fold(0.0_f64, f64::max);
    if max_transfer_radius <= 0.0 {
        return;
    }

    let (lng_deg, lat_deg) =
        uniform_grid_step(transfer_metas.iter().map(|meta| meta.point), max_transfer_radius);
    let mut group_grid: HashMap<(String, i64, i64), Vec<usize>> = HashMap::new();
    for (index, meta) in transfer_metas.iter().enumerate() {
        if meta.transfer_radius_m <= 0.0 {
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

    for (index, meta) in transfer_metas.iter().enumerate() {
        if meta.transfer_radius_m <= 0.0 {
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
                        let other = &transfer_metas[other_index];
                        let radius = meta.transfer_radius_m.min(other.transfer_radius_m);
                        if distance_meters(meta.point, other.point) <= radius {
                            builder.stops.connect(meta.stop_id, other.stop_id);
                        }
                    }
                }
            }
        }
    }
}
