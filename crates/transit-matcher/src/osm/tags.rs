use transit_registry::osm_tags::{
    Covered, EntranceType, TactilePaving, VerticalLocation, Wheelchair, parse_osm_layer,
};
use transit_registry::platforms::{PlatformModes, PlatformTags};
use transit_registry::stations::{ExitAttachment, PassageType};
use transit_registry::{OsmId, WayDir};

use crate::config::OsmOverrides;

#[inline]
pub fn is_osm_yes(val: &str) -> bool {
    let v = val.trim();
    v.eq_ignore_ascii_case("yes")
        || v.eq_ignore_ascii_case("designated")
        || v.eq_ignore_ascii_case("true")
        || v == "1"
        || v.eq_ignore_ascii_case("official")
        || v.eq_ignore_ascii_case("permissive")
}

#[inline]
pub fn is_osm_no(val: &str) -> bool {
    let v = val.trim();
    v.eq_ignore_ascii_case("no") || v.eq_ignore_ascii_case("false") || v == "0"
}

/// Unified OSM platform/stop mode classifier used identically for nodes, ways, AND multipolygon relations.
///
/// Returns `(modes, has_explicit_mode_tag)` where `has_explicit_mode_tag` is `false` when the mode
/// came solely from a generic legacy fallback tag like untagged `railway=platform` (allowing
/// downstream spatial reclassification near tram tracks).
pub fn parse_platform_modes<'a, I>(tags: I) -> (PlatformModes, bool)
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    let mut explicit = PlatformModes::NONE;
    let mut legacy_railway = false;
    let mut legacy_highway = false;
    let mut railway_val: Option<&'a str> = None;
    let mut highway_val: Option<&'a str> = None;
    let mut station_val: Option<&'a str> = None;

    for (k, v) in tags {
        match k {
            "train" if is_osm_yes(v) => explicit |= PlatformModes::RAIL,
            "subway" if is_osm_yes(v) => explicit |= PlatformModes::SUBWAY,
            "light_rail" if is_osm_yes(v) => explicit |= PlatformModes::LIGHT_RAIL,
            "tram" if is_osm_yes(v) => explicit |= PlatformModes::TRAM,
            "monorail" if is_osm_yes(v) => explicit |= PlatformModes::MONORAIL,
            "funicular" if is_osm_yes(v) => explicit |= PlatformModes::FUNICULAR,
            "bus" if is_osm_yes(v) => explicit |= PlatformModes::BUS,
            "coach" if is_osm_yes(v) => explicit |= PlatformModes::COACH,
            "trolleybus" if is_osm_yes(v) => explicit |= PlatformModes::TROLLEYBUS,
            "ferry" if is_osm_yes(v) => explicit |= PlatformModes::FERRY,
            "aerialway" if is_osm_yes(v) || v == "station" => {
                explicit |= PlatformModes::AERIALWAY;
            }
            "share_taxi" if is_osm_yes(v) => explicit |= PlatformModes::SHARE_TAXI,
            "amenity" if v == "ferry_terminal" => explicit |= PlatformModes::FERRY,
            "station" => station_val = Some(v),
            "railway" => railway_val = Some(v),
            "highway" => highway_val = Some(v),
            _ => {}
        }
    }

    if let Some(st) = station_val {
        match st {
            "subway" => explicit |= PlatformModes::SUBWAY,
            "light_rail" => explicit |= PlatformModes::LIGHT_RAIL,
            "tram" => explicit |= PlatformModes::TRAM,
            "monorail" => explicit |= PlatformModes::MONORAIL,
            "funicular" => explicit |= PlatformModes::FUNICULAR,
            "rail" | "train" => explicit |= PlatformModes::RAIL,
            _ => {}
        }
    }

    if let Some(rw) = railway_val {
        match rw {
            "tram_stop" => explicit |= PlatformModes::TRAM,
            "platform" | "platform_edge" | "station" | "halt" => legacy_railway = true,
            _ => {}
        }
    }
    if let Some(hw) = highway_val {
        match hw {
            "bus_stop" => explicit |= PlatformModes::BUS,
            "platform" => legacy_highway = true,
            _ => {}
        }
    }

    if !explicit.is_empty() {
        return (explicit, true);
    }

    let mut fallback = PlatformModes::NONE;
    if legacy_railway {
        fallback |= PlatformModes::RAIL;
    }
    if legacy_highway {
        fallback |= PlatformModes::BUS;
    }
    (fallback, false)
}

