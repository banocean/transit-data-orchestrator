use osmpbf::RelMemberType;
use transit_registry::osm_tags::{Wheelchair, parse_osm_layer};
use transit_registry::platforms::PlatformModes;
use transit_registry::{OsmId, TransitMode};

use crate::config::{MatchConfig, OsmOverrides};
use crate::fast_hash::FastHashSet;

use super::super::tags::{
    build_platform_tags, classify_building, classify_passage, extract_extra_tags, is_platform_tags,
    parse_platform_modes, parse_rail_way_dir, parse_road_way_dir,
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

    let mut is_station = false;
    let mut is_stop = false;
    let mut railway_val: Option<&str> = None;
    let mut pt_val: Option<&str> = None;
    let mut entrance_val: Option<&str> = None;
    for &(key, value) in tags {
        match key {
            "railway" => {
                railway_val = Some(value);
                if matches!(value, "station" | "halt") {
                    is_station = true;
                }
                if matches!(value, "tram_stop" | "platform") {
                    is_stop = true;
                }
            }
            "public_transport" => {
                pt_val = Some(value);
                if value == "station" {
                    is_station = true;
                } else if matches!(value, "stop_position" | "platform") {
                    is_stop = true;
                }
            }
            "highway" if matches!(value, "bus_stop" | "platform") => {
                is_stop = true;
            }
            "amenity" if value == "ferry_terminal" => {
                is_station = true;
            }
            "aerialway" if value == "station" => {
                is_station = true;
            }
            "entrance" => {
                entrance_val = Some(value);
            }
            _ => {}
        }
    }
    let exit_kind = if railway_val == Some("subway_entrance") {
        Some((
            transit_registry::osm_tags::EntranceType::SubwayEntrance,
            transit_registry::stations::ExitAttachment::SubwayEntrance,
        ))
    } else if pt_val == Some("entrance") {
        Some((
            transit_registry::osm_tags::EntranceType::PublicTransportEntrance,
            transit_registry::stations::ExitAttachment::PtEntrance,
        ))
    } else if let Some(ent) = entrance_val
        && !super::super::tags::is_osm_no(ent)
    {
        Some((
            transit_registry::osm_tags::EntranceType::from_osm(ent),
            transit_registry::stations::ExitAttachment::StationBuilding,
        ))
    } else {
        None
    };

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
    let mut name: Option<&str> = None;
    let mut track_ref: Option<&str> = None;
    let mut area_tag: Option<&str> = None;
    let mut level: Option<&str> = None;
    let mut layer: Option<i8> = None;
    let mut wheelchair: Option<&str> = None;
    let mut service_tag: Option<&str> = None;
    let mut access_tag: Option<&str> = None;
    let mut building_tag: Option<&str> = None;
    let mut tunnel_tag: Option<&str> = None;
    let mut bridge_tag: Option<&str> = None;
    let mut indoor_tag: Option<&str> = None;
    let mut has_bus_access = false;
    let mut is_platform = false;
    let mut is_platform_edge = false;
    let mut is_pt_station = false;
    let mut is_power = false;

    for &(key, value) in tags {
        let trimmed = value.trim();
        match key {
            "railway" => {
                railway = Some(trimmed);
                match value {
                    "platform_edge" => is_platform_edge = true,
                    "platform" => is_platform = true,
                    "station" | "halt" => is_pt_station = true,
                    _ => {}
                }
            }
            "highway" => {
                highway = Some(trimmed);
                if value == "platform" {
                    is_platform = true;
                }
            }
            "public_transport" => {
                if value == "platform" {
                    is_platform = true;
                } else if value == "station" {
                    is_pt_station = true;
                }
            }
            "building" => building_tag = Some(value),
            "amenity" if matches!(value, "bus_station" | "ferry_terminal") => is_pt_station = true,
            "aerialway" if value == "station" => is_pt_station = true,
            "power" => is_power = true,
            "tunnel" => tunnel_tag = Some(value),
            "bridge" => bridge_tag = Some(value),
            "indoor" => indoor_tag = Some(value),
            "service" => service_tag = Some(trimmed),
            "access" => access_tag = Some(trimmed),
            "bus" | "psv" | "bus:forward" | "bus:backward" | "psv:forward" | "psv:backward"
                if super::super::tags::is_osm_yes(value) =>
            {
                has_bus_access = true;
            }
            "lanes:bus" | "lanes:psv" | "lanes:bus:forward" | "lanes:bus:backward"
            | "lanes:psv:forward" | "lanes:psv:backward"
                if !super::super::tags::is_osm_no(value) && !trimmed.is_empty() && trimmed != "0" =>
            {
                has_bus_access = true;
            }
            "bus:lanes" | "bus:lanes:forward" | "bus:lanes:backward" | "psv:lanes"
            | "psv:lanes:forward" | "psv:lanes:backward"
                if value.contains("designated") || value.contains("yes") =>
            {
                has_bus_access = true;
            }
            "name" if !trimmed.is_empty() => name = Some(trimmed),
            "railway:track_ref" if !trimmed.is_empty() => track_ref = Some(trimmed),
            "local_ref" if track_ref.is_none() && !trimmed.is_empty() => {
                track_ref = Some(trimmed);
            }
            "area" => area_tag = Some(trimmed),
            "level" if !trimmed.is_empty() => level = Some(trimmed),
            "layer" => layer = parse_osm_layer(trimmed),
            "wheelchair" if !trimmed.is_empty() => wheelchair = Some(trimmed),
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
        let excluded_service = highway_value == "service"
            && !has_bus_access
            && (matches!(
                service_tag,
                Some("parking_aisle" | "driveway" | "emergency_access" | "drive-through")
            ) || matches!(access_tag, Some("private" | "no")));
        config.osm_highway_matches_bus(highway_value, has_bus_access) && !excluded_service
    });
    let is_platform = is_platform && !is_platform_edge;
    let building_type = if is_power {
        None
    } else if let Some(b) = building_tag {
        if b == "train_station" || (b != "no" && is_pt_station) {
            Some(b)
        } else {
            None
        }
    } else if is_pt_station {
        Some("station")
    } else {
        None
    };
    let passage_type = if railway == Some("concourse") || indoor_tag == Some("concourse") {
        Some(transit_registry::stations::PassageType::Concourse)
    } else if matches!(indoor_tag, Some("corridor" | "area")) {
        Some(transit_registry::stations::PassageType::IndoorCorridor)
    } else if let Some(hw) = highway {
        if matches!(hw, "footway" | "pedestrian" | "corridor" | "path") {
            if tunnel_tag.is_some_and(|t| !super::super::tags::is_osm_no(t))
                || layer.is_some_and(|l| l < 0)
            {
                Some(transit_registry::stations::PassageType::UndergroundPassage)
            } else if bridge_tag.is_some_and(|b| !super::super::tags::is_osm_no(b)) {
                Some(transit_registry::stations::PassageType::Overpass)
            } else {
                None
            }
        } else if hw == "steps"
            && (level.is_some() || tunnel_tag.is_some_and(|t| !super::super::tags::is_osm_no(t)))
        {
            Some(transit_registry::stations::PassageType::Stairs)
        } else {
            None
        }
    } else {
        None
    };

    if rail_mode_main.is_none()
        && rail_mode_capture.is_none()
        && !keep_bus_way
        && !is_platform
        && building_type.is_none()
        && passage_type.is_none()
    {
        return;
    }

    let name = name.map(str::to_string);
    let track_ref = track_ref.map(str::to_string);
    let level = level.map(str::to_string);
    let wheelchair = wheelchair.map(Wheelchair::from_osm);
    let building_type = building_type.map(str::to_string);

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
