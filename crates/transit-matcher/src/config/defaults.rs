use std::collections::BTreeSet;

use transit_registry::TransitMode;
use transit_registry::platforms::PlatformModes;
use transit_registry::stops::StopPlacement;

use super::{
    ALL_TRANSIT_MODES, MatchConfig, ModeRules, ModeSnapRule, PlatformLinkStrategy, RoutingConfig,
    StationAnatomyConfig, StopMatchOptions, StopMergeConfig, StopNameOptions,
};

impl Default for RoutingConfig {
    fn default() -> Self {
        Self {
            candidate_limit: 8,
            rtree_candidate_scan_limit: 28,
            wrong_way_penalty_m: 50.0,
            prefer_wrong_way_penalty_m: 20.0,
            heading_alignment_bonus_m: 2.0,
            preferred_dir_reverse_factor: 4.0,
            rail_sharp_turn_cos: -0.5,
            road_sharp_turn_cos: -0.75,
            road_sharp_turn_penalty_m: 120.0,
            path_budget_factor: 2.5,
            path_budget_base_m: 300.0,
            path_budget_min_m: 500.0,
            use_viterbi_hmm: true,
            hmm_emission_sigma_m: 15.0,
            hmm_transition_beta_m: 25.0,
        }
    }
}

impl Default for StopMatchOptions {
    fn default() -> Self {
        Self {
            match_by_name_and_code: false,
            name_and_code_radius_m: 120.0,
            prefer_stop_area_links: true,
            center_matched_stop_on_platform: true,
            node_to_platform_radius_m: 25.0,
            exact_station_name_bonus_m: 25.0,
            exact_platform_name_bonus_m: 10.0,
            polygon_platform_bonus_m: 5.0,
        }
    }
}

impl Default for StopMergeConfig {
    fn default() -> Self {
        Self {
            merge_same_platform: true,
            merge_same_name_radius_m: 25.0,
            related_stop_link_radius_m: 600.0,
            use_gtfs_parent_station: true,
            mergeable_mode_groups: vec![vec![
                TransitMode::Tram,
                TransitMode::Bus,
                TransitMode::Trolleybus,
                TransitMode::CableTram,
            ]],
        }
    }
}

impl Default for StationAnatomyConfig {
    fn default() -> Self {
        Self {
            passage_radius_m: 150.0,
            station_track_radius_m: 14.0,
            station_name_radius_m: 250.0,
            max_osm_name_lookup_m: 80.0,
            untagged_tram_platform_radius_m: 18.0,
        }
    }
}

impl Default for StopNameOptions {
    fn default() -> Self {
        Self {
            strip_extracted_trailing_code: true,
            trailing_code_min_digits: 3,
            strip_redundant_code_suffix: true,
            strip_group_bay_code: true,
            preserve_code_display_casing: true,
        }
    }
}

fn default_rail_rule() -> ModeSnapRule {
    ModeSnapRule {
        osm_railway_tags: vec!["rail".into(), "narrow_gauge".into()],
        osm_highway_tags: vec![],
        allow_bus_access_highways: false,
        compatible_platform_modes: PlatformModes::RAIL | PlatformModes::LIGHT_RAIL,
        max_path_snap_m: 60.0,
        max_stop_snap_m: 60.0,
        max_stop_osm_feature_m: 80.0,
        respect_oneway: true,
        forbid_uturns: true,
        bezier_max_offset_m: 2.0,
        bezier_max_leg_m: 12.0,
        stop_placement: vec![
            StopPlacement::OsmPlatformCenter,
            StopPlacement::OsmStationExact,
            StopPlacement::OsmStopNode,
            StopPlacement::OsmWaySnap,
        ],
        platform_linking: PlatformLinkStrategy::AllStationPlatformsWhenUncoded,
        allow_raw_gtfs_shape_fallback: false,
    }
}

fn default_subway_rule() -> ModeSnapRule {
    ModeSnapRule {
        osm_railway_tags: vec!["subway".into()],
        osm_highway_tags: vec![],
        allow_bus_access_highways: false,
        compatible_platform_modes: PlatformModes::SUBWAY | PlatformModes::RAIL,
        max_path_snap_m: 60.0,
        max_stop_snap_m: 60.0,
        max_stop_osm_feature_m: 80.0,
        respect_oneway: true,
        forbid_uturns: true,
        bezier_max_offset_m: 2.0,
        bezier_max_leg_m: 12.0,
        stop_placement: vec![
            StopPlacement::OsmPlatformCenter,
            StopPlacement::OsmStationExact,
            StopPlacement::OsmStopNode,
            StopPlacement::OsmWaySnap,
        ],
        platform_linking: PlatformLinkStrategy::AllStationPlatforms,
        allow_raw_gtfs_shape_fallback: false,
    }
}

fn default_tram_rule() -> ModeSnapRule {
    ModeSnapRule {
        osm_railway_tags: vec!["tram".into(), "light_rail".into()],
        osm_highway_tags: vec![],
        allow_bus_access_highways: false,
        compatible_platform_modes: PlatformModes::TRAM | PlatformModes::LIGHT_RAIL,
        max_path_snap_m: 60.0,
        max_stop_snap_m: 60.0,
        max_stop_osm_feature_m: 45.0,
        respect_oneway: true,
        forbid_uturns: true,
        bezier_max_offset_m: 1.5,
        bezier_max_leg_m: 10.0,
        stop_placement: vec![
            StopPlacement::OsmPlatformCenter,
            StopPlacement::OsmStopNode,
            StopPlacement::OsmWaySnap,
        ],
        platform_linking: PlatformLinkStrategy::SinglePlatform,
        allow_raw_gtfs_shape_fallback: false,
    }
}

