use crate::config::{CountrySpec, FeedProfile, RegionSpec, TransitMode, feed_priority};

use super::names;

pub fn country() -> CountrySpec {
    let mut vienna = FeedProfile::new("vienna_wiener_linien")
        .with_priority(feed_priority::PRIMARY_METROPOLITAN)
        .with_description("Vienna Wiener Linien: U-Bahn, tram, and bus")
        .with_names(names::german());
    vienna
        .config
        .pin_modes_to_station_node(&[TransitMode::Rail, TransitMode::Subway]);
    vienna.config.modes.subway.max_stop_osm_feature_m = 150.0;

    CountrySpec::new("austria", names::german()).with_regions([
        RegionSpec::new("austria", "austria")
            .osm(["austria"])
            .feeds([vienna]),
    ])
}
