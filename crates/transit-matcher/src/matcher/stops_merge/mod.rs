mod helpers;
mod related_stops;

use std::collections::HashMap;

use transit_registry::platforms::PlatformModes;
use transit_registry::stops::{CanonicalStop, GtfsStopRef, StopPlacement};
use transit_registry::{
    CanonicalStopId, FeedId, OsmId, PlatformId, StationId, TransitMode, TransitRegistryBuilder,
};

use crate::config::names::codes_conflict;
use crate::config::overrides::{StopPairRule, TrackedRule};
use crate::config::{CrossFeedRules, NamePolicy, PlatformLinkStrategy, StopMergeConfig};
use crate::fast_hash::{FastHashMap, FastHashSet};
use crate::geo::{cell_coords, distance_meters, uniform_grid_step};

use super::stops_resolve::ResolvedStop;
use helpers::{UnionFind, compute_stable_id, ordered_pair, pending_matches_selector};
use related_stops::{CanonicalStopGroupMeta, link_related_stops};

/// Per-feed merge metadata retained across regions so `finish()` consolidates deterministically.
#[derive(Debug, Clone)]
pub struct PendingStop {
    pub feed_id: FeedId,
    pub feed_name: String,
    pub feed_priority: u8,
    pub names: NamePolicy,
    pub merge_cfg: StopMergeConfig,
    pub platform_linking: PlatformLinkStrategy,
    pub compatible_platform_modes: PlatformModes,
    pub platform_id: Option<PlatformId>,
    pub station_id: Option<StationId>,
    pub resolved: ResolvedStop,
}

#[derive(Debug, Clone)]
pub struct FeedMergeRules {
    pub feed_id: FeedId,
    pub forbid_stop_merges: Vec<TrackedRule<StopPairRule>>,
    pub force_stop_merges: Vec<TrackedRule<StopPairRule>>,
}

#[inline]
pub fn placement_rank(placement: StopPlacement) -> u8 {
    match placement {
        StopPlacement::OsmStationExact => 0,
        StopPlacement::OsmPlatformCenter => 1,
        StopPlacement::OsmStopNode => 2,
        StopPlacement::OsmWaySnap => 3,
        StopPlacement::GtfsOriginal => 4,
    }
}

fn can_auto_merge_modes_and_pins(left: &PendingStop, right: &PendingStop) -> bool {
    left.merge_cfg
        .modes_can_merge(left.resolved.mode, right.resolved.mode)
        && right
            .merge_cfg
            .modes_can_merge(left.resolved.mode, right.resolved.mode)
        && left.resolved.pin_single_platform == right.resolved.pin_single_platform
}

fn try_union(
    union_find: &mut UnionFind,
    component_codes: &mut [Option<String>],
    forbidden_pairs: &[(usize, usize)],
    left_index: usize,
    right_index: usize,
    allow_code_diff: bool,
) {
    let root_left = union_find.find(left_index);
    let root_right = union_find.find(right_index);
    if root_left == root_right {
        return;
    }
    if !forbidden_pairs.is_empty() {
        for &(forbidden_left, forbidden_right) in forbidden_pairs {
            let root_forbidden_left = union_find.find(forbidden_left);
            let root_forbidden_right = union_find.find(forbidden_right);
            if (root_forbidden_left == root_left && root_forbidden_right == root_right)
                || (root_forbidden_left == root_right && root_forbidden_right == root_left)
            {
                return;
            }
        }
    }
    if !allow_code_diff
        && codes_conflict(
            component_codes[root_left].as_deref(),
            component_codes[root_right].as_deref(),
        )
    {
        return;
    }
    let merged_code = if allow_code_diff
        && codes_conflict(
            component_codes[root_left].as_deref(),
            component_codes[root_right].as_deref(),
        )
    {
        None
    } else {
        component_codes[root_left]
            .clone()
            .or_else(|| component_codes[root_right].clone())
    };
    union_find.union(root_left, root_right);
    let root = union_find.find(root_left);
    component_codes[root] = merged_code;
}

