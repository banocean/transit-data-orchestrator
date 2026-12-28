use crate::config::{CountrySpec, FeedProfile, NamePolicy, RegionSpec};

pub fn country() -> CountrySpec {
    let rome = FeedProfile::new("rome_atac")
        .with_priority(10)
        .with_description("Rome ATAC: metro, rail, tram, and bus")
        .with_names(NamePolicy::generic());

    CountrySpec::new("italy", NamePolicy::generic()).with_regions([
        RegionSpec::new("italy_centro", "italy")
            .osm(["italy_centro"])
            .feeds([rome]),
    ])
}
