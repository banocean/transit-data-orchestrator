use crate::config::{CountrySpec, FeedProfile, NamePolicy, RegionSpec, feed_priority};

pub fn country() -> CountrySpec {
    let mut netherlands = FeedProfile::new("netherlands_ovapi")
        .with_priority(feed_priority::PRIMARY_METROPOLITAN)
        .with_description("Netherlands OVapi nationwide transit: rail, metro, tram, bus, ferry")
        .with_names(NamePolicy::generic());
    netherlands.config.modes.rail.max_stop_osm_feature_m = 200.0;

    CountrySpec::new("netherlands", NamePolicy::generic()).with_regions([
        RegionSpec::new("netherlands", "netherlands")
            .osm(["netherlands"])
            .feeds([netherlands]),
    ])
}
