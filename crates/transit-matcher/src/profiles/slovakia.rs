use crate::config::{CountrySpec, FeedProfile, NamePolicy, RegionSpec};

pub fn country() -> CountrySpec {
    let bratislava = FeedProfile::new("bratislava_idsbk")
        .with_priority(10)
        .with_description("Bratislava IDS BK regional and urban transit")
        .with_names(NamePolicy::czech_slovak());

    CountrySpec::new("slovakia", NamePolicy::czech_slovak()).with_regions([
        RegionSpec::new("slovakia", "slovakia")
            .osm(["slovakia"])
            .feeds([bratislava]),
    ])
}
