use crate::config::{CountrySpec, FeedProfile, NamePolicy, RegionSpec};

pub fn country() -> CountrySpec {
    let estonia = FeedProfile::new("estonia_peatus")
        .with_priority(10)
        .with_description("Estonia Peatus unified nationwide transit")
        .with_names(NamePolicy::generic());

    CountrySpec::new("estonia", NamePolicy::generic()).with_regions([
        RegionSpec::new("estonia", "estonia")
            .osm(["estonia"])
            .feeds([estonia]),
    ])
}
