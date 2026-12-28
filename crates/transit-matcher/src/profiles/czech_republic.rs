use crate::config::{CountrySpec, FeedProfile, RegionSpec, feed_priority};

use super::names;

pub fn country() -> CountrySpec {
    let mut prague = FeedProfile::new("prague_pid")
        .with_priority(feed_priority::PRIMARY_METROPOLITAN)
        .with_description(
            "Prague Integrated Transport (PID): metro, rail, tram, bus, ferry, funicular",
        )
        .with_names(names::czech_slovak());
    prague.config.modes.rail.max_stop_osm_feature_m = 180.0;
    prague.config.modes.subway.max_stop_osm_feature_m = 150.0;

    CountrySpec::new("czech_republic", names::czech_slovak()).with_regions([
        RegionSpec::new("czech_republic", "czech_republic")
            .osm(["czech_republic"])
            .feeds([prague]),
    ])
}
