use crate::config::{CountrySpec, FeedProfile, RegionSpec, feed_priority};

use super::names;

pub fn country() -> CountrySpec {
    let bratislava = FeedProfile::new("bratislava_idsbk")
        .with_priority(feed_priority::PRIMARY_METROPOLITAN)
        .with_description("Bratislava IDS BK regional and urban transit")
        .with_names(names::czech_slovak());

    CountrySpec::new("slovakia", names::czech_slovak()).with_regions([
        RegionSpec::new("slovakia", "slovakia")
            .osm(["slovakia"])
            .feeds([bratislava]),
    ])
}
