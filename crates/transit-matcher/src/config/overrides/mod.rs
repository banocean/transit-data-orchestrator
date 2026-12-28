pub mod cross_feed;
pub mod feed;
pub mod osm;
pub mod selectors;

pub use cross_feed::{ConditionalSuppressRule, CrossFeedRules, CrossFeedStopPairRule};
pub use feed::{
    FeedOverrides, RouteModeRule, StopPairRule, StopPinRule, StopPointPinRule, StopStringRule,
};
pub use osm::{OsmOverrides, OsmPlatformModesOverride, OsmStationNameOverride, OsmWayDirOverride};
pub use selectors::{HitCounter, RouteSelector, StopRef, StopSelector, TrackedRule};

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use transit_registry::TransitMode;

    use super::*;

    #[test]
    fn selectors_match_stably_and_stale_tracking_respects_loaded_feeds() {
        let selector = StopSelector::name_near("Rondo Mogilskie", [19.959, 50.065], 120.0);
        assert!(selector.matches(
            "changed_id_999",
            "Rondo Mogilskie",
            None,
            TransitMode::Tram,
            [19.9591, 50.0651]
        ));
        assert!(!selector.matches(
            "changed_id_999",
            "Rondo Mogilskie",
            None,
            TransitMode::Tram,
            [21.0, 52.0]
        ));

        let rules = CrossFeedRules::new().link_related_stops(
            StopRef::new("warsaw_wtp", StopSelector::name("Centrum")),
            StopRef::new("poland_trains", StopSelector::name("Warszawa Śródmieście")),
        );

        let partial: HashSet<String> = ["warsaw_wtp".to_string()].into_iter().collect();
        assert!(rules.stale_descriptions(&partial).is_empty());

        let both: HashSet<String> = ["warsaw_wtp".to_string(), "poland_trains".to_string()]
            .into_iter()
            .collect();
        assert_eq!(rules.stale_descriptions(&both).len(), 1);
    }
}
