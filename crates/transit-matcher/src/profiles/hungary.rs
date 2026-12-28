use crate::config::{CountrySpec, FeedProfile, NamePolicy, RegionSpec, feed_priority};

pub fn country() -> CountrySpec {
    let mut budapest = FeedProfile::new("budapest_bkk")
        .with_priority(feed_priority::PRIMARY_METROPOLITAN)
        .with_description("Budapest BKK: metro, HEV rail, tram, trolleybus, bus, ferry")
        .with_names(NamePolicy::generic());
    budapest.config.modes.subway.max_stop_osm_feature_m = 150.0;

    CountrySpec::new("hungary", NamePolicy::generic()).with_regions([
        RegionSpec::new("hungary", "hungary")
            .osm(["hungary"])
            .feeds([budapest]),
    ])
}
