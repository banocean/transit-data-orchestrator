use transit_registry::TransitMode;

use crate::config::FeedProfile;
use crate::config::hooks::MutableGtfsStop;
use crate::fast_hash::{FastHashMap, FastHashSet};
use crate::geo::{BoundingBox, is_valid_wgs84};

use super::super::types::{
    GtfsLoadStats, GtfsRoutePattern, GtfsStopEntry, compute_outlier_filtered_bbox,
};
use super::{ActiveRoute, ByteIndexMap, MaterializedStops, PatternAccumulator, RawStop};

pub(super) fn materialize_stops(
    pattern_accumulators: &[PatternAccumulator],
    active_routes: &[ActiveRoute],
    raw_stops: &[RawStop],
    profile: &FeedProfile,
    stats: &mut GtfsLoadStats,
) -> MaterializedStops {
    let mut stop_modes_seen: FastHashSet<(u32, TransitMode)> = FastHashSet::default();
    let mut stops = Vec::new();
    let mut ignored_stop_keys: FastHashSet<(u32, TransitMode)> = FastHashSet::default();
    let mut resolved_stop_points: FastHashMap<(u32, TransitMode), [f64; 2]> = FastHashMap::default();

    for pattern in pattern_accumulators {
        let mode = active_routes[pattern.route_index as usize].mode;
        for &stop_index in pattern.union_stops.keys() {
            if !stop_modes_seen.insert((stop_index, mode)) {
                continue;
            }
            let raw = &raw_stops[stop_index as usize];
            let mut stop_name = raw.stop_name.clone();
            let mut stop_code = raw.stop_code.clone();
            let mut platform_code = raw.platform_code.clone();
            let mut parent_station = raw.parent_station.clone();
            let mut stop_lng = raw.point[0];
            let mut stop_lat = raw.point[1];

            let initial_code = if !stop_code.is_empty() {
                Some(stop_code.as_str())
            } else if !platform_code.is_empty() {
                Some(platform_code.as_str())
            } else {
                None
            };

            if profile.overrides.is_stop_ignored(
                &raw.stop_id,
                &raw.stop_name,
                initial_code,
                mode,
                raw.point,
            ) {
                ignored_stop_keys.insert((stop_index, mode));
                continue;
            }

            if let Some(new_point) = profile.overrides.stop_coords_override(
                &raw.stop_id,
                &raw.stop_name,
                initial_code,
                mode,
                raw.point,
            ) {
                stop_lng = new_point[0];
                stop_lat = new_point[1];
            }
            if let Some(new_name) = profile.overrides.stop_name_override(
                &raw.stop_id,
                &raw.stop_name,
                initial_code,
                mode,
                raw.point,
            ) {
                stop_name = new_name.to_string();
            }
            if let Some(new_code) = profile.overrides.stop_code_override(
                &raw.stop_id,
                &raw.stop_name,
                initial_code,
                mode,
                raw.point,
            ) {
                stop_code = new_code.to_string();
            }

            let mut mutable = MutableGtfsStop {
                stop_id: &raw.stop_id,
                stop_name: &mut stop_name,
                stop_code: &mut stop_code,
                platform_code: &mut platform_code,
                parent_station: &mut parent_station,
                stop_lat: &mut stop_lat,
                stop_lng: &mut stop_lng,
            };
            if !profile.hooks.adjust_gtfs_stop(&mut mutable, mode) {
                ignored_stop_keys.insert((stop_index, mode));
                continue;
            }
            if !is_valid_wgs84(stop_lng, stop_lat) {
                stats.malformed_stop_rows += 1;
                ignored_stop_keys.insert((stop_index, mode));
                continue;
            }

            resolved_stop_points.insert((stop_index, mode), [stop_lng, stop_lat]);
            let (clean_name, clean_code) = profile.names.clean_stop_name_and_code(
                &stop_name,
                &stop_code,
                &platform_code,
                &profile.config.stop_names,
            );
            stops.push(GtfsStopEntry {
                stop_id: raw.stop_id.clone(),
                raw_name: stop_name,
                clean_name,
                clean_code,
                parent_station: (!parent_station.is_empty()).then_some(parent_station),
                point: [stop_lng, stop_lat],
                mode,
            });
        }
    }

    stops.sort_unstable_by(|left, right| {
        left.stop_id
            .cmp(&right.stop_id)
            .then_with(|| left.mode.cmp(&right.mode))
    });
    stats.stops_loaded = stops.len();

    MaterializedStops {
        stops,
        ignored_stop_keys,
        resolved_stop_points,
    }
}