/// Returns `true` if a highway way explicitly permits buses or PSVs (`bus=yes|designated`,
/// `psv=yes|designated`, or dedicated bus/psv lane tags).
pub fn has_bus_or_psv_access<'a, I>(tags: I) -> bool
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    for (k, v) in tags {
        match k {
            "bus" | "psv" | "bus:forward" | "bus:backward" | "psv:forward" | "psv:backward"
                if is_osm_yes(v) =>
            {
                return true;
            }
            "lanes:bus" | "lanes:psv" | "lanes:bus:forward" | "lanes:bus:backward"
            | "lanes:psv:forward" | "lanes:psv:backward"
                if !is_osm_no(v) && !v.trim().is_empty() && v.trim() != "0" =>
            {
                return true;
            }
            "bus:lanes" | "bus:lanes:forward" | "bus:lanes:backward" | "psv:lanes"
            | "psv:lanes:forward" | "psv:lanes:backward"
                if v.contains("designated") || v.contains("yes") =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

/// Resolves allowed bus/trolleybus travel direction on an OSM road way, honoring
/// `OsmOverrides`, contraflow `oneway:bus=no` / `oneway:psv=no`, directional bus lanes,
/// roundabouts, and motorways.
pub fn parse_road_way_dir<'a, I>(way_id: i64, tags: I, osm_overrides: &OsmOverrides) -> WayDir
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    if let Some(dir) = osm_overrides.way_dir_override(way_id) {
        return dir;
    }
    let mut oneway: Option<&'a str> = None;
    let mut oneway_bus: Option<&'a str> = None;
    let mut oneway_psv: Option<&'a str> = None;
    let mut allow_bus_forward = false;
    let mut allow_bus_backward = false;
    let mut is_roundabout = false;
    let mut is_motorway = false;

    for (k, v) in tags {
        match k {
            "oneway" => oneway = Some(v),
            "oneway:bus" => oneway_bus = Some(v),
            "oneway:psv" => oneway_psv = Some(v),
            "bus:forward" | "psv:forward" if is_osm_yes(v) => allow_bus_forward = true,
            "bus:backward" | "psv:backward" if is_osm_yes(v) => allow_bus_backward = true,
            "lanes:bus:forward" | "lanes:psv:forward"
                if !is_osm_no(v) && !v.trim().is_empty() && v.trim() != "0" =>
            {
                allow_bus_forward = true;
            }
            "lanes:bus:backward" | "lanes:psv:backward"
                if !is_osm_no(v) && !v.trim().is_empty() && v.trim() != "0" =>
            {
                allow_bus_backward = true;
            }
            "junction" if matches!(v, "roundabout" | "circular") => is_roundabout = true,
            "highway" if matches!(v, "motorway" | "motorway_link") => is_motorway = true,
            _ => {}
        }
    }

    if oneway_bus.is_some_and(is_osm_no) || oneway_psv.is_some_and(is_osm_no) {
        return WayDir::Both;
    }

    let base_dir = if let Some(ow) = oneway_bus.or(oneway_psv).or(oneway) {
        match ow.trim().to_ascii_lowercase().as_str() {
            "yes" | "true" | "1" => WayDir::Forward,
            "-1" | "reverse" => WayDir::Backward,
            "no" | "false" | "0" => WayDir::Both,
            _ if is_roundabout || is_motorway => WayDir::Forward,
            _ => WayDir::Both,
        }
    } else if is_roundabout || is_motorway {
        WayDir::Forward
    } else {
        WayDir::Both
    };

    // Only upgrade a one-way road to `Both` when an explicit contraflow bus/PSV lane runs
    // opposite to `base_dir` (never when `bus:backward=yes` merely agrees with `oneway=-1`).
    match base_dir {
        WayDir::Forward if allow_bus_backward => WayDir::Both,
        WayDir::Backward if allow_bus_forward => WayDir::Both,
        other => other,
    }
}

/// Returns `true` if a `highway=service` road is a private driveway, parking aisle, or
/// emergency-only path without explicit bus/PSV access (avoiding graph bloat & dead-end snaps).
pub fn is_excluded_service_road<'a, I>(highway: &str, bus_access: bool, tags: I) -> bool
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    if highway != "service" || bus_access {
        return false;
    }
    for (k, v) in tags {
        match k {
            "service"
                if matches!(
                    v.trim(),
                    "parking_aisle" | "driveway" | "emergency_access" | "drive-through"
                ) =>
            {
                return true;
            }
            "access" if matches!(v.trim(), "private" | "no") => return true,
            _ => {}
        }
    }
    false
}

