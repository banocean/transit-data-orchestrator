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
use crate::geo::dist_m;

use super::stops_resolve::ResolvedStop;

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

/// Surface street modes (`Tram`, `Bus`, `Trolleybus`, `CableTram`) may share bays/platforms
/// (e.g. Warsaw Park Praski tram+bus islands), whereas heavy rail / subway / ferry / aerial
/// stay separate canonical stops from street stops and connect as transfer siblings instead.
#[inline]
fn modes_can_merge(a: TransitMode, b: TransitMode) -> bool {
    if a == b {
        return true;
    }
    let is_street = |m: TransitMode| {
        matches!(
            m,
            TransitMode::Tram | TransitMode::Bus | TransitMode::Trolleybus | TransitMode::CableTram
        )
    };
    is_street(a) && is_street(b)
}

/// Deterministic FNV-1a 64-bit hash used to compute rebuild-stable `CanonicalStop::stable_id`.
fn fnv1a_64(parts: &[&[u8]]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for &b in *part {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn compute_stable_id(
    primary_osm: Option<OsmId>,
    stop_code: Option<&str>,
    point: [f64; 2],
    normalized_name: &str,
    primary_mode: TransitMode,
) -> u64 {
    let code_lc = stop_code.map(|c| c.trim().to_ascii_lowercase());
    let code_bytes = code_lc.as_deref().unwrap_or("").as_bytes();
    if let Some(osm) = primary_osm {
        let (tag, id) = match osm {
            OsmId::Node(i) => (b"N".as_slice(), i.to_le_bytes()),
            OsmId::Way(i) => (b"W".as_slice(), i.to_le_bytes()),
            OsmId::Relation(i) => (b"R".as_slice(), i.to_le_bytes()),
        };
        return fnv1a_64(&[b"osm", tag, &id, code_bytes]);
    }
    let q_lng = ((point[0] * 1e5).round() as i64).to_le_bytes();
    let q_lat = ((point[1] * 1e5).round() as i64).to_le_bytes();
    fnv1a_64(&[
        b"geo",
        &q_lng,
        &q_lat,
        normalized_name.as_bytes(),
        primary_mode.as_str().as_bytes(),
        code_bytes,
    ])
}

struct UnionFind {
    parent: Vec<usize>,
}

impl UnionFind {
    fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
        }
    }

    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            let p = self.parent[x];
            self.parent[x] = self.parent[p];
            x = p;
        }
        x
    }

    fn union(&mut self, a: usize, b: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            if ra < rb {
                self.parent[rb] = ra;
            } else {
                self.parent[ra] = rb;
            }
        }
    }
}

fn pending_matches_selector(p: &PendingStop, sel: &crate::config::StopSelector) -> bool {
    sel.matches(
        &p.resolved.gtfs_stop_id,
        &p.resolved.raw_name,
        p.resolved.clean_code.as_deref(),
        p.resolved.mode,
        p.resolved.gtfs_point,
    ) || sel.matches(
        &p.resolved.gtfs_stop_id,
        &p.resolved.clean_name,
        p.resolved.clean_code.as_deref(),
        p.resolved.mode,
        p.resolved.point,
    )
}

fn uniform_grid_step(points: impl Iterator<Item = [f64; 2]>, radius_m: f64) -> (f64, f64) {
    let lat_deg = (radius_m / 110_540.0).max(1e-4);
    let min_cos = points
        .map(|pt| pt[1].to_radians().cos().abs())
        .fold(1.0_f64, f64::min)
        .max(0.15);
    let lng_deg = (radius_m / (111_320.0 * min_cos)).max(1e-4);
    (lng_deg, lat_deg)
}

#[inline]
fn cell_coords(point: [f64; 2], lng_deg: f64, lat_deg: f64) -> (i64, i64) {
    (
        (point[0] / lng_deg).floor() as i64,
        (point[1] / lat_deg).floor() as i64,
    )
}

