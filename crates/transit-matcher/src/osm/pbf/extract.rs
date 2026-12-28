use osmpbf::RelMemberType;
use transit_registry::osm_tags::{Wheelchair, parse_osm_layer};
use transit_registry::platforms::PlatformModes;
use transit_registry::{OsmId, TransitMode};

use crate::config::{MatchConfig, OsmOverrides};
use crate::fast_hash::FastHashSet;

use super::super::tags::{
    build_platform_tags, classify_building, classify_exit, classify_passage, extract_extra_tags,
    has_bus_or_psv_access, is_excluded_service_road, is_platform_tags, is_station_node_tags,
    is_stop_node_tags, parse_platform_modes, parse_rail_way_dir, parse_road_way_dir,
};
use super::raw_types::{
    ExtractedOsm, MultipolygonKind, RawBuildingWay, RawExitNode, RawMultipolygon, RawPassageWay,
    RawPlatformWay, RawStationNode, RawStopArea, RawStopNode, RawTrackWay,
};

#[derive(Default)]
pub(super) struct Pass1BatchOutput {
    pub first_way_offset: Option<u64>,
    pub has_ways_or_relations: bool,
    pub extracted: ExtractedOsm,
    pub rail_capture: Option<ExtractedOsm>,
}

pub(super) fn process_tagged_node(
    id: i64,
    point: [f64; 2],
    tags: &[(&str, &str)],
    in_bbox: bool,
    capture_rail: bool,
    local: &mut Pass1BatchOutput,
) {
    if tags.is_empty() || (!in_bbox && !capture_rail) {
        return;
    }
    let extracted = &mut local.extracted;
    let rail_capture = &mut local.rail_capture;
    let [lng, lat] = point;

    let is_station = is_station_node_tags(tags.iter().copied());
    let is_stop = is_stop_node_tags(tags.iter().copied());
    let exit_kind = classify_exit(tags.iter().copied());

    if !is_station && !is_stop && exit_kind.is_none() {
        return;
    }

    let mut name: Option<String> = None;
    let mut ref_code: Option<String> = None;
    let mut local_ref: Option<String> = None;
    let mut level: Option<String> = None;
    let mut layer: Option<i8> = None;
    let mut wheelchair: Option<Wheelchair> = None;

    for &(key, value) in tags {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            continue;
        }
        match key {
            "name" => name = Some(trimmed.to_string()),
            "ref" => ref_code = Some(trimmed.to_string()),
            "local_ref" => local_ref = Some(trimmed.to_string()),
            "level" => level = Some(trimmed.to_string()),
            "layer" => layer = parse_osm_layer(trimmed),
            "wheelchair" => wheelchair = Some(Wheelchair::from_osm(trimmed)),
            _ => {}
        }
    }

    let (modes, _) = parse_platform_modes(tags.iter().copied());
    let extra_tags = extract_extra_tags(tags.iter().copied());

    if is_station
        && let Some(ref station_name) = name
    {
        let node = RawStationNode {
            osm_id: OsmId::Node(id),
            point: [lng, lat],
            name: station_name.clone(),
            level: level.clone(),
            layer,
            modes,
            extra_tags: extra_tags.clone(),
        };
        if in_bbox {
            extracted.station_nodes.push(node.clone());
        }
        if let Some(capture) = rail_capture.as_mut() {
            capture.station_nodes.push(node);
        }
    }

    if is_stop {
        let node = RawStopNode {
            osm_id: OsmId::Node(id),
            point: [lng, lat],
            name: name.clone(),
            ref_code: local_ref.clone().or_else(|| ref_code.clone()),
            level: level.clone(),
            layer,
            modes,
            extra_tags,
        };
        if in_bbox {
            extracted.stop_nodes.push(node.clone());
        }
        if let Some(capture) = rail_capture.as_mut()
            && (modes.intersects(PlatformModes::ANY_RAIL) || modes.is_empty())
        {
            capture.stop_nodes.push(node);
        }
    }

    if let Some((entrance, attached_to)) = exit_kind {
        let exit = RawExitNode {
            osm_id: id,
            point: [lng, lat],
            name,
            ref_code: local_ref.or(ref_code),
            entrance,
            level,
            wheelchair,
            attached_to,
        };
        if in_bbox {
            extracted.exit_nodes.push(exit.clone());
        }
        if let Some(capture) = rail_capture.as_mut() {
            capture.exit_nodes.push(exit);
        }
    }
}

