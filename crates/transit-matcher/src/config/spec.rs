use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::error::{MatcherError, MatcherResult};

use super::hooks::{DEFAULT_FEED_HOOKS, DEFAULT_REGION_HOOKS, FeedHooks, RegionHooks};
use super::{CrossFeedRules, FeedOverrides, MatchConfig, NamePolicy, OsmOverrides};

/// Standard merge-priority tiers for [`FeedProfile::priority`].
///
/// Lower numeric values carry higher authority when multiple feeds merge onto the same
/// canonical stop (for example, choosing the canonical `display_name`).
pub mod feed_priority {
    /// Primary metropolitan or dominant regional transit authority (e.g. Warsaw WTP, Vienna Wiener Linien).
    pub const PRIMARY_METROPOLITAN: u8 = 10;
    /// Secondary or complementary regional/suburban operator (e.g. suburban rail, secondary city bus feed).
    pub const SECONDARY_OPERATOR: u8 = 20;
    /// Smaller municipal transit operator within a broader region.
    pub const LOCAL_MUNICIPAL: u8 = 30;
    /// Nationwide rail aggregator feed that overlaps with local municipal feeds.
    pub const NATIONAL_RAIL: u8 = 40;
    /// Default fallback priority when no explicit tier is configured.
    pub const DEFAULT: u8 = 50;
}

/// Full matching configuration for a single GTFS feed/operator.
#[derive(Clone)]
pub struct FeedProfile {
    /// Feed identifier matching `crates/transit-fetcher/feeds/*.json` (e.g. `"warsaw_wtp"`).
    pub id: String,
    /// Human-readable description printed by `transit-matcher config list / show`.
    pub description: String,
    /// Deterministic merge priority (lower value = higher authority when merging across feeds).
    pub priority: u8,
    /// Complete matching/snapping/routing configuration.
    pub config: MatchConfig,
    /// Composable language/code naming policy.
    pub names: NamePolicy,
    /// Structured selector-based one-off overrides (tracked for staleness).
    pub overrides: FeedOverrides,
    /// Optional operator-specific Rust hooks.
    pub hooks: &'static dyn FeedHooks,
}

impl FeedProfile {
    pub fn new(id: impl Into<String>) -> Self {
        let id = id.into();
        Self {
            description: format!("Standard profile for {id}"),
            id,
            priority: feed_priority::DEFAULT,
            config: MatchConfig::default(),
            names: NamePolicy::generic(),
            overrides: FeedOverrides::default(),
            hooks: &DEFAULT_FEED_HOOKS,
        }
    }

    pub fn with_priority(mut self, priority: u8) -> Self {
        self.priority = priority;
        self
    }

    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    pub fn with_names(mut self, names: NamePolicy) -> Self {
        self.names = names;
        self
    }

    pub fn with_hooks(mut self, hooks: &'static dyn FeedHooks) -> Self {
        self.hooks = hooks;
        self
    }

    pub fn gtfs_path(&self, gtfs_dir: &Path) -> PathBuf {
        gtfs_dir.join(format!("{}.zip", self.id))
    }

    pub fn validate(&self) -> MatcherResult<()> {
        self.config.validate(&self.id)
    }
}

/// A geographic matching batch pairing one or more OSM extracts with the GTFS feeds inside them.
#[derive(Clone)]
pub struct RegionSpec {
    pub id: String,
    pub country: String,
    /// OSM extract IDs matching `crates/transit-fetcher/feeds/*.json` (without `.osm.pbf`).
    pub osm_extracts: Vec<String>,
    /// Region-level OSM tag overrides (for fixing broken upstream OSM ways/platforms).
    pub osm_overrides: OsmOverrides,
    /// Region-level OSM assembly hooks (inherited from [`CountrySpec`] by default).
    pub region_hooks: &'static dyn RegionHooks,
    /// Station name normalization policy used during OSM anatomy assembly.
    pub station_names: NamePolicy,
    /// GTFS feeds matched in this region.
    pub feeds: Vec<FeedProfile>,
}