fn ordered_pair(a: usize, b: usize) -> (usize, usize) {
    if a <= b { (a, b) } else { (b, a) }
}

/// Consolidates all resolved stops across all regions deterministically (zero order-dependence!),
/// materializes canonical stops, links platforms & stations, performs spatial-partitioned
/// transfer hub linking, and returns a mode-aware `(FeedId, gtfs_stop_id, TransitMode) -> CanonicalStopId` map.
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

    // 1. Canonical sort guarantees 100% order-independence regardless of feed/region ingest order!
    pending.sort_by(|a, b| {
        placement_rank(a.resolved.placement)
            .cmp(&placement_rank(b.resolved.placement))
            .then_with(|| a.feed_priority.cmp(&b.feed_priority))
            .then_with(|| a.feed_name.cmp(&b.feed_name))
            .then_with(|| a.resolved.gtfs_stop_id.cmp(&b.resolved.gtfs_stop_id))
            .then_with(|| a.resolved.mode.cmp(&b.resolved.mode))
    });

    let n = pending.len();
    let mut dsu = UnionFind::new(n);
    // Component-level stop code tracking prevents transitive code conflicts (e.g. "01" + None + "02").
    let mut comp_code: Vec<Option<String>> = pending
        .iter()
        .map(|p| p.resolved.clean_code.clone())
        .collect();

    // 2. Collect forbidden merge pairs from FeedOverrides + CrossFeedRules.
    let mut forbidden_set: FastHashSet<(usize, usize)> = FastHashSet::default();

    for fmr in feed_merge_rules {
        for rule in &fmr.forbid_stop_merges {
            let lefts: Vec<usize> = pending
                .iter()
                .enumerate()
                .filter(|(_, p)| p.feed_id == fmr.feed_id && pending_matches_selector(p, &rule.rule.left))
                .map(|(i, _)| i)
                .collect();
            let rights: Vec<usize> = pending
                .iter()
                .enumerate()
                .filter(|(_, p)| p.feed_id == fmr.feed_id && pending_matches_selector(p, &rule.rule.right))
                .map(|(i, _)| i)
                .collect();
            if !lefts.is_empty() && !rights.is_empty() {
                rule.record_hit();
                for &l in &lefts {
                    for &r in &rights {
                        if l != r {
                            forbidden_set.insert(ordered_pair(l, r));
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
            .filter(|(_, p)| {
                p.feed_name == rule.rule.left.feed_id
                    && pending_matches_selector(p, &rule.rule.left.selector)
            })
            .map(|(i, _)| i)
            .collect();
        let rights: Vec<usize> = pending
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                p.feed_name == rule.rule.right.feed_id
                    && pending_matches_selector(p, &rule.rule.right.selector)
            })
            .map(|(i, _)| i)
            .collect();
        if !lefts.is_empty() && !rights.is_empty() {
            rule.record_hit();
            for &l in &lefts {
                for &r in &rights {
                    if l != r {
                        forbidden_set.insert(ordered_pair(l, r));
                    }
                }
            }
        }
    }

    let forbidden_pairs: Vec<(usize, usize)> = forbidden_set.into_iter().collect();

    // Component-safe DSU merge enforcing BOTH `forbid_stop_merge` and `codes_conflict` transitively!
    let try_union = |dsu: &mut UnionFind,
                     comp_code: &mut [Option<String>],
                     i: usize,
                     j: usize,
                     allow_code_diff: bool| {
        let ra = dsu.find(i);
        let rb = dsu.find(j);
        if ra == rb {
            return;
        }
        if !forbidden_pairs.is_empty() {
            for &(fl, fr) in &forbidden_pairs {
                let rfl = dsu.find(fl);
                let rfr = dsu.find(fr);
                if (rfl == ra && rfr == rb) || (rfl == rb && rfr == ra) {
                    return;
                }
            }
        }
        if !allow_code_diff
            && codes_conflict(comp_code[ra].as_deref(), comp_code[rb].as_deref())
        {
            return;
        }
        let merged_code = if allow_code_diff
            && codes_conflict(comp_code[ra].as_deref(), comp_code[rb].as_deref())
        {
            None
        } else {
            comp_code[ra].clone().or_else(|| comp_code[rb].clone())
        };
        dsu.union(ra, rb);
        let root = dsu.find(ra);
        comp_code[root] = merged_code;
    };

    // 3. Apply explicit force_stop_merges (FeedOverrides + CrossFeedRules).
    for fmr in feed_merge_rules {
        for rule in &fmr.force_stop_merges {
            let lefts: Vec<usize> = pending
                .iter()
                .enumerate()
                .filter(|(_, p)| p.feed_id == fmr.feed_id && pending_matches_selector(p, &rule.rule.left))
                .map(|(i, _)| i)
                .collect();
            let rights: Vec<usize> = pending
                .iter()
                .enumerate()
                .filter(|(_, p)| p.feed_id == fmr.feed_id && pending_matches_selector(p, &rule.rule.right))
                .map(|(i, _)| i)
                .collect();
            if !lefts.is_empty() && !rights.is_empty() {
                rule.record_hit();
                for &l in &lefts {
                    for &r in &rights {
                        try_union(&mut dsu, &mut comp_code, l, r, true);
                    }
                }
            }
        }
    }

    for rule in &cross_feed.force_stop_merges {
        let lefts: Vec<usize> = pending
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                p.feed_name == rule.rule.left.feed_id
                    && pending_matches_selector(p, &rule.rule.left.selector)
            })
            .map(|(i, _)| i)
            .collect();
        let rights: Vec<usize> = pending
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                p.feed_name == rule.rule.right.feed_id
                    && pending_matches_selector(p, &rule.rule.right.selector)
            })
            .map(|(i, _)| i)
            .collect();
        if !lefts.is_empty() && !rights.is_empty() {
            rule.record_hit();
            for &l in &lefts {
                for &r in &rights {
                    try_union(&mut dsu, &mut comp_code, l, r, true);
                }
            }
        }
    }

    // Helper verifying automatic merge compatibility between two stops.
    let can_auto_merge_modes_and_pins = |a: &PendingStop, b: &PendingStop| -> bool {
        modes_can_merge(a.resolved.mode, b.resolved.mode)
            && a.resolved.pin_single_platform == b.resolved.pin_single_platform
    };

    // 4. Merge stops sharing the same OSM feature anchor (`primary_osm_id` or `platform_id`).
    //    For `OsmStationExact` stops pinned to the EXACT same OSM station node (and not pinned to a
    //    single platform), merge per-track GTFS entries into one canonical station stop (their individual
    //    `gtfs_ref.stop_code` values remain preserved for `ScheduleStore` departure platform codes!).
    let mut by_osm_anchor: FastHashMap<OsmId, Vec<usize>> = FastHashMap::default();
    let mut by_platform: FastHashMap<PlatformId, Vec<usize>> = FastHashMap::default();
    for (idx, p) in pending.iter().enumerate() {
        if !p.merge_cfg.merge_same_platform {
            continue;
        }
        if let Some(oid) = p.resolved.osm_id {
            by_osm_anchor.entry(oid).or_default().push(idx);
        }
        if let Some(pid) = p.platform_id {
            by_platform.entry(pid).or_default().push(idx);
        }
    }
    for group in by_osm_anchor.values() {
        for pos_a in 0..group.len() {
            let i = group[pos_a];
            for &j in &group[pos_a + 1..] {
                if !can_auto_merge_modes_and_pins(&pending[i], &pending[j]) {
                    continue;
                }
                let both_station_exact = pending[i].resolved.placement == StopPlacement::OsmStationExact
                    && pending[j].resolved.placement == StopPlacement::OsmStationExact
                    && !pending[i].resolved.pin_single_platform;
                try_union(&mut dsu, &mut comp_code, i, j, both_station_exact);
            }
        }
    }
    for group in by_platform.values() {
        for pos_a in 0..group.len() {
            let i = group[pos_a];
            for &j in &group[pos_a + 1..] {
                if can_auto_merge_modes_and_pins(&pending[i], &pending[j]) {
                    try_union(&mut dsu, &mut comp_code, i, j, false);
                }
            }
        }
    }

    // 5. Merge stops with the same normalized name & non-conflicting code within `merge_same_name_radius_m`
    //    using a uniform-step spatial grid (O(N) and mathematically shear-free even at 70°N!).
    let max_merge_r = pending
        .iter()
        .map(|p| p.merge_cfg.merge_same_name_radius_m)
        .fold(0.0_f64, f64::max);
    if max_merge_r > 0.0 {
        let (lng_deg, lat_deg) =
            uniform_grid_step(pending.iter().map(|p| p.resolved.point), max_merge_r);
        let mut grid: HashMap<(String, i64, i64), Vec<usize>> = HashMap::new();
        for (idx, p) in pending.iter().enumerate() {
            if p.resolved.normalized_name.is_empty() || p.merge_cfg.merge_same_name_radius_m <= 0.0 {
                continue;
            }
            let (cx, cy) = cell_coords(p.resolved.point, lng_deg, lat_deg);
            grid.entry((p.resolved.normalized_name.clone(), cx, cy))
                .or_default()
                .push(idx);
        }

        for (idx, p) in pending.iter().enumerate() {
            let r_i = p.merge_cfg.merge_same_name_radius_m;
            if p.resolved.normalized_name.is_empty() || r_i <= 0.0 {
                continue;
            }
            let (cx, cy) = cell_coords(p.resolved.point, lng_deg, lat_deg);
            for dx in -1..=1 {
                for dy in -1..=1 {
                    let Some(bucket) = grid.get(&(p.resolved.normalized_name.clone(), cx + dx, cy + dy))
                    else {
                        continue;
                    };
                    for &other in bucket {
                        if other <= idx {
                            continue;
                        }
                        let q = &pending[other];
                        let radius = r_i.min(q.merge_cfg.merge_same_name_radius_m);
                        if dist_m(p.resolved.point, q.resolved.point) <= radius
                            && can_auto_merge_modes_and_pins(p, q)
                        {
                            try_union(&mut dsu, &mut comp_code, idx, other, false);
                        }
                    }
                }
            }
        }
    }

    // 6. Group indices by DSU root (roots & members preserve our deterministic sorted order!).
    let mut clusters: HashMap<usize, Vec<usize>> = HashMap::new();
    for idx in 0..n {
        let root = dsu.find(idx);
        clusters.entry(root).or_default().push(idx);
    }
    let mut ordered_clusters: Vec<Vec<usize>> = clusters.into_values().collect();
    ordered_clusters.sort_unstable_by_key(|c| c[0]);

    // Track per-canonical-stop metadata for spatial transfer linking.
    struct CanonicalTransferMeta {
        stop_id: CanonicalStopId,
        point: [f64; 2],
        transfer_radius_m: f64,
        station_id: Option<StationId>,
        group_keys: Vec<String>,
        parent_stations: Vec<(FeedId, String)>,
        member_indices: Vec<usize>,
    }

    let mut transfer_metas: Vec<CanonicalTransferMeta> = Vec::with_capacity(ordered_clusters.len());

    // 7. Materialize every cluster into a deterministic CanonicalStop in `builder`.
    for cluster in ordered_clusters {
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
        let mut compat_modes = PlatformModes::NONE;
        let mut transfer_radius_m = 0.0_f64;

        for &idx in &cluster {
            let p = &pending[idx];
            if !modes.contains(&p.resolved.mode) {
                modes.push(p.resolved.mode);
            }
            if let Some(ref code) = p.resolved.clean_code {
                if let Some(ref existing) = best_code {
                    if codes_conflict(Some(existing.as_str()), Some(code.as_str())) {
                        has_conflicting_codes = true;
                    }
                } else {
                    best_code = Some(code.clone());
                }
            }
            if best_osm_name.is_none() && p.resolved.osm_name.is_some() {
                best_osm_name = p.resolved.osm_name.clone();
            }
            if best_station_id.is_none() && p.station_id.is_some() {
                best_station_id = p.station_id;
            }
            if best_platform_id.is_none() && p.platform_id.is_some() {
                best_platform_id = p.platform_id;
            }
            if best_level.is_none() && p.resolved.level.is_some() {
                best_level = p.resolved.level.clone();
            }
            if best_layer.is_none() && p.resolved.layer.is_some() {
                best_layer = p.resolved.layer;
            }
            if best_way_name.is_none() && p.resolved.osm_way_name.is_some() {
                best_way_name = p.resolved.osm_way_name.clone();
            }
            if best_osm_edge == [0, 0] && p.resolved.osm_edge != [0, 0] {
                best_osm_edge = p.resolved.osm_edge;
            }
            if let Some(oid) = p.resolved.osm_id
                && !osm_ids.contains(&oid)
            {
                osm_ids.push(oid);
            }
            if let Some(pid) = p.platform_id
                && !direct_platforms.contains(&pid)
            {
                direct_platforms.push(pid);
            }
            if !p.resolved.group_key.is_empty() && !group_keys.contains(&p.resolved.group_key) {
                group_keys.push(p.resolved.group_key.clone());
            }
            if p.merge_cfg.use_gtfs_parent_station
                && let Some(ref ps) = p.resolved.parent_station
            {
                let key = (p.feed_id, ps.clone());
                if !parent_stations.contains(&key) {
                    parent_stations.push(key);
                }
            }
            any_pin_single_platform |= p.resolved.pin_single_platform;
            compat_modes |= p.compatible_platform_modes;
            transfer_radius_m = transfer_radius_m.max(p.merge_cfg.transfer_link_radius_m);
            match p.platform_linking {
                PlatformLinkStrategy::AllStationPlatforms => wants_all_station_platforms = true,
                PlatformLinkStrategy::AllStationPlatformsWhenUncoded => {
                    wants_all_when_uncoded = true;
                }
                PlatformLinkStrategy::SinglePlatform => {}
            }

            gtfs_refs.push(GtfsStopRef {
                feed: p.feed_id,
                gtfs_stop_id: p.resolved.gtfs_stop_id.clone(),
                name: p.resolved.clean_name.clone(),
                stop_code: p.resolved.clean_code.clone(),
            });
            priorities.push(p.feed_priority);
        }

        // If a merged station cluster combined multiple distinct platform/track codes (e.g. "3 t. 21"
        // and "4 t. 10" at Warszawa Zachodnia, or "1 (U2)" and "1 (U5)" at Alexanderplatz), do NOT
        // mislabel the whole station with one arbitrary track code — individual codes stay on `gtfs_refs`!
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
        if let Some(ref oname) = best_osm_name {
            builder.stops.add_alias(stop_id, oname);
        }
        for &idx in &cluster {
            let p = &pending[idx];
            mode_stop_lookup.insert(
                (p.feed_id, p.resolved.gtfs_stop_id.clone(), p.resolved.mode),
                stop_id,
            );
            builder.stops.link_gtfs(
                stop_id,
                p.feed_id,
                p.resolved.gtfs_stop_id.clone(),
                p.resolved.clean_name.clone(),
                p.resolved.clean_code.clone(),
            );
            builder.stops.add_alias(stop_id, &p.resolved.raw_name);
        }
        for oid in osm_ids {
            builder.stops.link_osm(stop_id, oid);
        }
        for pid in &direct_platforms {
            builder.stops.link_platform(stop_id, *pid);
            builder.platforms.link_stop(*pid, stop_id);
        }

        if let Some(sid) = best_station_id {
            builder.stations.link_stop(sid, stop_id);
            let expand_station_platforms = !any_pin_single_platform
                && (wants_all_station_platforms
                    || (wants_all_when_uncoded && best_code.is_none()));
            if expand_station_platforms {
                let station_plats: Vec<PlatformId> =
                    builder.stations.platforms_for(sid).to_vec();
                for pid in station_plats {
                    let mode_ok = builder.platforms.get(pid).is_some_and(|rec| {
                        rec.tags.platform_modes.is_empty()
                            || rec.tags.platform_modes.intersects(compat_modes)
                    });
                    if mode_ok {
                        builder.stops.link_platform(stop_id, pid);
                        builder.platforms.link_stop(pid, stop_id);
                        if builder.stops.get(stop_id).and_then(|s| s.platform_id).is_none()
                            && let Some(st) = builder.stops.get_mut(stop_id)
                        {
                            st.platform_id = Some(pid);
                        }
                    }
                }
            }
        }

        transfer_metas.push(CanonicalTransferMeta {
            stop_id,
            point: winner.resolved.point,
            transfer_radius_m,
            station_id: best_station_id,
            group_keys,
            parent_stations,
            member_indices: cluster,
        });
    }

    // 8. Spatial-partitioned transfer hub linking!
    // 8a. Explicit CrossFeedRules::link_transfers
    for rule in &cross_feed.link_transfers {
        let left_stops: Vec<CanonicalStopId> = transfer_metas
            .iter()
            .filter(|m| {
                m.member_indices.iter().any(|&idx| {
                    let p = &pending[idx];
                    p.feed_name == rule.rule.left.feed_id
                        && pending_matches_selector(p, &rule.rule.left.selector)
                })
            })
            .map(|m| m.stop_id)
            .collect();
        let right_stops: Vec<CanonicalStopId> = transfer_metas
            .iter()
            .filter(|m| {
                m.member_indices.iter().any(|&idx| {
                    let p = &pending[idx];
                    p.feed_name == rule.rule.right.feed_id
                        && pending_matches_selector(p, &rule.rule.right.selector)
                })
            })
            .map(|m| m.stop_id)
            .collect();
        if !left_stops.is_empty() && !right_stops.is_empty() {
            rule.record_hit();
            for &a in &left_stops {
                for &b in &right_stops {
                    builder.stops.connect(a, b);
                }
            }
        }
    }

    // 8b. Same StationId
    let mut by_station: FastHashMap<StationId, Vec<CanonicalStopId>> = FastHashMap::default();
    for m in &transfer_metas {
        if let Some(sid) = m.station_id {
            by_station.entry(sid).or_default().push(m.stop_id);
        }
    }
    for group in by_station.values() {
        for i in 0..group.len() {
            for &b in &group[i + 1..] {
                builder.stops.connect(group[i], b);
            }
        }
    }

    // 8c. Same GTFS parent_station (within transfer_radius_m)
    let mut by_parent: HashMap<(FeedId, String), Vec<usize>> = HashMap::new();
    for (idx, m) in transfer_metas.iter().enumerate() {
        for ps in &m.parent_stations {
            by_parent.entry(ps.clone()).or_default().push(idx);
        }
    }
    for group in by_parent.values() {
        for i in 0..group.len() {
            let a = &transfer_metas[group[i]];
            for &j in &group[i + 1..] {
                let b = &transfer_metas[j];
                let r = a.transfer_radius_m.max(b.transfer_radius_m);
                if dist_m(a.point, b.point) <= r {
                    builder.stops.connect(a.stop_id, b.stop_id);
                }
            }
        }
    }

    // 8d. Same stop_group_key within uniform-step spatial grid cells (O(N), zero latitude shear!)
    let max_transfer_r = transfer_metas
        .iter()
        .map(|m| m.transfer_radius_m)
        .fold(0.0_f64, f64::max);
    if max_transfer_r > 0.0 {
        let (lng_deg, lat_deg) =
            uniform_grid_step(transfer_metas.iter().map(|m| m.point), max_transfer_r);
        let mut group_grid: HashMap<(String, i64, i64), Vec<usize>> = HashMap::new();
        for (idx, m) in transfer_metas.iter().enumerate() {
            if m.transfer_radius_m <= 0.0 {
                continue;
            }
            let (cx, cy) = cell_coords(m.point, lng_deg, lat_deg);
            for key in &m.group_keys {
                group_grid
                    .entry((key.clone(), cx, cy))
                    .or_default()
                    .push(idx);
            }
        }

        for (idx, m) in transfer_metas.iter().enumerate() {
            if m.transfer_radius_m <= 0.0 {
                continue;
            }
            let (cx, cy) = cell_coords(m.point, lng_deg, lat_deg);
            for key in &m.group_keys {
                for dx in -1..=1 {
                    for dy in -1..=1 {
                        let Some(bucket) = group_grid.get(&(key.clone(), cx + dx, cy + dy)) else {
                            continue;
                        };
                        for &other_idx in bucket {
                            if other_idx <= idx {
                                continue;
                            }
                            let other = &transfer_metas[other_idx];
                            let radius = m.transfer_radius_m.min(other.transfer_radius_m);
                            if dist_m(m.point, other.point) <= radius {
                                builder.stops.connect(m.stop_id, other.stop_id);
                            }
                        }
                    }
                }
            }
        }
    }

    mode_stop_lookup
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{StopRef, StopSelector};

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

    fn make_pending(t: TestStop<'_>) -> PendingStop {
        let policy = NamePolicy::polish();
        let merge_cfg = StopMergeConfig::default();
        let norm = policy.normalize_stop_name(t.name);
        let group = policy.stop_group_key(t.name, &crate::config::StopNameOptions::default());
        PendingStop {
            feed_id: t.feed_id,
            feed_name: t.feed_name.to_string(),
            feed_priority: t.priority,
            names: policy,
            merge_cfg,
            platform_linking: PlatformLinkStrategy::SinglePlatform,
            compatible_platform_modes: PlatformModes::ALL,
            platform_id: None,
            station_id: None,
            resolved: ResolvedStop {
                gtfs_stop_id: t.gtfs_id.to_string(),
                raw_name: t.name.to_string(),
                clean_name: t.name.to_string(),
                clean_code: t.code.map(str::to_string),
                normalized_name: norm,
                group_key: group,
                parent_station: None,
                mode: t.mode,
                gtfs_point: t.point,
                point: t.point,
                placement: t.placement,
                osm_id: t.osm_id,
                osm_platform_id: None,
                osm_name: Some(t.name.to_string()),
                osm_edge: [0, 0],
                osm_way_name: None,
                station_name: None,
                level: None,
                layer: None,
                snap_distance_m: 1.0,
                reason: "test",
                pin_single_platform: false,
            },
        }
    }

    #[test]
    fn consolidation_is_order_independent_and_respects_priority_and_cross_feed_rules() {
        let run = |reverse: bool| {
            let mut builder = TransitRegistryBuilder::new();
            let f_local = builder.register_feed("warsaw_wtp");
            let f_nat = builder.register_feed("poland_trains");

            // Same station from two feeds with different priorities and slightly different names.
            let p1 = make_pending(TestStop {
                feed_id: f_local,
                feed_name: "warsaw_wtp",
                priority: 10,
                gtfs_id: "S_LOCAL",
                name: "Warszawa Centralna",
                code: None,
                mode: TransitMode::Rail,
                point: [21.003, 52.229],
                placement: StopPlacement::OsmStationExact,
                osm_id: Some(OsmId::Node(555)),
            });
            let p2 = make_pending(TestStop {
                feed_id: f_nat,
                feed_name: "poland_trains",
                priority: 25,
                gtfs_id: "S_NAT",
                name: "Dworzec PKP Warszawa Centralna",
                code: None,
                mode: TransitMode::Rail,
                point: [21.003, 52.229],
                placement: StopPlacement::OsmStationExact,
                osm_id: Some(OsmId::Node(555)),
            });
            // Shared tram+bus stop (Park Praski 01) must merge into [Tram, Bus], while 02 stays separate & connected!
            let p3 = make_pending(TestStop {
                feed_id: f_local,
                feed_name: "warsaw_wtp",
                priority: 10,
                gtfs_id: "PP_T1",
                name: "Park Praski",
                code: Some("01"),
                mode: TransitMode::Tram,
                point: [21.030, 52.250],
                placement: StopPlacement::OsmPlatformCenter,
                osm_id: Some(OsmId::Way(777)),
            });
            let p4 = make_pending(TestStop {
                feed_id: f_local,
                feed_name: "warsaw_wtp",
                priority: 10,
                gtfs_id: "PP_B1",
                name: "Park Praski",
                code: Some("01"),
                mode: TransitMode::Bus,
                point: [21.030, 52.250],
                placement: StopPlacement::OsmPlatformCenter,
                osm_id: Some(OsmId::Way(777)),
            });
            let p5 = make_pending(TestStop {
                feed_id: f_local,
                feed_name: "warsaw_wtp",
                priority: 10,
                gtfs_id: "PP_T2",
                name: "Park Praski",
                code: Some("02"),
                mode: TransitMode::Tram,
                point: [21.0305, 52.250],
                placement: StopPlacement::OsmPlatformCenter,
                osm_id: Some(OsmId::Way(778)),
            });
            // Explicit cross-feed transfer link across differently-named stops
            let p6 = make_pending(TestStop {
                feed_id: f_local,
                feed_name: "warsaw_wtp",
                priority: 10,
                gtfs_id: "METRO_C",
                name: "Centrum",
                code: Some("a13"),
                mode: TransitMode::Subway,
                point: [21.010, 52.230],
                placement: StopPlacement::OsmStationExact,
                osm_id: Some(OsmId::Node(888)),
            });
            let mut items = vec![p1, p2, p3, p4, p5, p6];
            if reverse {
                items.reverse();
            }

            let cross = CrossFeedRules::new().link_transfer(
                StopRef::new("warsaw_wtp", StopSelector::id("METRO_C")),
                StopRef::new("poland_trains", StopSelector::id("S_NAT")),
            );
            consolidate_and_link_stops(items, &[], &cross, &mut builder);
            assert_eq!(cross.link_transfers[0].hits(), 1);
            builder.finalize()
        };

        let reg_fwd = run(false);
        let reg_rev = run(true);
        assert_eq!(reg_fwd.stops.len(), 4);
        assert_eq!(reg_rev.stops.len(), 4);

        // Identical canonical stop display names, stable_ids, and modes regardless of ingest order!
        for (a, b) in reg_fwd
            .stops
            .as_slice()
            .iter()
            .zip(reg_rev.stops.as_slice())
        {
            assert_eq!(a.stable_id, b.stable_id);
            assert_eq!(a.display_name, b.display_name);
            assert_eq!(a.stop_code, b.stop_code);
            assert_eq!(a.modes, b.modes);
        }

        // Park Praski 01 merged Tram+Bus and is connected to Park Praski 02.
        let pp01 = reg_fwd
            .stops
            .as_slice()
            .iter()
            .find(|s| s.display_name == "Park Praski" && s.stop_code.as_deref() == Some("01"))
            .unwrap();
        assert_eq!(pp01.modes, vec![TransitMode::Tram, TransitMode::Bus]);
        assert_eq!(reg_fwd.stops.connected(pp01.id).len(), 1);

        // Metro Centrum linked to Warszawa Centralna via CrossFeedRules::link_transfer!
        let metro = reg_fwd
            .stops
            .as_slice()
            .iter()
            .find(|s| s.display_name == "Centrum")
            .unwrap();
        assert_eq!(reg_fwd.stops.connected(metro.id).len(), 1);
    }
}