/// Resolves allowed travel direction on an OSM railway/tram/subway way, honoring
/// `OsmOverrides`, `railway:preferred_direction`, and `oneway`.
pub fn parse_rail_way_dir<'a, I>(way_id: i64, tags: I, osm_overrides: &OsmOverrides) -> WayDir
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    if let Some(dir) = osm_overrides.way_dir_override(way_id) {
        return dir;
    }
    let mut oneway: Option<&'a str> = None;
    let mut preferred: Option<&'a str> = None;
    for (k, v) in tags {
        match k {
            "oneway" => oneway = Some(v),
            "railway:preferred_direction" => preferred = Some(v),
            _ => {}
        }
    }
    if let Some(ow) = oneway {
        match ow.trim().to_ascii_lowercase().as_str() {
            "yes" | "true" | "1" => return WayDir::Forward,
            "-1" | "reverse" => return WayDir::Backward,
            "no" | "false" | "0" => return WayDir::Both,
            _ => {}
        }
    }
    if let Some(pref) = preferred {
        match pref.trim().to_ascii_lowercase().as_str() {
            "forward" => return WayDir::PreferForward,
            "backward" => return WayDir::PreferBackward,
            "both" => return WayDir::Both,
            _ => {}
        }
    }
    WayDir::Both
}

/// Retains compact agency reference tags (`ref`, `local_ref`, `ref:*`, `gtfs:stop_id*`, `uic_ref`)
/// for [`crate::config::OsmLookupView::find_by_tag`].
pub fn extract_extra_tags<'a, I>(tags: I) -> Vec<(String, String)>
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    let mut extra = Vec::new();
    for (k, v) in tags {
        let trimmed = v.trim();
        if trimmed.is_empty() {
            continue;
        }
        if k == "gtfs:stop_id"
            || k.starts_with("gtfs:stop_id:")
            || k.starts_with("ref:")
            || matches!(k, "ref" | "local_ref" | "uic_ref" | "network" | "operator")
        {
            extra.push((k.to_string(), trimmed.to_string()));
        }
    }
    extra
}

pub fn is_platform_tags<'a, I>(tags: I) -> bool
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    let mut is_platform = false;
    for (k, v) in tags {
        if k == "railway" && v == "platform_edge" {
            return false;
        }
        if matches!(
            (k, v),
            ("public_transport", "platform") | ("railway", "platform") | ("highway", "platform")
        ) {
            is_platform = true;
        }
    }
    is_platform
}

pub fn is_station_node_tags<'a, I>(tags: I) -> bool
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    for (k, v) in tags {
        match (k, v) {
            ("railway", "station" | "halt")
            | ("public_transport", "station")
            | ("amenity", "ferry_terminal")
            | ("aerialway", "station") => return true,
            _ => {}
        }
    }
    false
}

