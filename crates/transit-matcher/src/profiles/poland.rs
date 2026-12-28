use crate::config::{
    CountrySpec, CrossFeedRules, FeedHooks, FeedProfile, RegionHooks, RegionSpec,
    StopCandidateContext, StopCandidateKind, StopPlacementMatch, StopPlacementReason,
    StopResolveContext, TransitMode, feed_priority,
};

use super::names;

const POLAND_VOIVODESHIP_OSM: [&str; 16] = [
    "poland_mazowieckie",
    "poland_malopolskie",
    "poland_dolnoslaskie",
    "poland_pomorskie",
    "poland_slaskie",
    "poland_wielkopolskie",
    "poland_zachodniopomorskie",
    "poland_podlaskie",
    "poland_kujawsko_pomorskie",
    "poland_lodzkie",
    "poland_lubelskie",
    "poland_warminsko_mazurskie",
    "poland_podkarpackie",
    "poland_opolskie",
    "poland_swietokrzyskie",
    "poland_lubuskie",
];

/// Polish OSM station anatomy rules (separating WKD platforms from PKP mainline stations).
pub struct PolishRegionHooks;

fn mentions_wkd(text: &str) -> bool {
    text.split(|character: char| !character.is_alphanumeric())
        .any(|token| token.eq_ignore_ascii_case("wkd"))
}

impl RegionHooks for PolishRegionHooks {
    fn name(&self) -> &'static str {
        "poland_region_hooks"
    }

    fn rules(&self) -> &[&'static str] {
        &[
            "WKD platform/station affinity: prefer WKD anchors for WKD features (-120m) and penalize cross-attachment (+200m)",
        ]
    }

    fn score_station_anchor(
        &self,
        feature_name: Option<&str>,
        anchor_name: &str,
        distance_m: f64,
    ) -> f64 {
        let feature_wkd = feature_name.is_some_and(mentions_wkd);
        let anchor_wkd = mentions_wkd(anchor_name);
        match (feature_wkd, anchor_wkd) {
            (true, true) => distance_m - 120.0,
            (true, false) | (false, true) => distance_m + 200.0,
            (false, false) => distance_m,
        }
    }
}

pub static POLISH_REGION_HOOKS: PolishRegionHooks = PolishRegionHooks;

/// Warsaw WTP / WKD / Polish rail hooks for explicit platform-level GTFS stops like
/// `"Warszawa Zachodnia (Peron 9)"` and WKD vs PKP station affinity.
pub struct WarsawRailHooks;

fn extract_peron_hint(raw_name: &str) -> Option<(String, String)> {
    let lower = raw_name.to_lowercase();
    let start = lower.find("peron")?;
    let after = lower[start + "peron".len()..].trim_start();
    let number: String = after
        .chars()
        .take_while(|character| character.is_ascii_alphanumeric())
        .collect();
    if number.is_empty()
        || !number
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_digit())
    {
        return None;
    }
    Some((format!("peron {number}"), number))
}

