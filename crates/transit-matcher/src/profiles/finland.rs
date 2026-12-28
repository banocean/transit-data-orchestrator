use crate::config::{
    CountrySpec, FeedHooks, FeedProfile, MatchConfig, NamePolicy, PlatformLinkStrategy, RegionSpec,
    StopPlacementMatch, StopPlacementReason, StopResolveContext, TransitMode, feed_priority,
};

use super::names;

/// Helsinki HSL custom hooks for `ref:HSL` tag resolution and Finnish genitive station grouping.
pub struct HelsinkiHslHooks;

impl FeedHooks for HelsinkiHslHooks {
    fn name(&self) -> &'static str {
        "helsinki_hsl_hooks"
    }

    fn rules(&self) -> &[&'static str] {
        &[
            "Match GTFS stop_code directly against OSM 'ref:HSL' tags within name_and_code_radius_m",
            "Strip Finnish genitive '-n' suffix from stop-group key when a station suffix ('asema', 'terminaali', ...) was removed",
        ]
    }

    fn resolve_stop_override(&self, context: &StopResolveContext<'_>) -> Option<StopPlacementMatch> {
        let code = context.clean_code?;
        let radius = context.config.stop_matching.name_and_code_radius_m;
        let mut matched = context.osm.find_by_tag(
            context.gtfs_point,
            context.mode,
            "ref:HSL",
            code,
            radius,
            context.config,
        )?;
        matched.reason = StopPlacementReason::Hook("ref_hsl");
        Some(matched)
    }

    fn stop_group_key_override(
        &self,
        clean_name: &str,
        _parent_station: Option<&str>,
        name_policy: &NamePolicy,
        config: &MatchConfig,
    ) -> Option<String> {
        let (mut tokens, stripped_suffix) =
            name_policy.stop_group_tokens(clean_name, &config.stop_names);
        if stripped_suffix
            && let Some(last) = tokens.last_mut()
            && last.chars().count() >= 5
            && let Some(stem) = last.strip_suffix('n')
        {
            *last = stem.to_string();
        }
        Some(tokens.join(" "))
    }
}

pub static HELSINKI_HSL_HOOKS: HelsinkiHslHooks = HelsinkiHslHooks;

fn helsinki_hsl() -> FeedProfile {
    let mut feed = FeedProfile::new("helsinki_hsl")
        .with_priority(feed_priority::PRIMARY_METROPOLITAN)
        .with_description("Helsinki Regional Transport (HSL): rail, metro, tram, bus, and ferry")
        .with_names(names::finnish())
        .with_hooks(&HELSINKI_HSL_HOOKS);
    feed.config.stop_matching.match_by_name_and_code = true;
    feed.config.stop_names.trailing_code_min_digits = 4;
    feed.config
        .pin_modes_to_station_node(&[TransitMode::Rail, TransitMode::Subway]);
    feed.config.modes.rail.platform_linking = PlatformLinkStrategy::AllStationPlatforms;
    feed.config.modes.rail.max_stop_osm_feature_m = 180.0;
    feed.config.modes.subway.max_stop_osm_feature_m = 150.0;
    feed
}

pub fn country() -> CountrySpec {
    CountrySpec::new("finland", names::finnish()).with_regions([
        RegionSpec::new("helsinki", "finland")
            .osm(["finland"])
            .feeds([helsinki_hsl()]),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finnish_genitive_grouping_matches_station_and_stop() {
        let policy = names::finnish();
        let config = MatchConfig::default();
        let station = HELSINKI_HSL_HOOKS
            .stop_group_key_override("Oulunkylän asema", None, &policy, &config)
            .unwrap();
        let stop = HELSINKI_HSL_HOOKS
            .stop_group_key_override("Oulunkylä", None, &policy, &config)
            .unwrap();
        assert_eq!(station, stop);
    }
}