pub fn is_stop_node_tags<'a, I>(tags: I) -> bool
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    for (k, v) in tags {
        match (k, v) {
            ("public_transport", "stop_position" | "platform")
            | ("highway", "bus_stop" | "platform")
            | ("railway", "tram_stop" | "platform") => return true,
            _ => {}
        }
    }
    false
}

pub fn classify_building<'a, I>(tags: I) -> Option<String>
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    let mut building_val: Option<&'a str> = None;
    let mut is_pt_station = false;
    let mut is_power = false;
    for (k, v) in tags {
        match k {
            "building" => building_val = Some(v),
            "public_transport" if v == "station" => is_pt_station = true,
            "railway" if matches!(v, "station" | "halt") => is_pt_station = true,
            "amenity" if matches!(v, "bus_station" | "ferry_terminal") => is_pt_station = true,
            "aerialway" if v == "station" => is_pt_station = true,
            "power" => is_power = true,
            _ => {}
        }
    }
    if is_power {
        return None;
    }
    if let Some(b) = building_val {
        if b == "train_station" || (b != "no" && is_pt_station) {
            return Some(b.to_string());
        }
    } else if is_pt_station {
        return Some("station".to_string());
    }
    None
}

pub fn classify_passage<'a, I>(tags: I) -> Option<PassageType>
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    let mut highway: Option<&'a str> = None;
    let mut tunnel: Option<&'a str> = None;
    let mut bridge: Option<&'a str> = None;
    let mut indoor: Option<&'a str> = None;
    let mut railway: Option<&'a str> = None;
    let mut level_present = false;
    let mut layer_val: Option<i8> = None;

    for (k, v) in tags {
        match k {
            "highway" => highway = Some(v),
            "tunnel" => tunnel = Some(v),
            "bridge" => bridge = Some(v),
            "indoor" => indoor = Some(v),
            "railway" => railway = Some(v),
            "level" if !v.trim().is_empty() => level_present = true,
            "layer" => layer_val = parse_osm_layer(v),
            _ => {}
        }
    }

    if railway == Some("concourse") || indoor == Some("concourse") {
        return Some(PassageType::Concourse);
    }
    if matches!(indoor, Some("corridor" | "area")) {
        return Some(PassageType::IndoorCorridor);
    }
    if let Some(hw) = highway {
        if matches!(hw, "footway" | "pedestrian" | "corridor" | "path") {
            if tunnel.is_some_and(|t| !is_osm_no(t)) || layer_val.is_some_and(|l| l < 0) {
                return Some(PassageType::UndergroundPassage);
            }
            if bridge.is_some_and(|b| !is_osm_no(b)) {
                return Some(PassageType::Overpass);
            }
        }
        if hw == "steps" && (level_present || tunnel.is_some_and(|t| !is_osm_no(t))) {
            return Some(PassageType::Stairs);
        }
    }
    None
}

pub fn classify_exit<'a, I>(tags: I) -> Option<(EntranceType, ExitAttachment)>
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    let mut railway: Option<&'a str> = None;
    let mut pt: Option<&'a str> = None;
    let mut entrance: Option<&'a str> = None;
    for (k, v) in tags {
        match k {
            "railway" => railway = Some(v),
            "public_transport" => pt = Some(v),
            "entrance" => entrance = Some(v),
            _ => {}
        }
    }
    if railway == Some("subway_entrance") {
        return Some((EntranceType::SubwayEntrance, ExitAttachment::SubwayEntrance));
    }
    if pt == Some("entrance") {
        return Some((
            EntranceType::PublicTransportEntrance,
            ExitAttachment::PtEntrance,
        ));
    }
    if let Some(ent) = entrance
        && !is_osm_no(ent)
    {
        return Some((EntranceType::from_osm(ent), ExitAttachment::StationBuilding));
    }
    None
}

