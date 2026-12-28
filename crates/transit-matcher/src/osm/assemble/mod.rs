mod anchors;
mod lookup;
mod types;

use rstar::{AABB, RTree};
use transit_registry::platforms::PlatformModes;
use transit_registry::stations::{
    ExitAttachment, StationBuilding, StationExit, StationPassage, StationTrack,
};
use transit_registry::{OsmId, ShapeGeom, TransitMode};

use crate::config::{MatchConfig, NamePolicy, OsmOverrides, RegionHooks};
use crate::fast_hash::{FastHashMap, FastHashSet};
use crate::geo::{BoundingBox, LocalProjection, point_to_shape_distance_meters, shape_center};

use super::pbf::{ExtractedOsm, MultipolygonKind, resolve_multipolygon_shapes};
use anchors::{
    StationAnchor, StationAnchorIndex, min_distance_to_polyline_xy, resolve_way_coords,
    shape_metric_aabb,
};
pub use types::{
    MetricAabbEntry, MetricPointEntry, OsmData, OsmFeatureRef, OsmPlatform, OsmStationNode,
    OsmStopNode, OsmTrackWay,
};

struct LinkedPlatformRef {
    osm_id: i64,
    ref_code: Option<String>,
}

/// Assembles extracted PBF data into metric-projected R-Trees, station anatomy, track-platform
/// links, and lookup tables.
pub(crate) fn assemble_osm_data(
    extracted: ExtractedOsm,
    bbox: BoundingBox,
    config: &MatchConfig,
    osm_overrides: &OsmOverrides,
    station_names: &NamePolicy,
    region_hooks: &dyn RegionHooks,
) -> OsmData {
    let projection = LocalProjection::from_bounding_box(bbox);
    let filter_bbox = bbox.expand(0.05);

    let mode_ways = assemble_track_ways(&extracted, filter_bbox, osm_overrides);
    let stop_area_count = extracted.stop_areas.len();
    let stop_area_links = build_stop_area_links(&extracted);

    let mut anchor_name_by_osm: FastHashMap<OsmId, String> = FastHashMap::default();
    let mut anchors: Vec<StationAnchor> = Vec::new();

    let station_nodes = assemble_station_nodes(
        &extracted,
        filter_bbox,
        osm_overrides,
        station_names,
        &mut anchor_name_by_osm,
        &mut anchors,
    );
    let stop_nodes = assemble_stop_nodes(&extracted, filter_bbox, osm_overrides, station_names);
    let (buildings, mut platforms, typed_passages) = assemble_structures_and_platforms(
        &extracted,
        filter_bbox,
        osm_overrides,
        station_names,
        &mut anchor_name_by_osm,
        &mut anchors,
    );

    let anchor_entries: Vec<MetricPointEntry> = anchors
        .iter()
        .enumerate()
        .map(|(index, anchor)| MetricPointEntry {
            xy: projection.project(anchor.point),
            index,
        })
        .collect();
    let anchor_rtree = RTree::bulk_load(anchor_entries);

    let anchor_index = StationAnchorIndex {
        projection: &projection,
        anchor_rtree: &anchor_rtree,
        anchors: &anchors,
        stop_area_links: &stop_area_links,
        anchor_name_by_osm: &anchor_name_by_osm,
        osm_overrides,
        region_hooks,
    };

    let station_tracks = link_platforms_and_tracks(
        &mut platforms,
        &mode_ways,
        &projection,
        &anchor_index,
        config,
        station_names,
    );

    let (passages, exits) = filter_passages_and_exits(
        typed_passages,
        &extracted,
        filter_bbox,
        &anchor_index,
        config.station_anatomy.passage_radius_m,
    );

    let station_node_rtree = RTree::bulk_load(
        station_nodes
            .iter()
            .enumerate()
            .map(|(index, station)| MetricPointEntry {
                xy: projection.project(station.point),
                index,
            })
            .collect(),
    );
    let stop_node_rtree = RTree::bulk_load(
        stop_nodes
            .iter()
            .enumerate()
            .map(|(index, stop_node)| MetricPointEntry {
                xy: projection.project(stop_node.point),
                index,
            })
            .collect(),
    );
    let platform_rtree = RTree::bulk_load(
        platforms
            .iter()
            .enumerate()
            .map(|(index, platform)| MetricAabbEntry {
                envelope: shape_metric_aabb(&platform.geometry, &projection),
                index,
            })
            .collect(),
    );

    let (osm_id_index, tag_index) = build_lookup_indices(&station_nodes, &platforms, &stop_nodes);

    OsmData {
        projection,
        bbox,
        station_names_policy: station_names.name.clone(),
        mode_ways,
        station_nodes,
        stop_nodes,
        platforms,
        buildings,
        passages,
        exits,
        station_tracks,
        stop_area_count,
        stop_area_links,
        station_node_rtree,
        stop_node_rtree,
        platform_rtree,
        osm_id_index,
        tag_index,
    }
}

