use std::collections::HashSet;

use transit_registry::TransitMode;

use crate::config::hooks::RawRouteInfo;
use crate::config::{CrossFeedRules, FeedProfile};
use crate::geo::{BoundingBox, is_valid_wgs84};

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct GtfsLoadStats {
    pub routes_loaded: usize,
    pub routes_ignored: usize,
    pub routes_suppressed: usize,
    pub patterns_loaded: usize,
    pub stops_loaded: usize,
    pub malformed_stop_rows: usize,
    pub malformed_shape_rows: usize,
    pub malformed_stop_time_rows: usize,
    pub outlier_stops_excluded_from_bbox: usize,
}

#[derive(Debug, Clone)]
pub struct GtfsStopEntry {
    pub stop_id: String,
    pub raw_name: String,
    pub clean_name: String,
    pub clean_code: Option<String>,
    pub parent_station: Option<String>,
    pub point: [f64; 2],
    pub mode: TransitMode,
}

#[derive(Debug, Clone)]
pub struct GtfsRoutePattern {
    pub route_id: String,
    pub agency_id: String,
    pub route_short_name: String,
    pub route_long_name: String,
    pub headsign: String,
    pub shape_id: String,
    pub mode: TransitMode,
    pub points: Vec<[f64; 2]>,
    pub ordered_stop_ids: Vec<String>,
    pub force_raw_gtfs_shape: bool,
}

#[derive(Debug, Clone)]
pub struct GtfsData {
    pub feed_id: String,
    pub patterns: Vec<GtfsRoutePattern>,
    pub stops: Vec<GtfsStopEntry>,
    pub bbox: BoundingBox,
    pub stats: GtfsLoadStats,
}

/// Filters geographic outliers using Tukey's IQR fence with a minimum band so regional feeds
/// keep border stations while rejecting swapped lat/lng or corrupt coordinates.
pub fn compute_outlier_filtered_bbox(points: &[[f64; 2]]) -> (BoundingBox, usize) {
    let valid_points: Vec<[f64; 2]> = points
        .iter()
        .copied()
        .filter(|point| is_valid_wgs84(point[0], point[1]))
        .collect();
    if valid_points.is_empty() {
        return (BoundingBox::empty(), 0);
    }
    if valid_points.len() < 5 {
        let mut bbox = BoundingBox::empty();
        for point in valid_points {
            bbox.include(point);
        }
        return (bbox, 0);
    }

    let mut lngs: Vec<f64> = valid_points.iter().map(|point| point[0]).collect();
    let mut lats: Vec<f64> = valid_points.iter().map(|point| point[1]).collect();
    lngs.sort_unstable_by(f64::total_cmp);
    lats.sort_unstable_by(f64::total_cmp);

    let first_quartile_index = lngs.len() / 4;
    let third_quartile_index = (lngs.len() * 3) / 4;
    let (lng_q1, lng_q3) = (lngs[first_quartile_index], lngs[third_quartile_index]);
    let (lat_q1, lat_q3) = (lats[first_quartile_index], lats[third_quartile_index]);

    let lng_margin = ((lng_q3 - lng_q1) * 6.0).max(2.5);
    let lat_margin = ((lat_q3 - lat_q1) * 6.0).max(2.5);
    let (min_valid_lng, max_valid_lng) = (lng_q1 - lng_margin, lng_q3 + lng_margin);
    let (min_valid_lat, max_valid_lat) = (lat_q1 - lat_margin, lat_q3 + lat_margin);

    let mut bbox = BoundingBox::empty();
    let mut excluded_count = 0usize;
    for point in valid_points {
        if point[0] >= min_valid_lng
            && point[0] <= max_valid_lng
            && point[1] >= min_valid_lat
            && point[1] <= max_valid_lat
        {
            bbox.include(point);
        } else {
            excluded_count += 1;
        }
    }
    (bbox, excluded_count)
}

pub(crate) enum RouteDecision {
    Keep(TransitMode),
    Suppressed,
    Ignored,
    UnsupportedMode,
}

/// Evaluates route mode classification, cross-feed suppression, and feed-level route ignores.
pub(crate) fn evaluate_route(
    profile: &FeedProfile,
    raw: &RawRouteInfo<'_>,
    cross_feed: &CrossFeedRules,
    active_feeds: &HashSet<String>,
) -> RouteDecision {
    let default_mode = profile.config.gtfs_route_mode(raw.route_type);
    let mode = profile
        .overrides
        .route_mode_override(
            raw.route_id,
            raw.route_short_name,
            raw.agency_id,
            default_mode,
        )
        .or_else(|| {
            profile
                .hooks
                .classify_route_mode(raw, &profile.config)
                .unwrap_or(default_mode)
        });

    if cross_feed.is_route_suppressed(
        &profile.id,
        raw.route_id,
        raw.route_short_name,
        raw.agency_id,
        mode,
        active_feeds,
    ) {
        return RouteDecision::Suppressed;
    }
    if profile
        .overrides
        .is_route_ignored(raw.route_id, raw.route_short_name, raw.agency_id, mode)
    {
        return RouteDecision::Ignored;
    }
    match mode {
        Some(resolved_mode) => RouteDecision::Keep(resolved_mode),
        None => RouteDecision::UnsupportedMode,
    }
}
