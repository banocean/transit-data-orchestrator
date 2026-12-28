use crate::config::{CountrySpec, FeedProfile, NamePolicy, RegionSpec, feed_priority};

pub fn country() -> CountrySpec {
    let vilnius = FeedProfile::new("vilnius_judu")
        .with_priority(feed_priority::PRIMARY_METROPOLITAN)
        .with_description("Vilnius JUDU: bus and trolleybus")
        .with_names(NamePolicy::generic());

    CountrySpec::new("lithuania", NamePolicy::generic()).with_regions([
        RegionSpec::new("lithuania", "lithuania")
            .osm(["lithuania"])
            .feeds([vilnius]),
    ])
}