impl FeedHooks for WarsawRailHooks {
    fn name(&self) -> &'static str {
        "warsaw_rail_hooks"
    }

    fn rules(&self) -> &[&'static str] {
        &[
            "Pin rail stops with explicit '(Peron N)' names (e.g. 'Warszawa Zachodnia (Peron 9)') directly to that OSM platform and suppress station-wide platform expansion",
            "WKD vs PKP station node affinity: prefer WKD stations for WKD stops (-120m) and penalize cross-operator station attachment (+200m)",
        ]
    }

    fn resolve_stop_override(&self, context: &StopResolveContext<'_>) -> Option<StopPlacementMatch> {
        if context.mode != TransitMode::Rail {
            return None;
        }
        let (peron_label, peron_number) = extract_peron_hint(context.raw_name)?;
        let radius = context.config.modes.rail.max_stop_osm_feature_m.max(180.0);
        let mut matched = context
            .osm
            .find_platform_by_ref_or_name(
                context.gtfs_point,
                context.mode,
                &peron_label,
                radius,
                context.config,
            )
            .or_else(|| {
                context.osm.find_platform_by_ref_or_name(
                    context.gtfs_point,
                    context.mode,
                    &peron_number,
                    radius,
                    context.config,
                )
            })?;
        matched.pin_single_platform = true;
        matched.reason = StopPlacementReason::Hook("warsaw_peron_hint");
        Some(matched)
    }

    fn adjust_candidate_score(
        &self,
        context: &StopCandidateContext<'_>,
        base_score: f64,
    ) -> f64 {
        if context.mode != TransitMode::Rail || context.kind != StopCandidateKind::StationNode {
            return base_score;
        }
        let Some(osm_name) = context.osm_name else {
            return base_score;
        };
        let stop_wkd = mentions_wkd(context.clean_name);
        let station_wkd = mentions_wkd(osm_name);
        match (stop_wkd, station_wkd) {
            (true, true) => base_score - 120.0,
            (true, false) | (false, true) => base_score + 200.0,
            (false, false) => base_score,
        }
    }
}

pub static WARSAW_RAIL_HOOKS: WarsawRailHooks = WarsawRailHooks;

fn polish_feed(id: &str, priority: u8, description: &str) -> FeedProfile {
    FeedProfile::new(id)
        .with_priority(priority)
        .with_description(description)
        .with_names(names::polish())
}

fn warsaw_wtp() -> FeedProfile {
    let mut feed = polish_feed(
        "warsaw_wtp",
        feed_priority::PRIMARY_METROPOLITAN,
        "Warsaw WTP (ZTM): metro, SKM/KM rail, tram, and bus",
    );
    feed.config
        .pin_modes_to_station_node(&[TransitMode::Rail, TransitMode::Subway]);
    feed.config.modes.rail.max_stop_osm_feature_m = 200.0;
    feed.config.modes.subway.max_stop_osm_feature_m = 150.0;
    feed.config.stop_matching.match_by_name_and_code = true;
    feed.hooks = &WARSAW_RAIL_HOOKS;
    feed
}

fn warsaw_wkd() -> FeedProfile {
    let mut feed = polish_feed(
        "warsaw_wkd",
        feed_priority::SECONDARY_OPERATOR,
        "Warsaw WKD suburban railway",
    );
    feed.config
        .exclude_modes(&[TransitMode::Bus, TransitMode::Trolleybus]);
    feed.config.pin_modes_to_station_node(&[TransitMode::Rail]);
    feed.config.modes.rail.max_stop_osm_feature_m = 200.0;
    feed.hooks = &WARSAW_RAIL_HOOKS;
    feed
}

fn wroclaw_mpk() -> FeedProfile {
    let mut feed = polish_feed(
        "wroclaw_mpk",
        feed_priority::PRIMARY_METROPOLITAN,
        "Wroclaw MPK: tram and bus",
    );
    feed.config.stop_matching.match_by_name_and_code = true;
    feed.config.stop_names.trailing_code_min_digits = 1;
    feed.config
        .pin_modes_to_station_node(&[TransitMode::Rail, TransitMode::Subway]);
    feed.config.modes.tram.max_stop_osm_feature_m = 60.0;
    feed.config.modes.bus.max_stop_osm_feature_m = 60.0;
    feed
}

fn krakow_ztp_tram() -> FeedProfile {
    let mut feed = polish_feed(
        "krakow_ztp_tram",
        feed_priority::PRIMARY_METROPOLITAN,
        "Krakow ZTP tram network",
    );
    feed.config
        .exclude_modes(&[TransitMode::Bus, TransitMode::Trolleybus]);
    feed
}

