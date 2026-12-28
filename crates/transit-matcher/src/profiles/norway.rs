use crate::config::{CountrySpec, FeedProfile, NamePolicy, RegionSpec, feed_priority};

pub fn country() -> CountrySpec {
    let mut norway = FeedProfile::new("norway_entur")
        .with_priority(feed_priority::PRIMARY_METROPOLITAN)
        .with_description("Norway Entur nationwide transit: rail, metro, tram, bus, ferry, aerial")
        .with_names(NamePolicy::generic());
    norway.config.modes.rail.max_stop_osm_feature_m = 200.0;

    CountrySpec::new("norway", NamePolicy::generic()).with_regions([
        RegionSpec::new("norway", "norway")
            .osm(["norway"])
            .feeds([norway]),
    ])
}
