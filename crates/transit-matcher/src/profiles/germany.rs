use crate::config::{CountrySpec, FeedProfile, RegionSpec, TransitMode, feed_priority};

use super::names;

pub fn country() -> CountrySpec {
    let mut berlin_vbb = FeedProfile::new("berlin_vbb")
        .with_priority(feed_priority::PRIMARY_METROPOLITAN)
        .with_description("Berlin-Brandenburg VBB: S-Bahn, U-Bahn, regional rail, tram, bus, ferry")
        .with_names(names::german());
    berlin_vbb
        .config
        .pin_modes_to_station_node(&[TransitMode::Rail, TransitMode::Subway]);
    berlin_vbb.config.modes.rail.max_stop_osm_feature_m = 200.0;
    berlin_vbb.config.modes.subway.max_stop_osm_feature_m = 150.0;

    CountrySpec::new("germany", names::german()).with_regions([
        RegionSpec::new("berlin_brandenburg", "germany")
            .osm(["germany_berlin_brandenburg"])
            .feeds([berlin_vbb]),
    ])
}