fn assemble_track_ways(
    extracted: &ExtractedOsm,
    filter_bbox: BoundingBox,
    osm_overrides: &OsmOverrides,
) -> FastHashMap<TransitMode, Vec<OsmTrackWay>> {
    let mut mode_ways: FastHashMap<TransitMode, Vec<OsmTrackWay>> = FastHashMap::default();
    let mut seen_track_ways: FastHashSet<(TransitMode, i64)> = FastHashSet::default();
    for raw in &extracted.track_ways {
        if !seen_track_ways.insert((raw.mode, raw.way_id)) {
            continue;
        }
        if osm_overrides.is_way_ignored(raw.way_id) {
            continue;
        }
        let Some(coords) = resolve_way_coords(&raw.node_ids, &extracted.coords) else {
            continue;
        };
        if !coords.iter().any(|coord| filter_bbox.contains(coord[0], coord[1])) {
            continue;
        }
        let dir = osm_overrides.way_dir_override(raw.way_id).unwrap_or(raw.dir);
        mode_ways.entry(raw.mode).or_default().push(OsmTrackWay {
            way_id: raw.way_id,
            mode: raw.mode,
            dir,
            name: raw.name.clone(),
            track_ref: raw.track_ref.clone(),
            node_ids: raw.node_ids.clone(),
            coords,
        });
    }
    mode_ways
}

fn build_stop_area_links(extracted: &ExtractedOsm) -> FastHashMap<OsmId, Vec<OsmId>> {
    let mut stop_area_links: FastHashMap<OsmId, Vec<OsmId>> = FastHashMap::default();
    for area in &extracted.stop_areas {
        for &member_a in &area.members {
            let linked = stop_area_links.entry(member_a).or_default();
            for &member_b in &area.members {
                if member_a != member_b && !linked.contains(&member_b) {
                    linked.push(member_b);
                }
            }
        }
    }
    stop_area_links
}

fn assemble_station_nodes(
    extracted: &ExtractedOsm,
    filter_bbox: BoundingBox,
    osm_overrides: &OsmOverrides,
    station_names: &NamePolicy,
    anchor_name_by_osm: &mut FastHashMap<OsmId, String>,
    anchors: &mut Vec<StationAnchor>,
) -> Vec<OsmStationNode> {
    let mut seen_stations: FastHashSet<OsmId> = FastHashSet::default();
    let mut station_nodes = Vec::new();

    for raw in &extracted.station_nodes {
        if !filter_bbox.contains(raw.point[0], raw.point[1]) || !seen_stations.insert(raw.osm_id) {
            continue;
        }
        let name = osm_overrides
            .station_name_override(raw.osm_id)
            .map(str::to_string)
            .unwrap_or_else(|| raw.name.clone());
        let normalized_name = station_names.normalize_station_name(&name);
        anchor_name_by_osm.insert(raw.osm_id, name.clone());
        anchors.push(StationAnchor {
            name: name.clone(),
            point: raw.point,
        });
        station_nodes.push(OsmStationNode {
            osm_id: raw.osm_id,
            point: raw.point,
            name,
            normalized_name,
            level: raw.level.clone(),
            layer: raw.layer,
            modes: raw.modes,
            extra_tags: raw.extra_tags.clone(),
        });
    }

    station_nodes
}