impl RegionSpec {
    pub fn new(id: impl Into<String>, country: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            country: country.into(),
            osm_extracts: Vec::new(),
            osm_overrides: OsmOverrides::default(),
            region_hooks: &DEFAULT_REGION_HOOKS,
            station_names: NamePolicy::generic(),
            feeds: Vec::new(),
        }
    }

    pub fn osm<I, S>(mut self, extracts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.osm_extracts = extracts.into_iter().map(Into::into).collect();
        self
    }

    pub fn feeds<I>(mut self, feeds: I) -> Self
    where
        I: IntoIterator<Item = FeedProfile>,
    {
        self.feeds = feeds.into_iter().collect();
        self
    }

    pub fn with_osm_overrides(mut self, overrides: OsmOverrides) -> Self {
        self.osm_overrides = overrides;
        self
    }

    pub fn with_region_hooks(mut self, hooks: &'static dyn RegionHooks) -> Self {
        self.region_hooks = hooks;
        self
    }

    pub fn with_station_names(mut self, names: NamePolicy) -> Self {
        self.station_names = names;
        self
    }

    /// Computes the union of OSM extraction requirements across all feeds in this region.
    pub fn effective_osm_config(&self) -> MatchConfig {
        MatchConfig::union_osm_requirements(self.feeds.iter().map(|feed| &feed.config))
    }

    /// Returns `true` if any feed in this region requires road/bus OSM ways.
    pub fn needs_buses(&self) -> bool {
        self.feeds
            .iter()
            .any(|feed| feed.config.includes_road_modes())
    }

    pub fn osm_paths(&self, osm_dir: &Path) -> Vec<PathBuf> {
        self.osm_extracts
            .iter()
            .map(|id| osm_dir.join(format!("{id}.osm.pbf")))
            .collect()
    }

    pub fn validate(&self) -> MatcherResult<()> {
        if self.osm_extracts.is_empty() {
            return Err(MatcherError::config(
                &self.id,
                "region must reference at least one OSM extract",
            ));
        }
        if self.feeds.is_empty() {
            return Err(MatcherError::config(
                &self.id,
                "region must contain at least one GTFS feed",
            ));
        }
        let mut seen_feeds = HashSet::new();
        for feed in &self.feeds {
            if !seen_feeds.insert(feed.id.as_str()) {
                return Err(MatcherError::config(
                    &self.id,
                    format!("duplicate feed id '{}' in region '{}'", feed.id, self.id),
                ));
            }
            feed.validate()?;
        }
        self.effective_osm_config()
            .validate(&format!("region:{}", self.id))?;
        Ok(())
    }
}

/// Country-level bundle grouping shared naming conventions, OSM assembly hooks, cross-feed rules,
/// and all geographic regions belonging to that country.
#[derive(Clone)]
pub struct CountrySpec {
    pub id: String,
    pub name_policy: NamePolicy,
    pub region_hooks: &'static dyn RegionHooks,
    pub cross_feed: CrossFeedRules,
    pub regions: Vec<RegionSpec>,
}

impl CountrySpec {
    pub fn new(id: impl Into<String>, name_policy: NamePolicy) -> Self {
        Self {
            id: id.into(),
            name_policy,
            region_hooks: &DEFAULT_REGION_HOOKS,
            cross_feed: CrossFeedRules::default(),
            regions: Vec::new(),
        }
    }

    pub fn with_region_hooks(mut self, hooks: &'static dyn RegionHooks) -> Self {
        self.region_hooks = hooks;
        self
    }

    pub fn with_cross_feed(mut self, rules: CrossFeedRules) -> Self {
        self.cross_feed = rules;
        self
    }

    /// Attaches regions, automatically inheriting country-level `region_hooks`, `station_names`,
    /// and feed `NamePolicy` for any region/feed that left them at default.
    pub fn with_regions<I>(mut self, regions: I) -> Self
    where
        I: IntoIterator<Item = RegionSpec>,
    {
        self.regions = regions
            .into_iter()
            .map(|mut region| {
                if region.region_hooks.name() == DEFAULT_REGION_HOOKS.name() {
                    region.region_hooks = self.region_hooks;
                }
                if region.station_names.name == "generic" {
                    region.station_names = self.name_policy.clone();
                }
                for feed in &mut region.feeds {
                    if feed.names.name == "generic" {
                        feed.names = self.name_policy.clone();
                    }
                }
                region
            })
            .collect();
        self
    }
}

/// Complete catalog of all countries, regions, feeds, and cross-feed rules.
#[derive(Clone)]
pub struct Catalog {
    pub countries: Vec<CountrySpec>,
    pub global_cross_feed: CrossFeedRules,
}

