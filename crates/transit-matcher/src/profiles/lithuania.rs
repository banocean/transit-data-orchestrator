use crate::config::{CountrySpec, FeedProfile, NamePolicy, RegionSpec};

pub fn country() -> CountrySpec {
    let vilnius = FeedProfile::new("vilnius_judu")
        .with_priority(10)
        .with_description("Vilnius JUDU: bus and trolleybus")
        .with_names(NamePolicy::generic());

    CountrySpec::new("lithuania", NamePolicy::generic()).with_regions([
        RegionSpec::new("lithuania", "lithuania")
            .osm(["lithuania"])
            .feeds([vilnius]),
    ])
}