fn assemble_stop_nodes(
    extracted: &ExtractedOsm,
    filter_bbox: BoundingBox,
    osm_overrides: &OsmOverrides,
    station_names: &NamePolicy,
) -> Vec<OsmStopNode> {
    let mut seen_stops: FastHashSet<OsmId> = FastHashSet::default();
    let mut stop_nodes = Vec::new();
    for raw in &extracted.stop_nodes {
        if !filter_bbox.contains(raw.point[0], raw.point[1]) || !seen_stops.insert(raw.osm_id) {
            continue;
        }
        let modes = osm_overrides
            .platform_modes_override(raw.osm_id)
            .unwrap_or(raw.modes);
        let normalized_name = raw
            .name
            .as_deref()
            .map(|name| station_names.normalize_stop_name(name))
            .unwrap_or_default();
        stop_nodes.push(OsmStopNode {
            osm_id: raw.osm_id,
            point: raw.point,
            name: raw.name.clone(),
            normalized_name,
            ref_code: raw.ref_code.clone(),
            level: raw.level.clone(),
            layer: raw.layer,
            modes,
            extra_tags: raw.extra_tags.clone(),
        });
    }
    stop_nodes
}

fn assemble_structures_and_platforms(
    extracted: &ExtractedOsm,
    filter_bbox: BoundingBox,
    osm_overrides: &OsmOverrides,
    station_names: &NamePolicy,
    anchor_name_by_osm: &mut FastHashMap<OsmId, String>,
    anchors: &mut Vec<StationAnchor>,
) -> (
    Vec<StationBuilding>,
    Vec<OsmPlatform>,
    Vec<(OsmId, StationPassage)>,
) {
    let mut buildings = Vec::new();
    let mut seen_buildings: FastHashSet<OsmId> = FastHashSet::default();
    for raw in &extracted.building_ways {
        if !seen_buildings.insert(OsmId::Way(raw.osm_id)) {
            continue;
        }
        let Some(mut coords) = resolve_way_coords(&raw.node_ids, &extracted.coords) else {
            continue;
        };
        if !coords.iter().any(|coord| filter_bbox.contains(coord[0], coord[1])) {
            continue;
        }
        let geometry = if coords.len() >= 4 && coords.first() == coords.last() {
            ShapeGeom::Polygon(vec![coords])
        } else if coords.len() >= 3 {
            coords.push(coords[0]);
            ShapeGeom::Polygon(vec![coords])
        } else {
            ShapeGeom::LineString(coords)
        };
        if let Some(ref building_name) = raw.name {
            let center = shape_center(&geometry);
            anchor_name_by_osm.insert(OsmId::Way(raw.osm_id), building_name.clone());
            anchors.push(StationAnchor {
                name: building_name.clone(),
                point: center,
            });
        }
        buildings.push(StationBuilding {
            osm_id: raw.osm_id,
            geometry,
            name: raw.name.clone(),
            building_type: raw.building_type.clone(),
            level: raw.level.clone(),
            wheelchair: raw.wheelchair.clone(),
        });
    }

    let mut platforms = Vec::new();
    let mut seen_platform_ways: FastHashSet<OsmId> = FastHashSet::default();
    for raw in &extracted.platform_ways {
        if !seen_platform_ways.insert(raw.osm_id) {
            continue;
        }
        let Some(coords) = resolve_way_coords(&raw.node_ids, &extracted.coords) else {
            continue;
        };
        if !coords.iter().any(|coord| filter_bbox.contains(coord[0], coord[1])) {
            continue;
        }
        let mut tags = raw.tags.clone();
        let mut explicit_mode = raw.explicit_mode;
        if let Some(overridden) = osm_overrides.platform_modes_override(raw.osm_id) {
            tags.platform_modes = overridden;
            explicit_mode = true;
        }
        let geometry = if raw.is_area && coords.len() >= 4 && coords.first() == coords.last() {
            ShapeGeom::Polygon(vec![coords])
        } else {
            ShapeGeom::LineString(coords)
        };
        let center = shape_center(&geometry);
        let normalized_name = tags
            .name
            .as_deref()
            .map(|name| station_names.normalize_stop_name(name))
            .unwrap_or_default();
        platforms.push(OsmPlatform {
            osm_id: raw.osm_id,
            geometry,
            center,
            inner_holes: 0,
            tags,
            explicit_mode,
            normalized_name,
            station_name: None,
            normalized_station_name: String::new(),
            track_refs: Vec::new(),
            track_way_ids: Vec::new(),
            extra_tags: raw.extra_tags.clone(),
        });
    }

    let mut typed_passages = Vec::new();
    let mut seen_relations: FastHashSet<i64> = FastHashSet::default();
    for multipolygon in &extracted.multipolygons {
        if !seen_relations.insert(multipolygon.rel_id) {
            continue;
        }
        let resolved = resolve_multipolygon_shapes(
            &multipolygon.outer_way_ids,
            &multipolygon.inner_way_ids,
            &extracted.mp_member_ways,
            &extracted.coords,
        );
        let platform_override = if matches!(multipolygon.kind, MultipolygonKind::Platform { .. }) {
            osm_overrides.platform_modes_override(OsmId::Relation(multipolygon.rel_id))
        } else {
            None
        };
        for (geometry, inner_holes) in resolved {
            let center = shape_center(&geometry);
            if !filter_bbox.contains(center[0], center[1]) {
                continue;
            }
            match &multipolygon.kind {
                MultipolygonKind::Platform {
                    tags,
                    explicit_mode,
                    extra_tags,
                } => {
                    let mut platform_tags = tags.clone();
                    let mut is_explicit = *explicit_mode;
                    if let Some(overridden) = platform_override {
                        platform_tags.platform_modes = overridden;
                        is_explicit = true;
                    }
                    let normalized_name = platform_tags
                        .name
                        .as_deref()
                        .map(|name| station_names.normalize_stop_name(name))
                        .unwrap_or_default();
                    platforms.push(OsmPlatform {
                        osm_id: OsmId::Relation(multipolygon.rel_id),
                        geometry,
                        center,
                        inner_holes,
                        tags: platform_tags,
                        explicit_mode: is_explicit,
                        normalized_name,
                        station_name: None,
                        normalized_station_name: String::new(),
                        track_refs: Vec::new(),
                        track_way_ids: Vec::new(),
                        extra_tags: extra_tags.clone(),
                    });
                }
                MultipolygonKind::Building {
                    name,
                    building_type,
                    level,
                    wheelchair,
                } => {
                    if let Some(building_name) = name {
                        anchor_name_by_osm
                            .insert(OsmId::Relation(multipolygon.rel_id), building_name.clone());
                        anchors.push(StationAnchor {
                            name: building_name.clone(),
                            point: center,
                        });
                    }
                    buildings.push(StationBuilding {
                        osm_id: multipolygon.rel_id,
                        geometry,
                        name: name.clone(),
                        building_type: building_type.clone(),
                        level: level.clone(),
                        wheelchair: wheelchair.clone(),
                    });
                }
                MultipolygonKind::Passage {
                    passage_type,
                    name,
                    level,
                    layer,
                } => {
                    typed_passages.push((
                        OsmId::Relation(multipolygon.rel_id),
                        StationPassage {
                            osm_id: multipolygon.rel_id,
                            passage_type: *passage_type,
                            geometry,
                            name: name.clone(),
                            level: level.clone(),
                            layer: *layer,
                            station_name: None,
                        },
                    ));
                }
            }
        }
    }

    let mut seen_passages: FastHashSet<i64> = FastHashSet::default();
    for raw in &extracted.passage_ways {
        if !seen_passages.insert(raw.osm_id) {
            continue;
        }
        let Some(coords) = resolve_way_coords(&raw.node_ids, &extracted.coords) else {
            continue;
        };
        if !coords.iter().any(|coord| filter_bbox.contains(coord[0], coord[1])) {
            continue;
        }
        let geometry = if raw.is_area && coords.len() >= 4 && coords.first() == coords.last() {
            ShapeGeom::Polygon(vec![coords])
        } else {
            ShapeGeom::LineString(coords)
        };
        typed_passages.push((
            OsmId::Way(raw.osm_id),
            StationPassage {
                osm_id: raw.osm_id,
                passage_type: raw.passage_type,
                geometry,
                name: raw.name.clone(),
                level: raw.level.clone(),
                layer: raw.layer,
                station_name: None,
            },
        ));
    }

    (buildings, platforms, typed_passages)
}