fn collect_forbidden_pairs(
    pending: &[PendingStop],
    feed_merge_rules: &[FeedMergeRules],
    cross_feed: &CrossFeedRules,
) -> Vec<(usize, usize)> {
    let mut forbidden_set: FastHashSet<(usize, usize)> = FastHashSet::default();

    for rules in feed_merge_rules {
        for rule in &rules.forbid_stop_merges {
            let lefts: Vec<usize> = pending
                .iter()
                .enumerate()
                .filter(|(_, stop)| {
                    stop.feed_id == rules.feed_id && pending_matches_selector(stop, &rule.rule.left)
                })
                .map(|(index, _)| index)
                .collect();
            let rights: Vec<usize> = pending
                .iter()
                .enumerate()
                .filter(|(_, stop)| {
                    stop.feed_id == rules.feed_id
                        && pending_matches_selector(stop, &rule.rule.right)
                })
                .map(|(index, _)| index)
                .collect();
            if !lefts.is_empty() && !rights.is_empty() {
                rule.record_hit();
                for &left in &lefts {
                    for &right in &rights {
                        if left != right {
                            forbidden_set.insert(ordered_pair(left, right));
                        }
                    }
                }
            }
        }
    }

    for rule in &cross_feed.forbid_stop_merges {
        let lefts: Vec<usize> = pending
            .iter()
            .enumerate()
            .filter(|(_, stop)| {
                stop.feed_name == rule.rule.left.feed_id
                    && pending_matches_selector(stop, &rule.rule.left.selector)
            })
            .map(|(index, _)| index)
            .collect();
        let rights: Vec<usize> = pending
            .iter()
            .enumerate()
            .filter(|(_, stop)| {
                stop.feed_name == rule.rule.right.feed_id
                    && pending_matches_selector(stop, &rule.rule.right.selector)
            })
            .map(|(index, _)| index)
            .collect();
        if !lefts.is_empty() && !rights.is_empty() {
            rule.record_hit();
            for &left in &lefts {
                for &right in &rights {
                    if left != right {
                        forbidden_set.insert(ordered_pair(left, right));
                    }
                }
            }
        }
    }

    forbidden_set.into_iter().collect()
}

fn apply_forced_merges(
    pending: &[PendingStop],
    feed_merge_rules: &[FeedMergeRules],
    cross_feed: &CrossFeedRules,
    forbidden_pairs: &[(usize, usize)],
    union_find: &mut UnionFind,
    component_codes: &mut [Option<String>],
) {
    for rules in feed_merge_rules {
        for rule in &rules.force_stop_merges {
            let lefts: Vec<usize> = pending
                .iter()
                .enumerate()
                .filter(|(_, stop)| {
                    stop.feed_id == rules.feed_id && pending_matches_selector(stop, &rule.rule.left)
                })
                .map(|(index, _)| index)
                .collect();
            let rights: Vec<usize> = pending
                .iter()
                .enumerate()
                .filter(|(_, stop)| {
                    stop.feed_id == rules.feed_id
                        && pending_matches_selector(stop, &rule.rule.right)
                })
                .map(|(index, _)| index)
                .collect();
            if !lefts.is_empty() && !rights.is_empty() {
                rule.record_hit();
                for &left in &lefts {
                    for &right in &rights {
                        try_union(union_find, component_codes, forbidden_pairs, left, right, true);
                    }
                }
            }
        }
    }

    for rule in &cross_feed.force_stop_merges {
        let lefts: Vec<usize> = pending
            .iter()
            .enumerate()
            .filter(|(_, stop)| {
                stop.feed_name == rule.rule.left.feed_id
                    && pending_matches_selector(stop, &rule.rule.left.selector)
            })
            .map(|(index, _)| index)
            .collect();
        let rights: Vec<usize> = pending
            .iter()
            .enumerate()
            .filter(|(_, stop)| {
                stop.feed_name == rule.rule.right.feed_id
                    && pending_matches_selector(stop, &rule.rule.right.selector)
            })
            .map(|(index, _)| index)
            .collect();
        if !lefts.is_empty() && !rights.is_empty() {
            rule.record_hit();
            for &left in &lefts {
                for &right in &rights {
                    try_union(union_find, component_codes, forbidden_pairs, left, right, true);
                }
            }
        }
    }
}