fn build_ordered_stop_indices(
    pattern: &mut PatternAccumulator,
    mode: TransitMode,
    raw_stops: &[RawStop],
    ignored_stop_keys: &FastHashSet<(u32, TransitMode)>,
) -> Vec<u32> {
    let mut ordered_indices: Vec<u32> = Vec::with_capacity(pattern.union_stops.len());
    let mut included: FastHashSet<u32> = FastHashSet::default();

    if !pattern.had_interleaved {
        pattern
            .best_trip_stops
            .sort_unstable_by_key(|(sequence, _)| *sequence);
        for &(_, stop_index) in &pattern.best_trip_stops {
            if !ignored_stop_keys.contains(&(stop_index, mode)) && included.insert(stop_index) {
                ordered_indices.push(stop_index);
            }
        }
    }

    let mut extra_stops: Vec<(u32, u32)> = pattern
        .union_stops
        .iter()
        .filter(|&(&stop_index, _)| {
            !included.contains(&stop_index) && !ignored_stop_keys.contains(&(stop_index, mode))
        })
        .map(|(&stop_index, &min_sequence)| (min_sequence, stop_index))
        .collect();
    extra_stops.sort_unstable_by(|left, right| {
        left.0.cmp(&right.0).then_with(|| {
            raw_stops[left.1 as usize]
                .stop_id
                .cmp(&raw_stops[right.1 as usize].stop_id)
        })
    });
    for (_, stop_index) in extra_stops {
        ordered_indices.push(stop_index);
    }

    ordered_indices
}

pub(super) fn materialize_patterns(
    pattern_accumulators: Vec<PatternAccumulator>,
    active_routes: &[ActiveRoute],
    raw_stops: &[RawStop],
    needed_shapes: &ByteIndexMap,
    shapes: &[Vec<(u32, [f64; 2])>],
    materialized_stops: &MaterializedStops,
    profile: &FeedProfile,
) -> Vec<GtfsRoutePattern> {
    let mut patterns = Vec::with_capacity(pattern_accumulators.len());

    for mut pattern in pattern_accumulators {
        if pattern.union_stops.is_empty() {
            continue;
        }
        let route = &active_routes[pattern.route_index as usize];
        let ordered_indices = build_ordered_stop_indices(
            &mut pattern,
            route.mode,
            raw_stops,
            &materialized_stops.ignored_stop_keys,
        );
        if ordered_indices.is_empty() {
            continue;
        }

        let ignore_shape = profile.overrides.is_shape_ignored(
            &route.route_id,
            &route.short_name,
            &route.agency_id,
            &pattern.shape_id,
            Some(route.mode),
        );
        let force_raw_gtfs_shape = profile.overrides.uses_raw_gtfs_shape(
            &route.route_id,
            &route.short_name,
            &route.agency_id,
            &pattern.shape_id,
            Some(route.mode),
        );

        let mut points: Vec<[f64; 2]> = if !ignore_shape
            && !pattern.shape_id.is_empty()
            && let Some(&shape_index) = needed_shapes.get(pattern.shape_id.as_bytes())
            && shapes[shape_index as usize].len() >= 2
        {
            shapes[shape_index as usize]
                .iter()
                .map(|&(_, point)| point)
                .collect()
        } else {
            ordered_indices
                .iter()
                .map(|&stop_index| {
                    materialized_stops
                        .resolved_stop_points
                        .get(&(stop_index, route.mode))
                        .copied()
                        .unwrap_or(raw_stops[stop_index as usize].point)
                })
                .collect()
        };

        if let Some(adjusted) = profile.hooks.adjust_route_shape(
            &route.route_id,
            &route.short_name,
            route.mode,
            &points,
        ) {
            points = adjusted;
        }
        if points.len() < 2 {
            continue;
        }

        let ordered_stop_ids: Vec<String> = ordered_indices
            .into_iter()
            .map(|stop_index| raw_stops[stop_index as usize].stop_id.clone())
            .collect();

        patterns.push(GtfsRoutePattern {
            route_id: route.route_id.clone(),
            agency_id: route.agency_id.clone(),
            route_short_name: route.short_name.clone(),
            route_long_name: route.long_name.clone(),
            headsign: pattern.headsign,
            shape_id: pattern.shape_id,
            mode: route.mode,
            points,
            ordered_stop_ids,
            force_raw_gtfs_shape,
        });
    }

    patterns.sort_unstable_by(|left, right| {
        left.route_id
            .cmp(&right.route_id)
            .then_with(|| left.shape_id.cmp(&right.shape_id))
    });
    patterns
}

pub(super) fn compute_feed_bounding_box(
    stops: &[GtfsStopEntry],
    patterns: &[GtfsRoutePattern],
    profile: &FeedProfile,
    stats: &mut GtfsLoadStats,
) -> BoundingBox {
    let stop_points: Vec<[f64; 2]> = stops.iter().map(|stop| stop.point).collect();
    let (mut bbox, excluded) = compute_outlier_filtered_bbox(&stop_points);
    stats.outlier_stops_excluded_from_bbox = excluded;
    if !bbox.is_valid() {
        let shape_points: Vec<[f64; 2]> = patterns
            .iter()
            .flat_map(|pattern| pattern.points.iter().copied())
            .collect();
        let (shape_bbox, _) = compute_outlier_filtered_bbox(&shape_points);
        bbox = shape_bbox;
    }
    bbox.expand(profile.config.bbox_margin_deg)
}