fn link_platforms_and_tracks(
    platforms: &mut [OsmPlatform],
    mode_ways: &FastHashMap<TransitMode, Vec<OsmTrackWay>>,
    projection: &LocalProjection,
    anchor_index: &StationAnchorIndex<'_>,
    config: &MatchConfig,
    station_names: &NamePolicy,
) -> Vec<StationTrack> {
    let mut rail_ways_flat: Vec<(TransitMode, usize)> = Vec::new();
    let mut rail_way_aabbs: Vec<MetricAabbEntry> = Vec::new();
    for (&mode, ways) in mode_ways {
        if !mode.is_rail_like() {
            continue;
        }
        for (way_index, way) in ways.iter().enumerate() {
            let mut way_bbox = BoundingBox::empty();
            for &coord in &way.coords {
                way_bbox.include(coord);
            }
            let min_xy = projection.project([way_bbox.min_lng, way_bbox.min_lat]);
            let max_xy = projection.project([way_bbox.max_lng, way_bbox.max_lat]);
            let flat_index = rail_ways_flat.len();
            rail_ways_flat.push((mode, way_index));
            rail_way_aabbs.push(MetricAabbEntry {
                envelope: AABB::from_corners(
                    [min_xy[0].min(max_xy[0]), min_xy[1].min(max_xy[1])],
                    [min_xy[0].max(max_xy[0]), min_xy[1].max(max_xy[1])],
                ),
                index: flat_index,
            });
        }
    }
    let rail_way_rtree = RTree::bulk_load(rail_way_aabbs);

    let track_radius = config.station_anatomy.station_track_radius_m;
    let tram_reclass_radius = config.station_anatomy.untagged_tram_platform_radius_m;
    let search_radius = track_radius.max(tram_reclass_radius);
    let mut track_to_platforms: FastHashMap<(TransitMode, usize), Vec<LinkedPlatformRef>> =
        FastHashMap::default();

    for platform in platforms.iter_mut() {
        let platform_aabb = shape_metric_aabb(&platform.geometry, projection);
        let pad_x = search_radius * projection.search_radius_factor(platform.center[1]);
        let expanded = AABB::from_corners(
            [
                platform_aabb.lower()[0] - pad_x,
                platform_aabb.lower()[1] - search_radius,
            ],
            [
                platform_aabb.upper()[0] + pad_x,
                platform_aabb.upper()[1] + search_radius,
            ],
        );

        let mut near_tram = false;
        let mut near_heavy_rail = false;
        let center_xy = projection.project(platform.center);
        let platform_raw_id = match platform.osm_id {
            OsmId::Way(id) | OsmId::Relation(id) | OsmId::Node(id) => id,
        };

        for hit in rail_way_rtree.locate_in_envelope_intersecting(&expanded) {
            let (mode, way_index) = rail_ways_flat[hit.index];
            let way = &mode_ways[&mode][way_index];
            let mut min_distance = min_distance_to_polyline_xy(center_xy, &way.coords, projection);
            if min_distance > search_radius {
                for &point in &way.coords {
                    let distance = point_to_shape_distance_meters(point, &platform.geometry);
                    if distance < min_distance {
                        min_distance = distance;
                    }
                    if min_distance <= track_radius {
                        break;
                    }
                }
            }
            if min_distance <= tram_reclass_radius && mode == TransitMode::Tram {
                near_tram = true;
            }
            if min_distance <= track_radius && matches!(mode, TransitMode::Rail | TransitMode::Subway)
            {
                near_heavy_rail = true;
            }
            if min_distance <= track_radius {
                if !platform.track_way_ids.contains(&way.way_id) {
                    platform.track_way_ids.push(way.way_id);
                }
                if let Some(ref track_ref) = way.track_ref
                    && !platform.track_refs.contains(track_ref)
                {
                    platform.track_refs.push(track_ref.clone());
                }
                track_to_platforms
                    .entry((mode, way_index))
                    .or_default()
                    .push(LinkedPlatformRef {
                        osm_id: platform_raw_id,
                        ref_code: platform.tags.ref_code.clone(),
                    });
            }
        }

        if !platform.explicit_mode
            && platform.tags.platform_modes == PlatformModes::RAIL
            && near_tram
            && !near_heavy_rail
        {
            platform.tags.platform_modes = PlatformModes::TRAM;
        }

        let eligible_station = platform.tags.platform_modes.intersects(
            PlatformModes::RAIL
                | PlatformModes::SUBWAY
                | PlatformModes::LIGHT_RAIL
                | PlatformModes::MONORAIL
                | PlatformModes::FUNICULAR
                | PlatformModes::FERRY
                | PlatformModes::AERIALWAY,
        );
        if eligible_station {
            let station_name = anchor_index.resolve(
                platform.center,
                platform.tags.name.as_deref(),
                Some(platform.osm_id),
                config.station_anatomy.station_name_radius_m,
            );
            if let Some(name) = station_name {
                platform.normalized_station_name = station_names.normalize_station_name(&name);
                platform.station_name = Some(name);
            }
        }
    }

    let mut station_tracks = Vec::with_capacity(track_to_platforms.len());
    for ((mode, way_index), linked_platforms) in track_to_platforms {
        let way = &mode_ways[&mode][way_index];
        let midpoint = way.coords[way.coords.len() / 2];
        let station_name = anchor_index.resolve(
            midpoint,
            way.name.as_deref(),
            Some(OsmId::Way(way.way_id)),
            config.station_anatomy.station_name_radius_m,
        );
        let mut platform_osm_ids = Vec::new();
        let mut platform_refs = Vec::new();
        for linked in linked_platforms {
            if !platform_osm_ids.contains(&linked.osm_id) {
                platform_osm_ids.push(linked.osm_id);
            }
            if let Some(ref_code) = linked.ref_code
                && !platform_refs.contains(&ref_code)
            {
                platform_refs.push(ref_code);
            }
        }
        station_tracks.push(StationTrack {
            osm_way_id: way.way_id,
            mode,
            track_ref: way.track_ref.clone(),
            oneway: way.dir,
            station_name,
            platform_refs,
            platform_osm_ids,
            coordinates: way.coords.clone(),
        });
    }

    station_tracks
}