fn merge_by_osm_and_name(
    pending: &[PendingStop],
    forbidden_pairs: &[(usize, usize)],
    union_find: &mut UnionFind,
    component_codes: &mut [Option<String>],
) {
    let mut by_osm_anchor: FastHashMap<OsmId, Vec<usize>> = FastHashMap::default();
    let mut by_platform: FastHashMap<PlatformId, Vec<usize>> = FastHashMap::default();
    for (index, stop) in pending.iter().enumerate() {
        if !stop.merge_cfg.merge_same_platform {
            continue;
        }
        if let Some(osm_id) = stop.resolved.osm_id {
            by_osm_anchor.entry(osm_id).or_default().push(index);
        }
        if let Some(platform_id) = stop.platform_id {
            by_platform.entry(platform_id).or_default().push(index);
        }
    }
    for group in by_osm_anchor.values() {
        for pos_left in 0..group.len() {
            let left_index = group[pos_left];
            for &right_index in &group[pos_left + 1..] {
                if !can_auto_merge_modes_and_pins(&pending[left_index], &pending[right_index]) {
                    continue;
                }
                let both_station_exact = pending[left_index].resolved.placement
                    == StopPlacement::OsmStationExact
                    && pending[right_index].resolved.placement == StopPlacement::OsmStationExact
                    && !pending[left_index].resolved.pin_single_platform;
                try_union(
                    union_find,
                    component_codes,
                    forbidden_pairs,
                    left_index,
                    right_index,
                    both_station_exact,
                );
            }
        }
    }
    for group in by_platform.values() {
        for pos_left in 0..group.len() {
            let left_index = group[pos_left];
            for &right_index in &group[pos_left + 1..] {
                if can_auto_merge_modes_and_pins(&pending[left_index], &pending[right_index]) {
                    try_union(
                        union_find,
                        component_codes,
                        forbidden_pairs,
                        left_index,
                        right_index,
                        false,
                    );
                }
            }
        }
    }

    let max_merge_radius = pending
        .iter()
        .map(|stop| stop.merge_cfg.merge_same_name_radius_m)
        .fold(0.0_f64, f64::max);
    if max_merge_radius <= 0.0 {
        return;
    }

    let (lng_deg, lat_deg) =
        uniform_grid_step(pending.iter().map(|stop| stop.resolved.point), max_merge_radius);
    let mut grid: HashMap<(String, i64, i64), Vec<usize>> = HashMap::new();
    for (index, stop) in pending.iter().enumerate() {
        if stop.resolved.normalized_name.is_empty()
            || stop.merge_cfg.merge_same_name_radius_m <= 0.0
        {
            continue;
        }
        let (cell_x, cell_y) = cell_coords(stop.resolved.point, lng_deg, lat_deg);
        grid.entry((stop.resolved.normalized_name.clone(), cell_x, cell_y))
            .or_default()
            .push(index);
    }

    for (index, stop) in pending.iter().enumerate() {
        let stop_radius = stop.merge_cfg.merge_same_name_radius_m;
        if stop.resolved.normalized_name.is_empty() || stop_radius <= 0.0 {
            continue;
        }
        let (cell_x, cell_y) = cell_coords(stop.resolved.point, lng_deg, lat_deg);
        for dx in -1..=1 {
            for dy in -1..=1 {
                let Some(bucket) =
                    grid.get(&(stop.resolved.normalized_name.clone(), cell_x + dx, cell_y + dy))
                else {
                    continue;
                };
                for &other_index in bucket {
                    if other_index <= index {
                        continue;
                    }
                    let other = &pending[other_index];
                    let radius = stop_radius.min(other.merge_cfg.merge_same_name_radius_m);
                    if distance_meters(stop.resolved.point, other.resolved.point) <= radius
                        && can_auto_merge_modes_and_pins(stop, other)
                    {
                        try_union(
                            union_find,
                            component_codes,
                            forbidden_pairs,
                            index,
                            other_index,
                            false,
                        );
                    }
                }
            }
        }
    }
}