impl Catalog {
    pub fn all_regions(&self) -> impl Iterator<Item = &RegionSpec> {
        self.countries
            .iter()
            .flat_map(|country| country.regions.iter())
    }

    pub fn all_feeds(&self) -> impl Iterator<Item = (&RegionSpec, &FeedProfile)> {
        self.all_regions()
            .flat_map(|region| region.feeds.iter().map(move |feed| (region, feed)))
    }

    pub fn find_region(&self, id: &str) -> Option<&RegionSpec> {
        self.all_regions().find(|region| region.id == id)
    }

    pub fn find_feed(&self, feed_id: &str) -> Option<(&RegionSpec, &FeedProfile)> {
        self.all_feeds().find(|(_, feed)| feed.id == feed_id)
    }

    /// Collects all applicable cross-feed rules (global + every country touched by `selected_regions`).
    pub fn merged_cross_feed_rules(&self, selected_regions: &[RegionSpec]) -> CrossFeedRules {
        let selected_countries: HashSet<&str> = selected_regions
            .iter()
            .map(|region| region.country.as_str())
            .collect();
        let mut merged = self.global_cross_feed.clone();
        for country in &self.countries {
            if selected_countries.contains(country.id.as_str()) {
                merged.extend_from(&country.cross_feed);
            }
        }
        merged
    }

    /// Selects regions filtered by optional country, region, and/or feed IDs, ordering bus+rail
    /// regions before rail-only regions so shared PBF extracts can reuse captured rail anatomy.
    pub fn build_execution_plan(
        &self,
        countries: Option<&[String]>,
        regions: Option<&[String]>,
        feeds: Option<&[String]>,
    ) -> MatcherResult<Vec<RegionSpec>> {
        let mut selected = Vec::new();

        if let Some(country_ids) = countries {
            for country_id in country_ids {
                if !self.countries.iter().any(|country| country.id == *country_id) {
                    return Err(MatcherError::not_found("country", country_id));
                }
            }
        }
        if let Some(region_ids) = regions {
            for region_id in region_ids {
                if self.find_region(region_id).is_none() {
                    return Err(MatcherError::not_found("region", region_id));
                }
            }
        }
        if let Some(feed_ids) = feeds {
            for feed_id in feed_ids {
                if self.find_feed(feed_id).is_none() {
                    return Err(MatcherError::not_found("feed", feed_id));
                }
            }
        }

        for region in self.all_regions() {
            if let Some(country_filter) = countries
                && !country_filter
                    .iter()
                    .any(|country_id| country_id == &region.country)
            {
                continue;
            }
            if let Some(region_filter) = regions
                && !region_filter
                    .iter()
                    .any(|region_id| region_id == &region.id)
            {
                continue;
            }
            let mut cloned = region.clone();
            if let Some(feed_filter) = feeds {
                cloned
                    .feeds
                    .retain(|feed| feed_filter.iter().any(|feed_id| feed_id == &feed.id));
                if cloned.feeds.is_empty() {
                    continue;
                }
            }
            selected.push(cloned);
        }

        selected.sort_by_key(|region| !region.needs_buses());
        Ok(selected)
    }

    /// Validates every country, region, feed, and uniqueness constraint in the catalog.
    pub fn validate_all(&self) -> MatcherResult<()> {
        let mut seen_countries = HashSet::new();
        let mut seen_regions = HashSet::new();
        let mut seen_feeds = HashSet::new();

        for country in &self.countries {
            if !seen_countries.insert(country.id.as_str()) {
                return Err(MatcherError::config(
                    &country.id,
                    format!("duplicate country id '{}'", country.id),
                ));
            }
            for region in &country.regions {
                if !seen_regions.insert(region.id.as_str()) {
                    return Err(MatcherError::config(
                        &region.id,
                        format!("duplicate region id '{}'", region.id),
                    ));
                }
                if region.country != country.id {
                    return Err(MatcherError::config(
                        &region.id,
                        format!(
                            "region '{}' declares country '{}' inside country '{}'",
                            region.id, region.country, country.id
                        ),
                    ));
                }
                region.validate()?;
                for feed in &region.feeds {
                    if !seen_feeds.insert(feed.id.as_str()) {
                        return Err(MatcherError::config(
                            &feed.id,
                            format!("duplicate feed id '{}' across catalog", feed.id),
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}
