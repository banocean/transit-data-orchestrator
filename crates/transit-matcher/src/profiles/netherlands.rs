use crate::config::{CountrySpec, FeedProfile, NamePolicy, RegionSpec};

pub fn country() -> CountrySpec {
    let mut nl = FeedProfile::new("netherlands_ovapi")
        .with_priority(10)
        .with_description("Netherlands OVapi nationwide transit: rail, metro, tram, bus, ferry")
        .with_names(NamePolicy::generic());
    nl.config.modes.rail.max_stop_osm_feature_m = 200.0;

    CountrySpec::new("netherlands", NamePolicy::generic()).with_regions([
        RegionSpec::new("netherlands", "netherlands")
            .osm(["netherlands"])
            .feeds([nl]),
    ])
}