pub(super) fn process_way(
    way: &osmpbf::Way<'_>,
    tags: &[(&str, &str)],
    config: &MatchConfig,
    rail_config: Option<&MatchConfig>,
    local: &mut Pass1BatchOutput,
) {
    let way_id = way.id();
    let extracted = &mut local.extracted;
    let rail_capture = &mut local.rail_capture;

    let mut railway: Option<&str> = None;
    let mut highway: Option<&str> = None;
    let mut name: Option<String> = None;
    let mut track_ref: Option<String> = None;
    let mut area_tag: Option<&str> = None;
    let mut level: Option<String> = None;
    let mut layer: Option<i8> = None;
    let mut wheelchair: Option<Wheelchair> = None;
    let mut service_tag: Option<&str> = None;

    for &(key, value) in tags {
        let trimmed = value.trim();
        match key {
            "railway" => railway = Some(trimmed),
            "highway" => highway = Some(trimmed),
            "name" if !trimmed.is_empty() => name = Some(trimmed.to_string()),
            "railway:track_ref" if !trimmed.is_empty() => track_ref = Some(trimmed.to_string()),
            "local_ref" if track_ref.is_none() && !trimmed.is_empty() => {
                track_ref = Some(trimmed.to_string());
            }
            "area" => area_tag = Some(trimmed),
            "level" if !trimmed.is_empty() => level = Some(trimmed.to_string()),
            "layer" => layer = parse_osm_layer(trimmed),
            "wheelchair" if !trimmed.is_empty() => wheelchair = Some(Wheelchair::from_osm(trimmed)),
            "service" => service_tag = Some(trimmed),
            _ => {}
        }
    }

    let operational_rail = railway.filter(|_| !matches!(service_tag, Some("yard" | "spur")));
    let rail_mode_main = operational_rail.and_then(|value| config.osm_railway_mode(value));
    let rail_mode_capture = operational_rail.and_then(|value| {
        rail_config
            .and_then(|rail_cfg| rail_cfg.osm_railway_mode(value))
            .filter(|mode| mode.is_rail_like())
    });

    let keep_bus_way = highway.is_some_and(|highway_value| {
        let bus_access = has_bus_or_psv_access(tags.iter().copied());
        config.osm_highway_matches_bus(highway_value, bus_access)
            && !is_excluded_service_road(highway_value, bus_access, tags.iter().copied())
    });
    let is_platform = is_platform_tags(tags.iter().copied());
    let building_type = classify_building(tags.iter().copied());
    let passage_type = classify_passage(tags.iter().copied());

    if rail_mode_main.is_none()
        && rail_mode_capture.is_none()
        && !keep_bus_way
        && !is_platform
        && building_type.is_none()
        && passage_type.is_none()
    {
        return;
    }

    let node_ids: Vec<i64> = way.refs().collect();
    if node_ids.len() < 2 {
        return;
    }

    let no_overrides = OsmOverrides::default();

    if rail_mode_main.is_some() || rail_mode_capture.is_some() {
        let dir = parse_rail_way_dir(way_id, tags.iter().copied(), &no_overrides);
        if let Some(mode) = rail_mode_main {
            extracted.track_ways.push(RawTrackWay {
                way_id,
                mode,
                dir,
                name: name.clone(),
                track_ref: track_ref.clone(),
                node_ids: node_ids.clone(),
            });
        }
        if let (Some(capture), Some(mode)) = (rail_capture.as_mut(), rail_mode_capture) {
            capture.track_ways.push(RawTrackWay {
                way_id,
                mode,
                dir,
                name: name.clone(),
                track_ref: track_ref.clone(),
                node_ids: node_ids.clone(),
            });
        }
    }

    if keep_bus_way {
        let dir = parse_road_way_dir(way_id, tags.iter().copied(), &no_overrides);
        extracted.track_ways.push(RawTrackWay {
            way_id,
            mode: TransitMode::Bus,
            dir,
            name: name.clone(),
            track_ref: None,
            node_ids: node_ids.clone(),
        });
    }

    let is_closed = node_ids.len() >= 4 && node_ids.first() == node_ids.last();
    let is_area = area_tag == Some("yes") || (area_tag != Some("no") && is_closed);

    if is_platform {
        let osm_id = OsmId::Way(way_id);
        let (platform_tags, explicit_mode, extra_tags) =
            build_platform_tags(tags, osm_id, &no_overrides);
        let platform = RawPlatformWay {
            osm_id,
            node_ids: node_ids.clone(),
            is_area,
            tags: platform_tags,
            explicit_mode,
            extra_tags,
        };
        extracted.platform_ways.push(platform.clone());
        if let Some(capture) = rail_capture.as_mut() {
            capture.platform_ways.push(platform);
        }
    }

    if let Some(building_type) = building_type {
        let building = RawBuildingWay {
            osm_id: way_id,
            node_ids: node_ids.clone(),
            name: name.clone(),
            building_type,
            level: level.clone(),
            wheelchair: wheelchair.clone(),
        };
        extracted.building_ways.push(building.clone());
        if let Some(capture) = rail_capture.as_mut() {
            capture.building_ways.push(building);
        }
    }

    if let Some(passage_type) = passage_type {
        let passage = RawPassageWay {
            osm_id: way_id,
            node_ids,
            is_area,
            passage_type,
            name,
            level,
            layer,
        };
        extracted.passage_ways.push(passage.clone());
        if let Some(capture) = rail_capture.as_mut() {
            capture.passage_ways.push(passage);
        }
    }
}

