use crate::config::{CountrySpec, FeedProfile, NamePolicy, RegionSpec, TransitMode};

pub fn country() -> CountrySpec {
    let mut vbb = FeedProfile::new("berlin_vbb")
        .with_priority(10)
        .with_description("Berlin-Brandenburg VBB: S-Bahn, U-Bahn, regional rail, tram, bus, ferry")
        .with_names(NamePolicy::german());
    vbb.config
        .pin_modes_to_station_node(&[TransitMode::Rail, TransitMode::Subway]);
    vbb.config.modes.rail.max_stop_osm_feature_m = 200.0;
    vbb.config.modes.subway.max_stop_osm_feature_m = 150.0;

    CountrySpec::new("germany", NamePolicy::german()).with_regions([
        RegionSpec::new("berlin_brandenburg", "germany")
            .osm(["germany_berlin_brandenburg"])
            .feeds([vbb]),
    ])
}