pub fn build_platform_tags(
    tags: &[(&str, &str)],
    osm_id: OsmId,
    osm_overrides: &OsmOverrides,
) -> (PlatformTags, bool, Vec<(String, String)>) {
    let (mut modes, mut explicit) = parse_platform_modes(tags.iter().copied());
    if let Some(overridden) = osm_overrides.platform_modes_override(osm_id) {
        modes = overridden;
        explicit = true;
    }

    let mut name: Option<String> = None;
    let mut ref_code: Option<String> = None;
    let mut local_ref: Option<String> = None;
    let mut level: Option<String> = None;
    let mut layer: Option<i8> = None;
    let mut location: Option<VerticalLocation> = None;
    let mut covered: Option<Covered> = None;
    let mut wheelchair: Option<Wheelchair> = None;
    let mut tactile_paving: Option<TactilePaving> = None;
    let mut surface: Option<String> = None;

    for &(k, v) in tags {
        let trimmed = v.trim();
        if trimmed.is_empty() {
            continue;
        }
        match k {
            "name" => name = Some(trimmed.to_string()),
            "ref" => ref_code = Some(trimmed.to_string()),
            "local_ref" => local_ref = Some(trimmed.to_string()),
            "level" => level = Some(trimmed.to_string()),
            "layer" => layer = parse_osm_layer(trimmed),
            "location" => location = Some(VerticalLocation::from_osm(trimmed)),
            "covered" => covered = Some(Covered::from_osm(trimmed)),
            "wheelchair" => wheelchair = Some(Wheelchair::from_osm(trimmed)),
            "tactile_paving" => tactile_paving = Some(TactilePaving::from_osm(trimmed)),
            "surface" => surface = Some(trimmed.to_string()),
            _ => {}
        }
    }

    let extra_tags = extract_extra_tags(tags.iter().copied());
    let platform_tags = PlatformTags {
        name,
        ref_code: local_ref.or(ref_code),
        level,
        layer,
        location,
        covered,
        wheelchair,
        tactile_paving,
        surface,
        platform_modes: modes,
    };
    (platform_tags, explicit, extra_tags)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_platform_modes_parses_explicit_and_legacy_tags() {
        let (modes, explicit) =
            parse_platform_modes([("public_transport", "platform"), ("tram", "yes"), ("bus", "yes")]);
        assert!(explicit);
        assert_eq!(modes, PlatformModes::TRAM | PlatformModes::BUS);

        let (modes_rw, explicit_rw) = parse_platform_modes([("railway", "platform")]);
        assert!(!explicit_rw);
        assert_eq!(modes_rw, PlatformModes::RAIL);

        let (modes_ferry, explicit_ferry) = parse_platform_modes([("amenity", "ferry_terminal")]);
        assert!(explicit_ferry);
        assert_eq!(modes_ferry, PlatformModes::FERRY);

        let (modes_aerial, explicit_aerial) = parse_platform_modes([("aerialway", "station")]);
        assert!(explicit_aerial);
        assert_eq!(modes_aerial, PlatformModes::AERIALWAY);
    }

    #[test]
    fn road_way_dir_honors_contraflow_psv_and_osm_overrides() {
        let mut overrides = OsmOverrides::default();
        assert_eq!(
            parse_road_way_dir(1, [("oneway", "yes"), ("oneway:psv", "no")], &overrides),
            WayDir::Both
        );
        assert_eq!(
            parse_road_way_dir(2, [("oneway", "yes"), ("bus:backward", "designated")], &overrides),
            WayDir::Both
        );
        assert_eq!(
            parse_road_way_dir(3, [("highway", "primary"), ("oneway", "yes")], &overrides),
            WayDir::Forward
        );
        overrides.override_way_dir(3, WayDir::Both);
        assert_eq!(
            parse_road_way_dir(3, [("highway", "primary"), ("oneway", "yes")], &overrides),
            WayDir::Both
        );
        assert!(has_bus_or_psv_access([("highway", "pedestrian"), ("psv", "designated")]));
        assert!(!has_bus_or_psv_access([("highway", "pedestrian"), ("psv", "no")]));
    }
}