pub(super) fn process_relation(
    relation: &osmpbf::Relation<'_>,
    extracted: &mut ExtractedOsm,
    rail_capture: &mut Option<ExtractedOsm>,
) {
    let tags: Vec<(&str, &str)> = relation.tags().collect();
    let mut relation_type: Option<&str> = None;
    let mut public_transport: Option<&str> = None;
    let mut name: Option<String> = None;
    let mut level: Option<String> = None;
    let mut layer: Option<i8> = None;
    let mut wheelchair: Option<Wheelchair> = None;

    for &(key, value) in &tags {
        let trimmed = value.trim();
        match key {
            "type" => relation_type = Some(trimmed),
            "public_transport" => public_transport = Some(trimmed),
            "name" if !trimmed.is_empty() => name = Some(trimmed.to_string()),
            "level" if !trimmed.is_empty() => level = Some(trimmed.to_string()),
            "layer" => layer = parse_osm_layer(trimmed),
            "wheelchair" if !trimmed.is_empty() => wheelchair = Some(Wheelchair::from_osm(trimmed)),
            _ => {}
        }
    }

    if public_transport == Some("stop_area") {
        let mut members = Vec::new();
        for member in relation.members() {
            let typed_id = match member.member_type {
                RelMemberType::Node => OsmId::Node(member.member_id),
                RelMemberType::Way => OsmId::Way(member.member_id),
                RelMemberType::Relation => OsmId::Relation(member.member_id),
            };
            members.push(typed_id);
        }
        if members.len() >= 2 {
            let stop_area = RawStopArea { members };
            extracted.stop_areas.push(stop_area.clone());
            if let Some(capture) = rail_capture.as_mut() {
                capture.stop_areas.push(stop_area);
            }
        }
        return;
    }

    if relation_type != Some("multipolygon") {
        return;
    }

    let no_overrides = OsmOverrides::default();
    let kind = if is_platform_tags(tags.iter().copied()) {
        let osm_id = OsmId::Relation(relation.id());
        let (platform_tags, explicit_mode, extra_tags) =
            build_platform_tags(&tags, osm_id, &no_overrides);
        Some(MultipolygonKind::Platform {
            tags: platform_tags,
            explicit_mode,
            extra_tags,
        })
    } else if let Some(building_type) = classify_building(tags.iter().copied()) {
        Some(MultipolygonKind::Building {
            name,
            building_type,
            level,
            wheelchair,
        })
    } else {
        classify_passage(tags.iter().copied()).map(|passage_type| MultipolygonKind::Passage {
            passage_type,
            name,
            level,
            layer,
        })
    };

    let Some(kind) = kind else {
        return;
    };

    let mut outer_way_ids = Vec::new();
    let mut inner_way_ids = Vec::new();
    for member in relation.members() {
        if member.member_type != RelMemberType::Way {
            continue;
        }
        let role = member.role().unwrap_or("");
        if role == "inner" {
            inner_way_ids.push(member.member_id);
        } else {
            outer_way_ids.push(member.member_id);
        }
    }
    if outer_way_ids.is_empty() {
        return;
    }

    let multipolygon = RawMultipolygon {
        rel_id: relation.id(),
        kind,
        outer_way_ids,
        inner_way_ids,
    };
    extracted.multipolygons.push(multipolygon.clone());
    if let Some(capture) = rail_capture.as_mut() {
        capture.multipolygons.push(multipolygon);
    }
}

pub(super) fn collect_needed_multipolygon_ways(
    extracted: &ExtractedOsm,
    needed_ways: &mut FastHashSet<i64>,
) {
    for multipolygon in &extracted.multipolygons {
        for &way_id in &multipolygon.outer_way_ids {
            needed_ways.insert(way_id);
        }
        for &way_id in &multipolygon.inner_way_ids {
            needed_ways.insert(way_id);
        }
    }
}

pub(super) fn collect_needed_nodes(extracted: &ExtractedOsm, needed_nodes: &mut FastHashSet<i64>) {
    for way in &extracted.track_ways {
        needed_nodes.extend(way.node_ids.iter().copied());
    }
    for way in &extracted.platform_ways {
        needed_nodes.extend(way.node_ids.iter().copied());
    }
    for way in &extracted.building_ways {
        needed_nodes.extend(way.node_ids.iter().copied());
    }
    for way in &extracted.passage_ways {
        needed_nodes.extend(way.node_ids.iter().copied());
    }
    for nodes in extracted.mp_member_ways.values() {
        needed_nodes.extend(nodes.iter().copied());
    }
}