fn materialize_cluster(
    cluster: Vec<usize>,
    pending: &[PendingStop],
    builder: &mut TransitRegistryBuilder,
    mode_stop_lookup: &mut FastHashMap<(FeedId, String, TransitMode), CanonicalStopId>,
) -> CanonicalStopGroupMeta {
    let winner = &pending[cluster[0]];

    let mut modes: Vec<TransitMode> = Vec::new();
    let mut gtfs_refs: Vec<GtfsStopRef> = Vec::with_capacity(cluster.len());
    let mut priorities: Vec<u8> = Vec::with_capacity(cluster.len());
    let mut osm_ids: Vec<OsmId> = Vec::new();
    let mut direct_platforms: Vec<PlatformId> = Vec::new();
    let mut group_keys: Vec<String> = Vec::new();
    let mut parent_stations: Vec<(FeedId, String)> = Vec::new();

    let mut best_code: Option<String> = None;
    let mut has_conflicting_codes = false;
    let mut best_osm_name: Option<String> = None;
    let mut best_station_id: Option<StationId> = None;
    let mut best_platform_id: Option<PlatformId> = None;
    let mut best_level: Option<String> = None;
    let mut best_layer: Option<i8> = None;
    let mut best_way_name: Option<String> = None;
    let mut best_osm_edge = [0i64; 2];
    let mut any_pin_single_platform = false;
    let mut wants_all_station_platforms = false;
    let mut wants_all_when_uncoded = false;
    let mut compatible_modes = PlatformModes::NONE;
    let mut related_stop_radius_m = 0.0_f64;

    for &index in &cluster {
        let stop = &pending[index];
        if !modes.contains(&stop.resolved.mode) {
            modes.push(stop.resolved.mode);
        }
        if let Some(ref code) = stop.resolved.clean_code {
            if let Some(ref existing) = best_code {
                if codes_conflict(Some(existing.as_str()), Some(code.as_str())) {
                    has_conflicting_codes = true;
                }
            } else {
                best_code = Some(code.clone());
            }
        }
        if best_osm_name.is_none() && stop.resolved.osm_name.is_some() {
            best_osm_name = stop.resolved.osm_name.clone();
        }
        if best_station_id.is_none() && stop.station_id.is_some() {
            best_station_id = stop.station_id;
        }
        if best_platform_id.is_none() && stop.platform_id.is_some() {
            best_platform_id = stop.platform_id;
        }
        if best_level.is_none() && stop.resolved.level.is_some() {
            best_level = stop.resolved.level.clone();
        }
        if best_layer.is_none() && stop.resolved.layer.is_some() {
            best_layer = stop.resolved.layer;
        }
        if best_way_name.is_none() && stop.resolved.osm_way_name.is_some() {
            best_way_name = stop.resolved.osm_way_name.clone();
        }
        if best_osm_edge == [0, 0] && stop.resolved.osm_edge != [0, 0] {
            best_osm_edge = stop.resolved.osm_edge;
        }
        if let Some(osm_id) = stop.resolved.osm_id
            && !osm_ids.contains(&osm_id)
        {
            osm_ids.push(osm_id);
        }
        if let Some(platform_id) = stop.platform_id
            && !direct_platforms.contains(&platform_id)
        {
            direct_platforms.push(platform_id);
        }
        if !stop.resolved.group_key.is_empty() && !group_keys.contains(&stop.resolved.group_key) {
            group_keys.push(stop.resolved.group_key.clone());
        }
        if stop.merge_cfg.use_gtfs_parent_station
            && let Some(ref parent_station) = stop.resolved.parent_station
        {
            let key = (stop.feed_id, parent_station.clone());
            if !parent_stations.contains(&key) {
                parent_stations.push(key);
            }
        }
        any_pin_single_platform |= stop.resolved.pin_single_platform;
        compatible_modes |= stop.compatible_platform_modes;
        related_stop_radius_m = related_stop_radius_m.max(stop.merge_cfg.related_stop_link_radius_m);
        match stop.platform_linking {
            PlatformLinkStrategy::AllStationPlatforms => wants_all_station_platforms = true,
            PlatformLinkStrategy::AllStationPlatformsWhenUncoded => {
                wants_all_when_uncoded = true;
            }
            PlatformLinkStrategy::SinglePlatform => {}
        }

        gtfs_refs.push(GtfsStopRef {
            feed: stop.feed_id,
            gtfs_stop_id: stop.resolved.gtfs_stop_id.clone(),
            name: stop.resolved.clean_name.clone(),
            stop_code: stop.resolved.clean_code.clone(),
        });
        priorities.push(stop.feed_priority);
    }

    if has_conflicting_codes
        || (winner.resolved.placement == StopPlacement::OsmStationExact
            && winner.resolved.clean_code.is_none()
            && cluster.len() > 1)
    {
        best_code = None;
    }

    modes.sort_unstable();
    osm_ids.sort_unstable();

    let display_name = winner
        .names
        .choose_merged_display_name(
            &gtfs_refs,
            &priorities,
            best_osm_name.as_deref(),
            winner.resolved.placement,
        )
        .unwrap_or_else(|| winner.resolved.clean_name.clone());

    let stable_id = compute_stable_id(
        osm_ids.first().copied(),
        best_code.as_deref(),
        winner.resolved.point,
        &winner.resolved.normalized_name,
        modes[0],
    );

    let stop_id = builder.stops.insert(CanonicalStop {
        id: CanonicalStopId(0),
        stable_id,
        display_name: display_name.clone(),
        stop_code: best_code.clone(),
        osm_name: best_osm_name.clone(),
        modes,
        point: winner.resolved.point,
        osm_edge: best_osm_edge,
        snap_distance_m: winner.resolved.snap_distance_m,
        placement: winner.resolved.placement,
        platform_id: best_platform_id,
        station_id: best_station_id,
        osm_way_name: best_way_name,
        level: best_level,
        layer: best_layer,
    });

    builder.stops.add_alias(stop_id, &display_name);
    if let Some(ref osm_name) = best_osm_name {
        builder.stops.add_alias(stop_id, osm_name);
    }
    for &index in &cluster {
        let stop = &pending[index];
        mode_stop_lookup.insert(
            (stop.feed_id, stop.resolved.gtfs_stop_id.clone(), stop.resolved.mode),
            stop_id,
        );
        builder.stops.link_gtfs(
            stop_id,
            stop.feed_id,
            stop.resolved.gtfs_stop_id.clone(),
            stop.resolved.clean_name.clone(),
            stop.resolved.clean_code.clone(),
        );
        builder.stops.add_alias(stop_id, &stop.resolved.raw_name);
    }
    for osm_id in osm_ids {
        builder.stops.link_osm(stop_id, osm_id);
    }
    for platform_id in &direct_platforms {
        builder.stops.link_platform(stop_id, *platform_id);
        builder.platforms.link_stop(*platform_id, stop_id);
    }

    if let Some(station_id) = best_station_id {
        builder.stations.link_stop(station_id, stop_id);
        let expand_station_platforms = !any_pin_single_platform
            && (wants_all_station_platforms || (wants_all_when_uncoded && best_code.is_none()));
        if expand_station_platforms {
            let station_platforms: Vec<PlatformId> =
                builder.stations.platforms_for(station_id).to_vec();
            for platform_id in station_platforms {
                let mode_compatible = builder.platforms.get(platform_id).is_some_and(|record| {
                    record.tags.platform_modes.is_empty()
                        || record.tags.platform_modes.intersects(compatible_modes)
                });
                if mode_compatible {
                    builder.stops.link_platform(stop_id, platform_id);
                    builder.platforms.link_stop(platform_id, stop_id);
                    if builder.stops.get(stop_id).and_then(|stop| stop.platform_id).is_none()
                        && let Some(stop) = builder.stops.get_mut(stop_id)
                    {
                        stop.platform_id = Some(platform_id);
                    }
                }
            }
        }
    }

    CanonicalStopGroupMeta {
        stop_id,
        point: winner.resolved.point,
        related_stop_radius_m,
        station_id: best_station_id,
        group_keys,
        parent_stations,
        member_indices: cluster,
    }
}