fn filter_passages_and_exits(
    typed_passages: Vec<(OsmId, StationPassage)>,
    extracted: &ExtractedOsm,
    filter_bbox: BoundingBox,
    anchor_index: &StationAnchorIndex<'_>,
    passage_radius_m: f64,
) -> (Vec<StationPassage>, Vec<StationExit>) {
    let mut passages = Vec::new();
    for (typed_id, mut passage) in typed_passages {
        let center = shape_center(&passage.geometry);
        passage.station_name = anchor_index.resolve(
            center,
            passage.name.as_deref(),
            Some(typed_id),
            passage_radius_m,
        );
        if passage.station_name.is_some() {
            passages.push(passage);
        }
    }

    let mut exits = Vec::new();
    let mut seen_exits: FastHashSet<i64> = FastHashSet::default();
    for raw in &extracted.exit_nodes {
        if !filter_bbox.contains(raw.point[0], raw.point[1]) || !seen_exits.insert(raw.osm_id) {
            continue;
        }
        let station_name = anchor_index.resolve(
            raw.point,
            raw.name.as_deref(),
            Some(OsmId::Node(raw.osm_id)),
            passage_radius_m,
        );
        if station_name.is_some()
            || matches!(
                raw.attached_to,
                ExitAttachment::SubwayEntrance | ExitAttachment::PtEntrance
            )
        {
            exits.push(StationExit {
                osm_id: raw.osm_id,
                point: raw.point,
                name: raw.name.clone(),
                ref_code: raw.ref_code.clone(),
                entrance: raw.entrance.clone(),
                level: raw.level.clone(),
                wheelchair: raw.wheelchair.clone(),
                station_name,
                attached_to: raw.attached_to,
            });
        }
    }

    (passages, exits)
}

