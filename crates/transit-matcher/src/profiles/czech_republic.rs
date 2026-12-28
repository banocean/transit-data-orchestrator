use crate::config::{CountrySpec, FeedProfile, NamePolicy, RegionSpec};

pub fn country() -> CountrySpec {
    let mut prague = FeedProfile::new("prague_pid")
        .with_priority(10)
        .with_description("Prague Integrated Transport (PID): metro, rail, tram, bus, ferry, funicular")
        .with_names(NamePolicy::czech_slovak());
    prague.config.modes.rail.max_stop_osm_feature_m = 180.0;
    prague.config.modes.subway.max_stop_osm_feature_m = 150.0;

    CountrySpec::new("czech_republic", NamePolicy::czech_slovak()).with_regions([
        RegionSpec::new("czech_republic", "czech_republic")
            .osm(["czech_republic"])
            .feeds([prague]),
    ])
}