fn default_bus_rule() -> ModeSnapRule {
    ModeSnapRule {
        osm_railway_tags: vec![],
        osm_highway_tags: vec![
            "motorway".into(),
            "trunk".into(),
            "primary".into(),
            "secondary".into(),
            "tertiary".into(),
            "unclassified".into(),
            "residential".into(),
            "service".into(),
            "busway".into(),
            "bus_guideway".into(),
            "living_street".into(),
            "motorway_link".into(),
            "trunk_link".into(),
            "primary_link".into(),
            "secondary_link".into(),
            "tertiary_link".into(),
        ],
        allow_bus_access_highways: true,
        compatible_platform_modes: PlatformModes::BUS
            | PlatformModes::COACH
            | PlatformModes::TROLLEYBUS
            | PlatformModes::SHARE_TAXI,
        max_path_snap_m: 60.0,
        max_stop_snap_m: 60.0,
        max_stop_osm_feature_m: 45.0,
        respect_oneway: true,
        forbid_uturns: true,
        bezier_max_offset_m: 1.5,
        bezier_max_leg_m: 10.0,
        stop_placement: vec![
            StopPlacement::OsmPlatformCenter,
            StopPlacement::OsmStopNode,
            StopPlacement::OsmWaySnap,
        ],
        platform_linking: PlatformLinkStrategy::SinglePlatform,
        allow_raw_gtfs_shape_fallback: false,
    }
}

fn default_trolleybus_rule(bus: &ModeSnapRule) -> ModeSnapRule {
    // Shares the road network with Bus (the matcher falls back to the Bus graph).
    let mut rule = bus.clone();
    rule.osm_highway_tags.clear();
    rule
}

fn default_cable_tram_rule(tram: &ModeSnapRule) -> ModeSnapRule {
    // Shares tracks with Tram (the matcher falls back to the Tram graph).
    let mut rule = tram.clone();
    rule.osm_railway_tags.clear();
    rule
}

fn default_funicular_rule(rail: &ModeSnapRule) -> ModeSnapRule {
    let mut rule = rail.clone();
    rule.osm_railway_tags = vec!["funicular".into()];
    rule.compatible_platform_modes = PlatformModes::FUNICULAR | PlatformModes::RAIL;
    rule
}

fn default_monorail_rule(rail: &ModeSnapRule) -> ModeSnapRule {
    let mut rule = rail.clone();
    rule.osm_railway_tags = vec!["monorail".into()];
    rule.compatible_platform_modes = PlatformModes::MONORAIL | PlatformModes::RAIL;
    rule
}

fn default_ferry_rule() -> ModeSnapRule {
    ModeSnapRule {
        osm_railway_tags: vec![],
        osm_highway_tags: vec![],
        allow_bus_access_highways: false,
        compatible_platform_modes: PlatformModes::FERRY,
        max_path_snap_m: 150.0,
        max_stop_snap_m: 150.0,
        max_stop_osm_feature_m: 100.0,
        respect_oneway: false,
        forbid_uturns: false,
        bezier_max_offset_m: 2.0,
        bezier_max_leg_m: 12.0,
        stop_placement: vec![StopPlacement::OsmStationExact, StopPlacement::GtfsOriginal],
        platform_linking: PlatformLinkStrategy::SinglePlatform,
        allow_raw_gtfs_shape_fallback: true,
    }
}

fn default_aerial_lift_rule() -> ModeSnapRule {
    ModeSnapRule {
        osm_railway_tags: vec![],
        osm_highway_tags: vec![],
        allow_bus_access_highways: false,
        compatible_platform_modes: PlatformModes::AERIALWAY,
        max_path_snap_m: 100.0,
        max_stop_snap_m: 100.0,
        max_stop_osm_feature_m: 80.0,
        respect_oneway: false,
        forbid_uturns: false,
        bezier_max_offset_m: 1.5,
        bezier_max_leg_m: 10.0,
        stop_placement: vec![StopPlacement::OsmStationExact, StopPlacement::GtfsOriginal],
        platform_linking: PlatformLinkStrategy::SinglePlatform,
        allow_raw_gtfs_shape_fallback: true,
    }
}

impl Default for ModeRules {
    fn default() -> Self {
        let rail = default_rail_rule();
        let subway = default_subway_rule();
        let tram = default_tram_rule();
        let bus = default_bus_rule();
        let trolleybus = default_trolleybus_rule(&bus);
        let cable_tram = default_cable_tram_rule(&tram);
        let funicular = default_funicular_rule(&rail);
        let monorail = default_monorail_rule(&rail);

        Self {
            tram,
            subway,
            rail,
            bus,
            ferry: default_ferry_rule(),
            cable_tram,
            aerial_lift: default_aerial_lift_rule(),
            funicular,
            trolleybus,
            monorail,
        }
    }
}

impl Default for MatchConfig {
    fn default() -> Self {
        Self {
            included_modes: BTreeSet::from(ALL_TRANSIT_MODES),
            sample_step_m: 80.0,
            bbox_margin_deg: 0.025,
            modes: ModeRules::default(),
            routing: RoutingConfig::default(),
            stop_matching: StopMatchOptions::default(),
            stop_merging: StopMergeConfig::default(),
            station_anatomy: StationAnatomyConfig::default(),
            stop_names: StopNameOptions::default(),
        }
    }
}
