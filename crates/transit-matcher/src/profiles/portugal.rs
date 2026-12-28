use crate::config::{CountrySpec, FeedProfile, NamePolicy, RegionSpec};

pub fn country() -> CountrySpec {
    let lisbon = FeedProfile::new("lisbon_carris_metropolitana")
        .with_priority(10)
        .with_description("Lisbon Carris Metropolitana bus network")
        .with_names(NamePolicy::generic());

    CountrySpec::new("portugal", NamePolicy::generic()).with_regions([
        RegionSpec::new("portugal", "portugal")
            .osm(["portugal"])
            .feeds([lisbon]),
    ])
}