/// Consolidates resolved stops across all regions deterministically, materializes canonical
/// stops, links platforms and stations, and connects visually related stop groups.
pub fn consolidate_and_link_stops(
    mut pending: Vec<PendingStop>,
    feed_merge_rules: &[FeedMergeRules],
    cross_feed: &CrossFeedRules,
    builder: &mut TransitRegistryBuilder,
) -> FastHashMap<(FeedId, String, TransitMode), CanonicalStopId> {
    let mut mode_stop_lookup: FastHashMap<(FeedId, String, TransitMode), CanonicalStopId> =
        FastHashMap::default();
    if pending.is_empty() {
        return mode_stop_lookup;
    }

    pending.sort_by(|left, right| {
        placement_rank(left.resolved.placement)
            .cmp(&placement_rank(right.resolved.placement))
            .then_with(|| left.feed_priority.cmp(&right.feed_priority))
            .then_with(|| left.feed_name.cmp(&right.feed_name))
            .then_with(|| left.resolved.gtfs_stop_id.cmp(&right.resolved.gtfs_stop_id))
            .then_with(|| left.resolved.mode.cmp(&right.resolved.mode))
    });

    let stop_count = pending.len();
    let mut union_find = UnionFind::new(stop_count);
    let mut component_codes: Vec<Option<String>> = pending
        .iter()
        .map(|stop| stop.resolved.clean_code.clone())
        .collect();

    let forbidden_pairs = collect_forbidden_pairs(&pending, feed_merge_rules, cross_feed);
    apply_forced_merges(
        &pending,
        feed_merge_rules,
        cross_feed,
        &forbidden_pairs,
        &mut union_find,
        &mut component_codes,
    );
    merge_by_osm_and_name(
        &pending,
        &forbidden_pairs,
        &mut union_find,
        &mut component_codes,
    );

    let mut clusters: HashMap<usize, Vec<usize>> = HashMap::new();
    for index in 0..stop_count {
        let root = union_find.find(index);
        clusters.entry(root).or_default().push(index);
    }
    let mut ordered_clusters: Vec<Vec<usize>> = clusters.into_values().collect();
    ordered_clusters.sort_unstable_by_key(|cluster| cluster[0]);

    let mut stop_groups = Vec::with_capacity(ordered_clusters.len());
    for cluster in ordered_clusters {
        stop_groups.push(materialize_cluster(
            cluster,
            &pending,
            builder,
            &mut mode_stop_lookup,
        ));
    }

    link_related_stops(&pending, &stop_groups, cross_feed, builder);
    mode_stop_lookup
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{StopPlacementReason, StopRef, StopSelector, feed_priority};
    use crate::profiles::names;

    struct TestStop<'a> {
        feed_id: FeedId,
        feed_name: &'a str,
        priority: u8,
        gtfs_id: &'a str,
        name: &'a str,
        code: Option<&'a str>,
        mode: TransitMode,
        point: [f64; 2],
        placement: StopPlacement,
        osm_id: Option<OsmId>,
    }

    fn make_pending(stop: TestStop<'_>) -> PendingStop {
        let policy = names::polish();
        let merge_cfg = StopMergeConfig::default();
        let normalized_name = policy.normalize_stop_name(stop.name);
        let group_key =
            policy.stop_group_key(stop.name, &crate::config::StopNameOptions::default());
        PendingStop {
            feed_id: stop.feed_id,
            feed_name: stop.feed_name.to_string(),
            feed_priority: stop.priority,
            names: policy,
            merge_cfg,
            platform_linking: PlatformLinkStrategy::SinglePlatform,
            compatible_platform_modes: PlatformModes::ALL,
            platform_id: None,
            station_id: None,
            resolved: ResolvedStop {
                gtfs_stop_id: stop.gtfs_id.to_string(),
                raw_name: stop.name.to_string(),
                clean_name: stop.name.to_string(),
                clean_code: stop.code.map(str::to_string),
                normalized_name,
                group_key,
                parent_station: None,
                mode: stop.mode,
                gtfs_point: stop.point,
                point: stop.point,
                placement: stop.placement,
                osm_id: stop.osm_id,
                osm_platform_id: None,
                osm_name: Some(stop.name.to_string()),
                osm_edge: [0, 0],
                osm_way_name: None,
                station_name: None,
                level: None,
                layer: None,
                snap_distance_m: 1.0,
                reason: StopPlacementReason::CascadeOsmStationExact,
                pin_single_platform: false,
            },
        }
    }

    #[test]
    fn consolidation_is_order_independent_and_respects_priority_and_cross_feed_rules() {
        let run = |reverse: bool| {
            let mut builder = TransitRegistryBuilder::new();
            let local_feed = builder.register_feed("warsaw_wtp");
            let national_feed = builder.register_feed("poland_trains");

            let stop_1 = make_pending(TestStop {
                feed_id: local_feed,
                feed_name: "warsaw_wtp",
                priority: feed_priority::PRIMARY_METROPOLITAN,
                gtfs_id: "S_LOCAL",
                name: "Warszawa Centralna",
                code: None,
                mode: TransitMode::Rail,
                point: [21.003, 52.229],
                placement: StopPlacement::OsmStationExact,
                osm_id: Some(OsmId::Node(555)),
            });
            let stop_2 = make_pending(TestStop {
                feed_id: national_feed,
                feed_name: "poland_trains",
                priority: feed_priority::NATIONAL_RAIL,
                gtfs_id: "S_NAT",
                name: "Dworzec PKP Warszawa Centralna",
                code: None,
                mode: TransitMode::Rail,
                point: [21.003, 52.229],
                placement: StopPlacement::OsmStationExact,
                osm_id: Some(OsmId::Node(555)),
            });
            let stop_3 = make_pending(TestStop {
                feed_id: local_feed,
                feed_name: "warsaw_wtp",
                priority: feed_priority::PRIMARY_METROPOLITAN,
                gtfs_id: "PP_T1",
                name: "Park Praski",
                code: Some("01"),
                mode: TransitMode::Tram,
                point: [21.030, 52.250],
                placement: StopPlacement::OsmPlatformCenter,
                osm_id: Some(OsmId::Way(777)),
            });
            let stop_4 = make_pending(TestStop {
                feed_id: local_feed,
                feed_name: "warsaw_wtp",
                priority: feed_priority::PRIMARY_METROPOLITAN,
                gtfs_id: "PP_B1",
                name: "Park Praski",
                code: Some("01"),
                mode: TransitMode::Bus,
                point: [21.030, 52.250],
                placement: StopPlacement::OsmPlatformCenter,
                osm_id: Some(OsmId::Way(777)),
            });
            let stop_5 = make_pending(TestStop {
                feed_id: local_feed,
                feed_name: "warsaw_wtp",
                priority: feed_priority::PRIMARY_METROPOLITAN,
                gtfs_id: "PP_T2",
                name: "Park Praski",
                code: Some("02"),
                mode: TransitMode::Tram,
                point: [21.0305, 52.250],
                placement: StopPlacement::OsmPlatformCenter,
                osm_id: Some(OsmId::Way(778)),
            });
            let stop_6 = make_pending(TestStop {
                feed_id: local_feed,
                feed_name: "warsaw_wtp",
                priority: feed_priority::PRIMARY_METROPOLITAN,
                gtfs_id: "METRO_C",
                name: "Centrum",
                code: Some("a13"),
                mode: TransitMode::Subway,
                point: [21.010, 52.230],
                placement: StopPlacement::OsmStationExact,
                osm_id: Some(OsmId::Node(888)),
            });
            let mut items = vec![stop_1, stop_2, stop_3, stop_4, stop_5, stop_6];
            if reverse {
                items.reverse();
            }

            let cross_feed = CrossFeedRules::new().link_related_stops(
                StopRef::new("warsaw_wtp", StopSelector::id("METRO_C")),
                StopRef::new("poland_trains", StopSelector::id("S_NAT")),
            );
            consolidate_and_link_stops(items, &[], &cross_feed, &mut builder);
            assert_eq!(cross_feed.link_related_stops[0].hits(), 1);
            builder.finalize()
        };

        let forward_registry = run(false);
        let reverse_registry = run(true);
        assert_eq!(forward_registry.stops.len(), 4);
        assert_eq!(reverse_registry.stops.len(), 4);

        for (left, right) in forward_registry
            .stops
            .as_slice()
            .iter()
            .zip(reverse_registry.stops.as_slice())
        {
            assert_eq!(left.stable_id, right.stable_id);
            assert_eq!(left.display_name, right.display_name);
            assert_eq!(left.stop_code, right.stop_code);
            assert_eq!(left.modes, right.modes);
        }

        let park_praski_01 = forward_registry
            .stops
            .as_slice()
            .iter()
            .find(|stop| stop.display_name == "Park Praski" && stop.stop_code.as_deref() == Some("01"))
            .unwrap();
        assert_eq!(park_praski_01.modes, vec![TransitMode::Tram, TransitMode::Bus]);
        assert_eq!(forward_registry.stops.connected(park_praski_01.id).len(), 1);

        let metro = forward_registry
            .stops
            .as_slice()
            .iter()
            .find(|stop| stop.display_name == "Centrum")
            .unwrap();
        assert_eq!(forward_registry.stops.connected(metro.id).len(), 1);
    }
}