type LookupIndices = (
    FastHashMap<OsmId, OsmFeatureRef>,
    FastHashMap<(String, String), Vec<OsmFeatureRef>>,
);

fn build_lookup_indices(
    station_nodes: &[OsmStationNode],
    platforms: &[OsmPlatform],
    stop_nodes: &[OsmStopNode],
) -> LookupIndices {
    let mut osm_id_index: FastHashMap<OsmId, OsmFeatureRef> = FastHashMap::default();
    let mut tag_index: FastHashMap<(String, String), Vec<OsmFeatureRef>> = FastHashMap::default();

    for (index, station) in station_nodes.iter().enumerate() {
        let feature_ref = OsmFeatureRef::StationNode(index);
        osm_id_index.insert(station.osm_id, feature_ref);
        for (key, value) in &station.extra_tags {
            tag_index
                .entry((key.clone(), value.to_ascii_lowercase()))
                .or_default()
                .push(feature_ref);
        }
    }
    for (index, platform) in platforms.iter().enumerate() {
        let feature_ref = OsmFeatureRef::Platform(index);
        osm_id_index.entry(platform.osm_id).or_insert(feature_ref);
        for (key, value) in &platform.extra_tags {
            tag_index
                .entry((key.clone(), value.to_ascii_lowercase()))
                .or_default()
                .push(feature_ref);
        }
    }
    for (index, stop_node) in stop_nodes.iter().enumerate() {
        let feature_ref = OsmFeatureRef::StopNode(index);
        osm_id_index.entry(stop_node.osm_id).or_insert(feature_ref);
        for (key, value) in &stop_node.extra_tags {
            tag_index
                .entry((key.clone(), value.to_ascii_lowercase()))
                .or_default()
                .push(feature_ref);
        }
    }

    (osm_id_index, tag_index)
}