fn poland_trains() -> FeedProfile {
    let mut feed = polish_feed(
        "poland_trains",
        feed_priority::NATIONAL_RAIL,
        "Nationwide Polish railway timetable (PKP / regional operators)",
    );
    feed.config
        .exclude_modes(&[TransitMode::Bus, TransitMode::Trolleybus]);
    feed.config.pin_modes_to_station_node(&[TransitMode::Rail]);
    feed.config.modes.rail.max_stop_osm_feature_m = 250.0;
    feed.hooks = &WARSAW_RAIL_HOOKS;
    feed
}

pub fn country() -> CountrySpec {
    CountrySpec::new("poland", names::polish())
        .with_region_hooks(&POLISH_REGION_HOOKS)
        .with_cross_feed(
            CrossFeedRules::new().suppress_agency_when_feed_present(
                "poland_trains",
                "SKM",
                "warsaw_wtp",
            ),
        )
        .with_regions([
            RegionSpec::new("mazowieckie", "poland")
                .osm(["poland_mazowieckie"])
                .feeds([
                    warsaw_wtp(),
                    warsaw_wkd(),
                    polish_feed(
                        "radom_mzdik",
                        feed_priority::LOCAL_MUNICIPAL,
                        "Radom MZDiK municipal transit",
                    ),
                    polish_feed(
                        "plock_km",
                        feed_priority::LOCAL_MUNICIPAL,
                        "Plock KM municipal transit",
                    ),
                ]),
            RegionSpec::new("malopolskie", "poland")
                .osm(["poland_malopolskie"])
                .feeds([
                    krakow_ztp_tram(),
                    polish_feed(
                        "krakow_ztp_bus",
                        feed_priority::SECONDARY_OPERATOR,
                        "Krakow ZTP bus network",
                    ),
                    polish_feed(
                        "tarnow_zdik",
                        feed_priority::LOCAL_MUNICIPAL,
                        "Tarnow ZDiK municipal transit",
                    ),
                ]),
            RegionSpec::new("dolnoslaskie", "poland")
                .osm(["poland_dolnoslaskie"])
                .feeds([wroclaw_mpk()]),
            RegionSpec::new("pomorskie", "poland")
                .osm(["poland_pomorskie"])
                .feeds([polish_feed(
                    "gdansk_ztm",
                    feed_priority::PRIMARY_METROPOLITAN,
                    "Gdansk ZTM municipal transit",
                )]),
            RegionSpec::new("slaskie", "poland")
                .osm(["poland_slaskie"])
                .feeds([
                    polish_feed(
                        "gzm_ztm",
                        feed_priority::PRIMARY_METROPOLITAN,
                        "Upper Silesian-Zaglebie Metropolis ZTM",
                    ),
                    polish_feed(
                        "czestochowa_mpk",
                        feed_priority::SECONDARY_OPERATOR,
                        "Czestochowa MPK municipal transit",
                    ),
                    polish_feed(
                        "rybnik_km",
                        feed_priority::SECONDARY_OPERATOR,
                        "Rybnik KM municipal transit",
                    ),
                ]),
            RegionSpec::new("wielkopolskie", "poland")
                .osm(["poland_wielkopolskie"])
                .feeds([polish_feed(
                    "poznan_ztm",
                    feed_priority::PRIMARY_METROPOLITAN,
                    "Poznan ZTM municipal transit",
                )]),
            RegionSpec::new("zachodniopomorskie", "poland")
                .osm(["poland_zachodniopomorskie"])
                .feeds([polish_feed(
                    "szczecin_zditm",
                    feed_priority::PRIMARY_METROPOLITAN,
                    "Szczecin ZDiTM municipal transit",
                )]),
            RegionSpec::new("podlaskie", "poland")
                .osm(["poland_podlaskie"])
                .feeds([polish_feed(
                    "bialystok_bkm",
                    feed_priority::PRIMARY_METROPOLITAN,
                    "Bialystok BKM municipal transit",
                )]),
            RegionSpec::new("kujawsko_pomorskie", "poland")
                .osm(["poland_kujawsko_pomorskie"])
                .feeds([
                    polish_feed(
                        "bydgoszcz_zdmikp",
                        feed_priority::PRIMARY_METROPOLITAN,
                        "Bydgoszcz ZDMiKP municipal transit",
                    ),
                    polish_feed(
                        "torun_mzk",
                        feed_priority::SECONDARY_OPERATOR,
                        "Torun MZK municipal transit",
                    ),
                ]),
            RegionSpec::new("lodzkie", "poland")
                .osm(["poland_lodzkie"])
                .feeds([polish_feed(
                    "lodz_mpk",
                    feed_priority::PRIMARY_METROPOLITAN,
                    "Lodz MPK municipal transit",
                )]),
            RegionSpec::new("lubelskie", "poland")
                .osm(["poland_lubelskie"])
                .feeds([polish_feed(
                    "lublin_ztm",
                    feed_priority::PRIMARY_METROPOLITAN,
                    "Lublin ZTM municipal transit",
                )]),
            RegionSpec::new("warminsko_mazurskie", "poland")
                .osm(["poland_warminsko_mazurskie"])
                .feeds([
                    polish_feed(
                        "olsztyn_zdzit",
                        feed_priority::PRIMARY_METROPOLITAN,
                        "Olsztyn ZDZiT municipal transit",
                    ),
                    polish_feed(
                        "elblag_zkm",
                        feed_priority::SECONDARY_OPERATOR,
                        "Elblag ZKM municipal transit",
                    ),
                ]),
            RegionSpec::new("podkarpackie", "poland")
                .osm(["poland_podkarpackie"])
                .feeds([polish_feed(
                    "rzeszow_ztm",
                    feed_priority::PRIMARY_METROPOLITAN,
                    "Rzeszow ZTM municipal transit",
                )]),
            RegionSpec::new("opolskie", "poland")
                .osm(["poland_opolskie"])
                .feeds([polish_feed(
                    "opole_mzk",
                    feed_priority::PRIMARY_METROPOLITAN,
                    "Opole MZK municipal transit",
                )]),
            RegionSpec::new("swietokrzyskie", "poland")
                .osm(["poland_swietokrzyskie"])
                .feeds([polish_feed(
                    "kielce_ztm",
                    feed_priority::PRIMARY_METROPOLITAN,
                    "Kielce ZTM municipal transit",
                )]),
            RegionSpec::new("lubuskie", "poland")
                .osm(["poland_lubuskie"])
                .feeds([polish_feed(
                    "gorzow_mzk",
                    feed_priority::PRIMARY_METROPOLITAN,
                    "Gorzow MZK municipal transit",
                )]),
            RegionSpec::new("poland_trains", "poland")
                .osm(POLAND_VOIVODESHIP_OSM)
                .feeds([poland_trains()]),
        ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polish_wkd_affinity_separates_wkd_and_pkp() {
        let wkd_to_wkd = POLISH_REGION_HOOKS.score_station_anchor(
            Some("peron 1 (WKD)"),
            "Warszawa Zachodnia WKD",
            80.0,
        );
        let wkd_to_pkp = POLISH_REGION_HOOKS.score_station_anchor(
            Some("peron 1 (WKD)"),
            "Warszawa Zachodnia",
            40.0,
        );
        assert!(wkd_to_wkd < wkd_to_pkp);

        let pkp_to_pkp =
            POLISH_REGION_HOOKS.score_station_anchor(Some("peron 2"), "Warszawa Zachodnia", 60.0);
        let pkp_to_wkd = POLISH_REGION_HOOKS.score_station_anchor(
            Some("peron 2"),
            "Warszawa Zachodnia WKD",
            30.0,
        );
        assert!(pkp_to_pkp < pkp_to_wkd);
    }

    #[test]
    fn extracts_peron_hint_from_warsaw_stop_names() {
        assert_eq!(
            extract_peron_hint("Warszawa Zachodnia (Peron 9)"),
            Some(("peron 9".to_string(), "9".to_string()))
        );
        assert_eq!(extract_peron_hint("Warszawa Zachodnia"), None);
    }
}
