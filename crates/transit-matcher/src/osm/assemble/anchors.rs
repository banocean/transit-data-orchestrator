use rstar::{AABB, RTree};
use transit_registry::{OsmId, ShapeGeom};

use crate::config::{OsmOverrides, RegionHooks};
use crate::fast_hash::FastHashMap;
use crate::geo::{
    LocalProjection, distance_meters, project_point_to_segment_xy, shape_bounding_box,
};

use super::super::pbf::CompactCoord;
use super::types::MetricPointEntry;

#[derive(Debug, Clone)]
pub(super) struct StationAnchor {
    pub name: String,
    pub point: [f64; 2],
}

pub(super) fn resolve_way_coords(
    node_ids: &[i64],
    coords_e7: &FastHashMap<i64, (i32, i32)>,
) -> Option<Vec<[f64; 2]>> {
    let mut coords = Vec::with_capacity(node_ids.len());
    for &node_id in node_ids {
        let &(lng_e7, lat_e7) = coords_e7.get(&node_id)?;
        coords.push(CompactCoord::to_wgs84(lng_e7, lat_e7));
    }
    if coords.len() >= 2 {
        Some(coords)
    } else {
        None
    }
}

pub(super) fn shape_metric_aabb(
    geometry: &ShapeGeom,
    projection: &LocalProjection,
) -> AABB<[f64; 2]> {
    let bbox = shape_bounding_box(geometry);
    let min_xy = projection.project([bbox.min_lng, bbox.min_lat]);
    let max_xy = projection.project([bbox.max_lng, bbox.max_lat]);
    AABB::from_corners(
        [min_xy[0].min(max_xy[0]), min_xy[1].min(max_xy[1])],
        [min_xy[0].max(max_xy[0]), min_xy[1].max(max_xy[1])],
    )
}

pub(super) fn min_distance_to_polyline_xy(
    point_xy: [f64; 2],
    coords: &[[f64; 2]],
    projection: &LocalProjection,
) -> f64 {
    let mut best_distance = f64::INFINITY;
    for segment in coords.windows(2) {
        let (_, distance) = project_point_to_segment_xy(
            point_xy,
            projection.project(segment[0]),
            projection.project(segment[1]),
        );
        if distance < best_distance {
            best_distance = distance;
        }
    }
    best_distance
}

pub(super) struct StationAnchorIndex<'a> {
    pub projection: &'a LocalProjection,
    pub anchor_rtree: &'a RTree<MetricPointEntry>,
    pub anchors: &'a [StationAnchor],
    pub stop_area_links: &'a FastHashMap<OsmId, Vec<OsmId>>,
    pub anchor_name_by_osm: &'a FastHashMap<OsmId, String>,
    pub osm_overrides: &'a OsmOverrides,
    pub region_hooks: &'a dyn RegionHooks,
}

impl StationAnchorIndex<'_> {
    pub(super) fn resolve(
        &self,
        point: [f64; 2],
        feature_name: Option<&str>,
        osm_id: Option<OsmId>,
        radius_m: f64,
    ) -> Option<String> {
        if let Some(id) = osm_id
            && let Some(forced) = self.osm_overrides.station_name_override(id)
        {
            return Some(forced.to_string());
        }
        if let Some(id) = osm_id
            && let Some(linked) = self.stop_area_links.get(&id)
        {
            for &member in linked {
                if let Some(name) = self.anchor_name_by_osm.get(&member) {
                    return Some(name.clone());
                }
            }
        }

        let query_xy = self.projection.project(point);
        let search_radius = radius_m * self.projection.search_radius_factor(point[1]);
        let radius_squared = search_radius * search_radius;
        let mut best: Option<(f64, &str)> = None;
        for entry in self
            .anchor_rtree
            .nearest_neighbor_iter_with_distance_2(&query_xy)
        {
            if entry.1 > radius_squared {
                break;
            }
            let anchor = &self.anchors[entry.0.index];
            let distance_m = distance_meters(point, anchor.point);
            if distance_m > radius_m {
                continue;
            }
            let score = self
                .region_hooks
                .score_station_anchor(feature_name, &anchor.name, distance_m);
            if score > radius_m {
                continue;
            }
            if best.is_none_or(|(best_score, _)| score < best_score) {
                best = Some((score, anchor.name.as_str()));
            }
        }
        best.map(|(_, name)| name.to_string())
    }
}