#[cfg(test)]
mod tests {
    use transit_registry::platforms::PlatformTags;

    use super::*;
    use crate::config::OsmLookupView;
    use crate::config::hooks::DEFAULT_REGION_HOOKS;
    use crate::geo::distance_meters;
    use crate::osm::pbf::{CompactCoord, RawPlatformWay};
    use crate::profiles::names;

    #[test]
    fn metric_platform_aabb_finds_long_platform_at_high_latitude_without_centroid_miss() {
        let mut extracted = ExtractedOsm::default();
        let insert_point = |map: &mut FastHashMap<i64, (i32, i32)>, id: i64, lng: f64, lat: f64| {
            let coord = CompactCoord::from_wgs84(id, lng, lat);
            map.insert(id, (coord.lng_e7, coord.lat_e7));
        };
        insert_point(&mut extracted.coords, 1, 24.9410, 60.1700);
        insert_point(&mut extracted.coords, 2, 24.9411, 60.1700);
        insert_point(&mut extracted.coords, 3, 24.9411, 60.1736);
        insert_point(&mut extracted.coords, 4, 24.9410, 60.1736);

        extracted.platform_ways.push(RawPlatformWay {
            osm_id: OsmId::Way(9001),
            node_ids: vec![1, 2, 3, 4, 1],
            is_area: true,
            tags: PlatformTags {
                name: Some("Raide 5".into()),
                ref_code: Some("5".into()),
                level: None,
                layer: None,
                location: None,
                covered: None,
                wheelchair: None,
                tactile_paving: None,
                surface: None,
                platform_modes: PlatformModes::RAIL,
            },
            explicit_mode: true,
            extra_tags: vec![("ref:HSL".into(), "H0005".into())],
        });

        let bbox = BoundingBox {
            min_lng: 24.93,
            min_lat: 60.16,
            max_lng: 24.95,
            max_lat: 60.18,
        };
        let config = MatchConfig::default();
        let osm = assemble_osm_data(
            extracted,
            bbox,
            &config,
            &OsmOverrides::default(),
            &names::finnish(),
            &DEFAULT_REGION_HOOKS,
        );

        let north_tip = [24.94105, 60.17355];
        assert!(distance_meters(north_tip, osm.platforms[0].center) > 150.0);

        let matched = osm
            .find_platform_by_ref_or_name(north_tip, TransitMode::Rail, "5", 80.0, &config)
            .expect("AABB R-Tree must find 400m platform from its tip");
        assert_eq!(matched.osm_id, Some(OsmId::Way(9001)));
        assert!(matched.snap_distance_m < 1.0);

        let tag_hit = osm
            .find_by_tag(north_tip, TransitMode::Rail, "ref:HSL", "H0005", 80.0, &config)
            .expect("ref:HSL lookup must succeed");
        assert_eq!(tag_hit.osm_id, Some(OsmId::Way(9001)));
    }
}
