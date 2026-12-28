use crate::config::{
    CrossFeedRules, CountrySpec, FeedHooks, FeedProfile, NamePolicy, RegionHooks, RegionSpec,
    StopCandidateContext, StopCandidateKind, StopPlacementMatch, StopResolveContext, TransitMode,
};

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

/// Polish OSM station anatomy rules (e.g. separating WKD platforms from PKP mainline stations).
pub struct PolishRegionHooks;

fn mentions_wkd(text: &str) -> bool {
    text.split(|ch: char| !ch.is_alphanumeric())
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
        .take_while(|ch| ch.is_ascii_alphanumeric())
        .collect();
    if number.is_empty() || !number.chars().next().is_some_and(|ch| ch.is_ascii_digit()) {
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

    fn resolve_stop_override(&self, ctx: &StopResolveContext<'_>) -> Option<StopPlacementMatch> {
        if ctx.mode != TransitMode::Rail {
            return None;
        }
        let (peron_label, peron_number) = extract_peron_hint(ctx.raw_name)?;
        let radius = ctx.config.modes.rail.max_stop_osm_feature_m.max(180.0);
        let mut matched = ctx
            .osm
            .find_platform_by_ref_or_name(ctx.gtfs_point, ctx.mode, &peron_label, radius, ctx.config)
            .or_else(|| {
                ctx.osm.find_platform_by_ref_or_name(
                    ctx.gtfs_point,
                    ctx.mode,
                    &peron_number,
                    radius,
                    ctx.config,
                )
            })?;
        matched.pin_single_platform = true;
        matched.reason = "hook:warsaw_peron_hint";
        Some(matched)
    }

    fn adjust_candidate_score(&self, ctx: &StopCandidateContext<'_>, base_score: f64) -> f64 {
        if ctx.mode != TransitMode::Rail || ctx.kind != StopCandidateKind::StationNode {
            return base_score;
        }
        let Some(osm_name) = ctx.osm_name else {
            return base_score;
        };
        let stop_wkd = mentions_wkd(ctx.clean_name);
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
        .with_names(NamePolicy::polish())
}

fn warsaw_wtp() -> FeedProfile {
    let mut feed = polish_feed(
        "warsaw_wtp",
        10,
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
    let mut feed = polish_feed("warsaw_wkd", 20, "Warsaw WKD suburban railway");
    feed.config.include_buses = false;
    feed.config.pin_modes_to_station_node(&[TransitMode::Rail]);
    feed.config.modes.rail.max_stop_osm_feature_m = 200.0;
    feed.hooks = &WARSAW_RAIL_HOOKS;
    feed
}

fn wroclaw_mpk() -> FeedProfile {
    let mut feed = polish_feed("wroclaw_mpk", 10, "Wroclaw MPK: tram and bus");
    feed.config.stop_matching.match_by_name_and_code = true;
    feed.config.stop_names.trailing_code_min_digits = 1;
    feed.config
        .pin_modes_to_station_node(&[TransitMode::Rail, TransitMode::Subway]);
    feed.config.modes.tram.max_stop_osm_feature_m = 60.0;
    feed.config.modes.bus.max_stop_osm_feature_m = 60.0;
    feed
}

fn krakow_ztp_tram() -> FeedProfile {
    let mut feed = polish_feed("krakow_ztp_tram", 10, "Krakow ZTP tram network");
    feed.config.include_buses = false;
    feed
}

fn poland_trains() -> FeedProfile {
    let mut feed = polish_feed(
        "poland_trains",
        25,
        "Nationwide Polish railway timetable (PKP / regional operators)",
    );
    feed.config.include_buses = false;
    feed.config.pin_modes_to_station_node(&[TransitMode::Rail]);
    feed.config.modes.rail.max_stop_osm_feature_m = 250.0;
    feed.hooks = &WARSAW_RAIL_HOOKS;
    feed
}

pub fn country() -> CountrySpec {
    CountrySpec::new("poland", NamePolicy::polish())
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
                    polish_feed("radom_mzdik", 30, "Radom MZDiK municipal transit"),
                    polish_feed("plock_km", 30, "Plock KM municipal transit"),
                ]),
            RegionSpec::new("malopolskie", "poland")
                .osm(["poland_malopolskie"])
                .feeds([
                    krakow_ztp_tram(),
                    polish_feed("krakow_ztp_bus", 20, "Krakow ZTP bus network"),
                    polish_feed("tarnow_zdik", 30, "Tarnow ZDiK municipal transit"),
                ]),
            RegionSpec::new("dolnoslaskie", "poland")
                .osm(["poland_dolnoslaskie"])
                .feeds([wroclaw_mpk()]),
            RegionSpec::new("pomorskie", "poland")
                .osm(["poland_pomorskie"])
                .feeds([polish_feed("gdansk_ztm", 10, "Gdansk ZTM municipal transit")]),
            RegionSpec::new("slaskie", "poland")
                .osm(["poland_slaskie"])
                .feeds([
                    polish_feed("gzm_ztm", 10, "Upper Silesian-Zaglebie Metropolis ZTM"),
                    polish_feed("czestochowa_mpk", 20, "Czestochowa MPK municipal transit"),
                    polish_feed("rybnik_km", 20, "Rybnik KM municipal transit"),
                ]),
            RegionSpec::new("wielkopolskie", "poland")
                .osm(["poland_wielkopolskie"])
                .feeds([polish_feed("poznan_ztm", 10, "Poznan ZTM municipal transit")]),
            RegionSpec::new("zachodniopomorskie", "poland")
                .osm(["poland_zachodniopomorskie"])
                .feeds([polish_feed(
                    "szczecin_zditm",
                    10,
                    "Szczecin ZDiTM municipal transit",
                )]),
            RegionSpec::new("podlaskie", "poland")
                .osm(["poland_podlaskie"])
                .feeds([polish_feed(
                    "bialystok_bkm",
                    10,
                    "Bialystok BKM municipal transit",
                )]),
            RegionSpec::new("kujawsko_pomorskie", "poland")
                .osm(["poland_kujawsko_pomorskie"])
                .feeds([
                    polish_feed("bydgoszcz_zdmikp", 10, "Bydgoszcz ZDMiKP municipal transit"),
                    polish_feed("torun_mzk", 20, "Torun MZK municipal transit"),
                ]),
            RegionSpec::new("lodzkie", "poland")
                .osm(["poland_lodzkie"])
                .feeds([polish_feed("lodz_mpk", 10, "Lodz MPK municipal transit")]),
            RegionSpec::new("lubelskie", "poland")
                .osm(["poland_lubelskie"])
                .feeds([polish_feed("lublin_ztm", 10, "Lublin ZTM municipal transit")]),
            RegionSpec::new("warminsko_mazurskie", "poland")
                .osm(["poland_warminsko_mazurskie"])
                .feeds([
                    polish_feed("olsztyn_zdzit", 10, "Olsztyn ZDZiT municipal transit"),
                    polish_feed("elblag_zkm", 20, "Elblag ZKM municipal transit"),
                ]),
            RegionSpec::new("podkarpackie", "poland")
                .osm(["poland_podkarpackie"])
                .feeds([polish_feed(
                    "rzeszow_ztm",
                    10,
                    "Rzeszow ZTM municipal transit",
                )]),
            RegionSpec::new("opolskie", "poland")
                .osm(["poland_opolskie"])
                .feeds([polish_feed("opole_mzk", 10, "Opole MZK municipal transit")]),
            RegionSpec::new("swietokrzyskie", "poland")
                .osm(["poland_swietokrzyskie"])
                .feeds([polish_feed("kielce_ztm", 10, "Kielce ZTM municipal transit")]),
            RegionSpec::new("lubuskie", "poland")
                .osm(["poland_lubuskie"])
                .feeds([polish_feed("gorzow_mzk", 10, "Gorzow MZK municipal transit")]),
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
