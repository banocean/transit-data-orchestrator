pub mod config;
pub mod error;
pub mod fast_hash;
pub mod geo;

pub use config::{
    Catalog, CountrySpec, CrossFeedRules, FeedHooks, FeedOverrides, FeedProfile, MatchConfig,
    NamePolicy, OsmLookupView, OsmOverrides, RegionHooks, RegionSpec, RouteSelector,
    StopPlacementMatch, StopRef, StopSelector,
};
pub use error::{MatcherError, MatcherResult};
