use std::collections::HashSet;

use serde::Serialize;
use transit_registry::TransitMode;

use super::selectors::{RouteSelector, StopRef, TrackedRule};

#[derive(Debug, Clone, Serialize)]
pub struct ConditionalSuppressRule {
    pub target_feed: String,
    pub selector: RouteSelector,
    pub when_feed_present: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CrossFeedStopPairRule {
    pub left: StopRef,
    pub right: StopRef,
}

/// Country-level or global rules spanning multiple GTFS feeds (even across different regions).
#[derive(Debug, Clone, Default, Serialize)]
pub struct CrossFeedRules {
    pub suppress_routes: Vec<TrackedRule<ConditionalSuppressRule>>,
    pub link_transfers: Vec<TrackedRule<CrossFeedStopPairRule>>,
    pub force_stop_merges: Vec<TrackedRule<CrossFeedStopPairRule>>,
    pub forbid_stop_merges: Vec<TrackedRule<CrossFeedStopPairRule>>,
}

impl CrossFeedRules {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.suppress_routes.is_empty()
            && self.link_transfers.is_empty()
            && self.force_stop_merges.is_empty()
            && self.forbid_stop_merges.is_empty()
    }

    /// Suppresses all routes matching `agency_id` inside `target_feed` whenever `preferred_feed`
    /// is also included in the current build.
    pub fn suppress_agency_when_feed_present(
        mut self,
        target_feed: impl Into<String>,
        agency_id: impl Into<String>,
        preferred_feed: impl Into<String>,
    ) -> Self {
        self.suppress_routes
            .push(TrackedRule::new(ConditionalSuppressRule {
                target_feed: target_feed.into(),
                selector: RouteSelector::agency(agency_id),
                when_feed_present: preferred_feed.into(),
            }));
        self
    }

    /// Suppresses routes matching `selector` inside `target_feed` when `preferred_feed` is loaded.
    pub fn suppress_route_when_feed_present(
        mut self,
        target_feed: impl Into<String>,
        selector: RouteSelector,
        preferred_feed: impl Into<String>,
    ) -> Self {
        self.suppress_routes
            .push(TrackedRule::new(ConditionalSuppressRule {
                target_feed: target_feed.into(),
                selector,
                when_feed_present: preferred_feed.into(),
            }));
        self
    }

    /// Explicitly links two stops across feeds as a transfer pair.
    pub fn link_transfer(mut self, left: StopRef, right: StopRef) -> Self {
        self.link_transfers
            .push(TrackedRule::new(CrossFeedStopPairRule { left, right }));
        self
    }

    /// Forces two stops from different feeds to merge into a single canonical stop.
    pub fn force_stop_merge(mut self, left: StopRef, right: StopRef) -> Self {
        self.force_stop_merges
            .push(TrackedRule::new(CrossFeedStopPairRule { left, right }));
        self
    }

    /// Prevents two stops from different feeds from merging into the same canonical stop.
    pub fn forbid_stop_merge(mut self, left: StopRef, right: StopRef) -> Self {
        self.forbid_stop_merges
            .push(TrackedRule::new(CrossFeedStopPairRule { left, right }));
        self
    }

    pub fn extend_from(&mut self, other: &Self) {
        self.suppress_routes
            .extend(other.suppress_routes.iter().cloned());
        self.link_transfers
            .extend(other.link_transfers.iter().cloned());
        self.force_stop_merges
            .extend(other.force_stop_merges.iter().cloned());
        self.forbid_stop_merges
            .extend(other.forbid_stop_merges.iter().cloned());
    }

    pub fn reset_hits(&self) {
        for entry in &self.suppress_routes {
            entry.reset();
        }
        for entry in &self.link_transfers {
            entry.reset();
        }
        for entry in &self.force_stop_merges {
            entry.reset();
        }
        for entry in &self.forbid_stop_merges {
            entry.reset();
        }
    }

    /// Returns `true` if a route in `feed_id` should be suppressed because a preferred feed is loaded.
    pub fn is_route_suppressed(
        &self,
        feed_id: &str,
        route_id: &str,
        short_name: &str,
        agency_id: &str,
        mode: Option<TransitMode>,
        active_feeds: &HashSet<String>,
    ) -> bool {
        for entry in &self.suppress_routes {
            if entry.rule.target_feed == feed_id
                && active_feeds.contains(&entry.rule.when_feed_present)
                && entry
                    .rule
                    .selector
                    .matches_route(route_id, short_name, agency_id, mode)
            {
                entry.record_hit();
                return true;
            }
        }
        false
    }

    /// Reports stale cross-feed rules only when all feeds referenced by that rule were loaded.
    pub fn stale_descriptions(&self, loaded_feeds: &HashSet<String>) -> Vec<String> {
        let mut stale = Vec::new();
        for entry in &self.suppress_routes {
            if loaded_feeds.contains(&entry.rule.target_feed)
                && loaded_feeds.contains(&entry.rule.when_feed_present)
                && entry.hits() == 0
            {
                stale.push(format!(
                    "cross_feed: suppress({}, {} when {} present)",
                    entry.rule.target_feed, entry.rule.selector, entry.rule.when_feed_present
                ));
            }
        }
        for entry in &self.link_transfers {
            if loaded_feeds.contains(&entry.rule.left.feed_id)
                && loaded_feeds.contains(&entry.rule.right.feed_id)
                && entry.hits() == 0
            {
                stale.push(format!(
                    "cross_feed: link_transfer({}, {})",
                    entry.rule.left, entry.rule.right
                ));
            }
        }
        for entry in &self.force_stop_merges {
            if loaded_feeds.contains(&entry.rule.left.feed_id)
                && loaded_feeds.contains(&entry.rule.right.feed_id)
                && entry.hits() == 0
            {
                stale.push(format!(
                    "cross_feed: force_stop_merge({}, {})",
                    entry.rule.left, entry.rule.right
                ));
            }
        }
        for entry in &self.forbid_stop_merges {
            if loaded_feeds.contains(&entry.rule.left.feed_id)
                && loaded_feeds.contains(&entry.rule.right.feed_id)
                && entry.hits() == 0
            {
                stale.push(format!(
                    "cross_feed: forbid_stop_merge({}, {})",
                    entry.rule.left, entry.rule.right
                ));
            }
        }
        stale
    }

    pub fn describe_all(&self) -> Vec<String> {
        let mut descriptions = Vec::new();
        for entry in &self.suppress_routes {
            descriptions.push(format!(
                "suppress_route({}: {} when {} present)",
                entry.rule.target_feed, entry.rule.selector, entry.rule.when_feed_present
            ));
        }
        for entry in &self.link_transfers {
            descriptions.push(format!(
                "link_transfer({}, {})",
                entry.rule.left, entry.rule.right
            ));
        }
        for entry in &self.force_stop_merges {
            descriptions.push(format!(
                "force_stop_merge({}, {})",
                entry.rule.left, entry.rule.right
            ));
        }
        for entry in &self.forbid_stop_merges {
            descriptions.push(format!(
                "forbid_stop_merge({}, {})",
                entry.rule.left, entry.rule.right
            ));
        }
        descriptions
    }
}
