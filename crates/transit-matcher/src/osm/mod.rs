pub mod assemble;
pub mod pbf;
pub mod tags;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::{MatchConfig, NamePolicy, OsmOverrides, RegionHooks};
use crate::error::MatcherResult;
use crate::geo::BoundingBox;

pub use assemble::{
    MetricAabbEntry, MetricPointEntry, OsmData, OsmFeatureRef, OsmPlatform, OsmStationNode,
    OsmStopNode, OsmTrackWay,
};
pub use pbf::RailCapture;

fn canonical_key(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Shared OSM region loading parameters across PBF loading and [`RailCapture`] reuse.
pub struct OsmLoadContext<'a> {
    pub bbox: BoundingBox,
    pub config: &'a MatchConfig,
    pub osm_overrides: &'a OsmOverrides,
    pub station_names: &'a NamePolicy,
    pub region_hooks: &'a dyn RegionHooks,
}

/// Loads one or more `.osm.pbf` extracts for a region, optionally capturing rail and station
/// anatomy into `rail_capture` for reuse by subsequent rail-only regions.
pub fn load_osm_data_with_rail_capture(
    osm_paths: &[PathBuf],
    context: &OsmLoadContext<'_>,
    mut rail_capture: Option<&mut RailCapture>,
    rail_capture_targets: Option<&HashSet<PathBuf>>,
) -> MatcherResult<OsmData> {
    let mut combined = pbf::ExtractedOsm::default();

    for path in osm_paths {
        let key = canonical_key(path);
        if !context.config.includes_road_modes()
            && let Some(capture) = rail_capture.as_deref()
            && let Some(cached) = capture.files.get(&key)
        {
            combined.extend(cached.clone());
            continue;
        }

        let should_capture = rail_capture.is_some()
            && rail_capture_targets.is_some_and(|targets| targets.contains(&key))
            && !rail_capture
                .as_ref()
                .is_some_and(|capture| capture.contains_file(&key));

        let (extracted, captured_rail) =
            pbf::read_single_pbf(path, context.bbox, context.config, should_capture)?;
        combined.extend(extracted);

        if let (Some(capture), Some(captured)) = (rail_capture.as_deref_mut(), captured_rail) {
            capture.files.insert(key, captured);
        }
    }

    Ok(assemble::assemble_osm_data(
        combined,
        context.bbox,
        context.config,
        context.osm_overrides,
        context.station_names,
        context.region_hooks,
    ))
}

/// Reassembles a rail-only region from borrowed [`RailCapture`] entries without re-reading disk.
pub fn assemble_from_rail_capture(
    osm_paths: &[PathBuf],
    rail_capture: &RailCapture,
    context: &OsmLoadContext<'_>,
) -> Option<OsmData> {
    let mut keys = Vec::with_capacity(osm_paths.len());
    for path in osm_paths {
        let key = canonical_key(path);
        if !rail_capture.contains_file(&key) {
            return None;
        }
        keys.push(key);
    }

    let mut combined = pbf::ExtractedOsm::default();
    for key in keys {
        if let Some(part) = rail_capture.files.get(&key) {
            combined.extend(part.clone());
        }
    }

    Some(assemble::assemble_osm_data(
        combined,
        context.bbox,
        context.config,
        context.osm_overrides,
        context.station_names,
        context.region_hooks,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::hooks::DEFAULT_REGION_HOOKS;
    use crate::osm::pbf::{CompactCoord, ExtractedOsm, RawTrackWay};
    use crate::profiles::names;
    use transit_registry::{TransitMode, WayDir};

    #[test]
    fn rail_capture_is_reusable_across_multiple_regions_with_distinct_bboxes() {
        let mut extracted = ExtractedOsm::default();
        let insert_point = |map: &mut crate::fast_hash::FastHashMap<i64, (i32, i32)>,
                            id: i64,
                            lng: f64,
                            lat: f64| {
            let coord = CompactCoord::from_wgs84(id, lng, lat);
            map.insert(id, (coord.lng_e7, coord.lat_e7));
        };
        insert_point(&mut extracted.coords, 1, 21.00, 52.20);
        insert_point(&mut extracted.coords, 2, 21.01, 52.21);
        insert_point(&mut extracted.coords, 3, 17.00, 51.10);
        insert_point(&mut extracted.coords, 4, 17.01, 51.11);

        extracted.track_ways.push(RawTrackWay {
            way_id: 100,
            mode: TransitMode::Rail,
            dir: WayDir::Both,
            name: Some("Line A".into()),
            track_ref: None,
            node_ids: vec![1, 2],
        });
        extracted.track_ways.push(RawTrackWay {
            way_id: 200,
            mode: TransitMode::Tram,
            dir: WayDir::Both,
            name: Some("Line B".into()),
            track_ref: None,
            node_ids: vec![3, 4],
        });

        let fake_path = PathBuf::from("synthetic_shared.osm.pbf");
        let mut capture = RailCapture::default();
        capture.files.insert(fake_path.clone(), extracted);

        let mut config = MatchConfig::default();
        config.exclude_modes(&[TransitMode::Bus, TransitMode::Trolleybus]);
        let overrides = OsmOverrides::default();
        let polish_names = names::polish();

        let context_a = OsmLoadContext {
            bbox: BoundingBox {
                min_lng: 20.9,
                min_lat: 52.1,
                max_lng: 21.1,
                max_lat: 52.3,
            },
            config: &config,
            osm_overrides: &overrides,
            station_names: &polish_names,
            region_hooks: &DEFAULT_REGION_HOOKS,
        };
        let context_b = OsmLoadContext {
            bbox: BoundingBox {
                min_lng: 16.9,
                min_lat: 51.0,
                max_lng: 17.1,
                max_lat: 51.2,
            },
            config: &config,
            osm_overrides: &overrides,
            station_names: &polish_names,
            region_hooks: &DEFAULT_REGION_HOOKS,
        };

        let osm_a = assemble_from_rail_capture(std::slice::from_ref(&fake_path), &capture, &context_a)
            .expect("first reuse must succeed");
        let osm_b = assemble_from_rail_capture(std::slice::from_ref(&fake_path), &capture, &context_b)
            .expect("second reuse must also succeed without consuming RailCapture");

        assert_eq!(osm_a.mode_ways.get(&TransitMode::Rail).map(Vec::len), Some(1));
        assert!(!osm_a.mode_ways.contains_key(&TransitMode::Tram));
        assert_eq!(osm_b.mode_ways.get(&TransitMode::Tram).map(Vec::len), Some(1));
        assert!(!osm_b.mode_ways.contains_key(&TransitMode::Rail));
    }
}
