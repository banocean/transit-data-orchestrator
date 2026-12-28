use std::path::{Path, PathBuf};

use osmpbf::{Blob, BlobDecode, BlobReader, ByteOffset, Element, RelMemberType};
use rayon::prelude::*;
use transit_registry::osm_tags::{EntranceType, Wheelchair, parse_osm_layer};
use transit_registry::platforms::{PlatformModes, PlatformTags};
use transit_registry::stations::{ExitAttachment, PassageType};
use transit_registry::{OsmId, ShapeGeom, TransitMode, WayDir};

use crate::config::{MatchConfig, OsmOverrides};
use crate::error::{MatcherError, MatcherResult};
use crate::fast_hash::{FastHashMap, FastHashSet};
use crate::geo::{BBox, point_in_ring, stitch_rings};

use super::tags::{
    build_platform_tags, classify_building, classify_exit, classify_passage, extract_extra_tags,
    has_bus_or_psv_access, is_excluded_service_road, is_platform_tags, is_station_node_tags,
    is_stop_node_tags, parse_platform_modes, parse_rail_way_dir, parse_road_way_dir,
};

const COORD_SCALE: f64 = 1e7;
const BLOB_BATCH_SIZE: usize = 64;

/// 16-byte fixed-point coordinate entry (33% smaller than `(i64, [f64; 2])`), matching OSM's
/// native 100-nanodegree (~1.1 cm) precision.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CompactCoord {
    pub id: i64,
    pub lng_e7: i32,
    pub lat_e7: i32,
}

impl CompactCoord {
    #[inline]
    pub fn from_wgs84(id: i64, lng: f64, lat: f64) -> Self {
        Self {
            id,
            lng_e7: (lng * COORD_SCALE).round() as i32,
            lat_e7: (lat * COORD_SCALE).round() as i32,
        }
    }

    #[inline]
    pub fn to_wgs84(lng_e7: i32, lat_e7: i32) -> [f64; 2] {
        [lng_e7 as f64 / COORD_SCALE, lat_e7 as f64 / COORD_SCALE]
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RawTrackWay {
    pub way_id: i64,
    pub mode: TransitMode,
    pub dir: WayDir,
    pub name: Option<String>,
    pub track_ref: Option<String>,
    pub node_ids: Vec<i64>,
}

#[derive(Debug, Clone)]
pub(crate) struct RawStopNode {
    pub osm_id: OsmId,
    pub point: [f64; 2],
    pub name: Option<String>,
    pub ref_code: Option<String>,
    pub level: Option<String>,
    pub layer: Option<i8>,
    pub modes: PlatformModes,
    pub extra_tags: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub(crate) struct RawStationNode {
    pub osm_id: OsmId,
    pub point: [f64; 2],
    pub name: String,
    pub level: Option<String>,
    pub layer: Option<i8>,
    pub modes: PlatformModes,
    pub extra_tags: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub(crate) struct RawExitNode {
    pub osm_id: i64,
    pub point: [f64; 2],
    pub name: Option<String>,
    pub ref_code: Option<String>,
    pub entrance: EntranceType,
    pub level: Option<String>,
    pub wheelchair: Option<Wheelchair>,
    pub attached_to: ExitAttachment,
}

#[derive(Debug, Clone)]
pub(crate) struct RawPlatformWay {
    pub osm_id: OsmId,
    pub node_ids: Vec<i64>,
    pub is_area: bool,
    pub tags: PlatformTags,
    pub explicit_mode: bool,
    pub extra_tags: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub(crate) struct RawBuildingWay {
    pub osm_id: i64,
    pub node_ids: Vec<i64>,
    pub name: Option<String>,
    pub building_type: String,
    pub level: Option<String>,
    pub wheelchair: Option<Wheelchair>,
}

#[derive(Debug, Clone)]
pub(crate) struct RawPassageWay {
    pub osm_id: i64,
    pub node_ids: Vec<i64>,
    pub is_area: bool,
    pub passage_type: PassageType,
    pub name: Option<String>,
    pub level: Option<String>,
    pub layer: Option<i8>,
}

#[derive(Debug, Clone)]
pub(crate) enum MultipolygonKind {
    Platform {
        tags: PlatformTags,
        explicit_mode: bool,
        extra_tags: Vec<(String, String)>,
    },
    Building {
        name: Option<String>,
        building_type: String,
        level: Option<String>,
        wheelchair: Option<Wheelchair>,
    },
    Passage {
        passage_type: PassageType,
        name: Option<String>,
        level: Option<String>,
        layer: Option<i8>,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct RawMultipolygon {
    pub rel_id: i64,
    pub kind: MultipolygonKind,
    pub outer_way_ids: Vec<i64>,
    pub inner_way_ids: Vec<i64>,
}

#[derive(Debug, Clone)]
pub(crate) struct RawStopArea {
    pub members: Vec<OsmId>,
}

/// Complete resolved geometry/feature extraction from one or more PBF files prior to R-Tree assembly.
#[derive(Debug, Clone, Default)]
pub(crate) struct ExtractedOsm {
    pub track_ways: Vec<RawTrackWay>,
    pub stop_nodes: Vec<RawStopNode>,
    pub station_nodes: Vec<RawStationNode>,
    pub exit_nodes: Vec<RawExitNode>,
    pub platform_ways: Vec<RawPlatformWay>,
    pub building_ways: Vec<RawBuildingWay>,
    pub passage_ways: Vec<RawPassageWay>,
    pub multipolygons: Vec<RawMultipolygon>,
    pub mp_member_ways: FastHashMap<i64, Vec<i64>>,
    pub stop_areas: Vec<RawStopArea>,
    pub coords: FastHashMap<i64, (i32, i32)>,
}

impl ExtractedOsm {
    pub(crate) fn extend(&mut self, other: ExtractedOsm) {
        self.track_ways.extend(other.track_ways);
        self.stop_nodes.extend(other.stop_nodes);
        self.station_nodes.extend(other.station_nodes);
        self.exit_nodes.extend(other.exit_nodes);
        self.platform_ways.extend(other.platform_ways);
        self.building_ways.extend(other.building_ways);
        self.passage_ways.extend(other.passage_ways);
        self.multipolygons.extend(other.multipolygons);
        self.mp_member_ways.extend(other.mp_member_ways);
        self.stop_areas.extend(other.stop_areas);
        self.coords.extend(other.coords);
    }
}

/// Reusable per-PBF rail/station capture populated once during bus+rail regions and borrowed
/// across any number of subsequent rail-only regions with zero extra disk I/O.
#[derive(Debug, Clone, Default)]
pub struct RailCapture {
    pub(crate) files: FastHashMap<PathBuf, ExtractedOsm>,
}

impl RailCapture {
    pub fn contains_file(&self, canonical_path: &Path) -> bool {
        self.files.contains_key(canonical_path)
    }

    pub fn file_count(&self) -> usize {
        self.files.len()
    }
}

#[derive(Default)]
struct Pass1BatchOut {
    first_way_offset: Option<u64>,
    has_ways_or_rels: bool,
    extracted: ExtractedOsm,
    rail_capture: Option<ExtractedOsm>,
}

fn read_blob_batch(
    reader: &mut BlobReader<std::io::BufReader<std::fs::File>>,
    path: &Path,
) -> MatcherResult<Vec<(Option<u64>, Blob)>> {
    let mut batch = Vec::with_capacity(BLOB_BATCH_SIZE);
    for _ in 0..BLOB_BATCH_SIZE {
        let Some(next) = reader.next() else {
            break;
        };
        let blob = next.map_err(|err| MatcherError::osm_pbf(path, err.to_string()))?;
        let offset = blob.offset().map(|bo| bo.0);
        batch.push((offset, blob));
    }
    Ok(batch)
}

fn process_tagged_node(
    id: i64,
    point: [f64; 2],
    tags: &[(&str, &str)],
    in_bbox: bool,
    capture_rail: bool,
    local: &mut Pass1BatchOut,
) {
    if tags.is_empty() || (!in_bbox && !capture_rail) {
        return;
    }
    let out = &mut local.extracted;
    let rail_out = &mut local.rail_capture;
    let [lon, lat] = point;

    let is_station = is_station_node_tags(tags.iter().copied());
    let is_stop = is_stop_node_tags(tags.iter().copied());
    let exit_kind = classify_exit(tags.iter().copied());

    if !is_station && !is_stop && exit_kind.is_none() {
        return;
    }

    let mut name: Option<String> = None;
    let mut ref_code: Option<String> = None;
    let mut local_ref: Option<String> = None;
    let mut level: Option<String> = None;
    let mut layer: Option<i8> = None;
    let mut wheelchair: Option<Wheelchair> = None;

    for &(k, v) in tags {
        let t = v.trim();
        if t.is_empty() {
            continue;
        }
        match k {
            "name" => name = Some(t.to_string()),
            "ref" => ref_code = Some(t.to_string()),
            "local_ref" => local_ref = Some(t.to_string()),
            "level" => level = Some(t.to_string()),
            "layer" => layer = parse_osm_layer(t),
            "wheelchair" => wheelchair = Some(Wheelchair::from_osm(t)),
            _ => {}
        }
    }

    let (modes, _) = parse_platform_modes(tags.iter().copied());
    let extra_tags = extract_extra_tags(tags.iter().copied());

    if is_station
        && let Some(ref st_name) = name
    {
        let node = RawStationNode {
            osm_id: OsmId::Node(id),
            point: [lon, lat],
            name: st_name.clone(),
            level: level.clone(),
            layer,
            modes,
            extra_tags: extra_tags.clone(),
        };
        if in_bbox {
            out.station_nodes.push(node.clone());
        }
        if let Some(rc) = rail_out.as_mut() {
            rc.station_nodes.push(node);
        }
    }

    if is_stop {
        let node = RawStopNode {
            osm_id: OsmId::Node(id),
            point: [lon, lat],
            name: name.clone(),
            ref_code: local_ref.clone().or_else(|| ref_code.clone()),
            level: level.clone(),
            layer,
            modes,
            extra_tags,
        };
        if in_bbox {
            out.stop_nodes.push(node.clone());
        }
        if let Some(rc) = rail_out.as_mut()
            && (modes.intersects(PlatformModes::ANY_RAIL) || modes.is_empty())
        {
            rc.stop_nodes.push(node);
        }
    }

    if let Some((entrance, attached_to)) = exit_kind {
        let exit = RawExitNode {
            osm_id: id,
            point: [lon, lat],
            name,
            ref_code: local_ref.or(ref_code),
            entrance,
            level,
            wheelchair,
            attached_to,
        };
        if in_bbox {
            out.exit_nodes.push(exit.clone());
        }
        if let Some(rc) = rail_out.as_mut() {
            rc.exit_nodes.push(exit);
        }
    }
}

fn process_way(
    way: &osmpbf::Way<'_>,
    tags: &[(&str, &str)],
    config: &MatchConfig,
    rail_config: Option<&MatchConfig>,
    local: &mut Pass1BatchOut,
) {
    let way_id = way.id();
    let out = &mut local.extracted;
    let rail_out = &mut local.rail_capture;

    let mut railway: Option<&str> = None;
    let mut highway: Option<&str> = None;
    let mut name: Option<String> = None;
    let mut track_ref: Option<String> = None;
    let mut area_tag: Option<&str> = None;
    let mut level: Option<String> = None;
    let mut layer: Option<i8> = None;
    let mut wheelchair: Option<Wheelchair> = None;
    let mut service_tag: Option<&str> = None;

    for &(k, v) in tags {
        let t = v.trim();
        match k {
            "railway" => railway = Some(t),
            "highway" => highway = Some(t),
            "name" if !t.is_empty() => name = Some(t.to_string()),
            "railway:track_ref" if !t.is_empty() => track_ref = Some(t.to_string()),
            "local_ref" if track_ref.is_none() && !t.is_empty() => {
                track_ref = Some(t.to_string());
            }
            "area" => area_tag = Some(t),
            "level" if !t.is_empty() => level = Some(t.to_string()),
            "layer" => layer = parse_osm_layer(t),
            "wheelchair" if !t.is_empty() => wheelchair = Some(Wheelchair::from_osm(t)),
            "service" => service_tag = Some(t),
            _ => {}
        }
    }

    // Pre-check whether this way matches ANY transit feature BEFORE allocating `w.refs().collect()`!
    // Eliminates ~95% of heap allocations across buildings, landuse, fences, and non-transit ways.
    let operational_rail = railway.filter(|_| !matches!(service_tag, Some("yard" | "spur")));
    let rail_mode_main = operational_rail.and_then(|rw| config.osm_railway_mode(rw));
    let rail_mode_capture = operational_rail.and_then(|rw| {
        rail_config
            .and_then(|rcfg| rcfg.osm_railway_mode(rw))
            .filter(|m| m.is_rail_like())
    });

    let keep_bus_way = highway.is_some_and(|hw| {
        let bus_access = has_bus_or_psv_access(tags.iter().copied());
        config.osm_highway_matches_bus(hw, bus_access)
            && !is_excluded_service_road(hw, bus_access, tags.iter().copied())
    });
    let is_platform = is_platform_tags(tags.iter().copied());
    let building_type = classify_building(tags.iter().copied());
    let passage_type = classify_passage(tags.iter().copied());

    if rail_mode_main.is_none()
        && rail_mode_capture.is_none()
        && !keep_bus_way
        && !is_platform
        && building_type.is_none()
        && passage_type.is_none()
    {
        return;
    }

    let node_ids: Vec<i64> = way.refs().collect();
    if node_ids.len() < 2 {
        return;
    }

    let no_overrides = OsmOverrides::default();

    // 1. Track / road ways (un-overridden raw direction; region OsmOverrides apply in assemble_osm_data!)
    if rail_mode_main.is_some() || rail_mode_capture.is_some() {
        let dir = parse_rail_way_dir(way_id, tags.iter().copied(), &no_overrides);
        if let Some(mode) = rail_mode_main {
            out.track_ways.push(RawTrackWay {
                way_id,
                mode,
                dir,
                name: name.clone(),
                track_ref: track_ref.clone(),
                node_ids: node_ids.clone(),
            });
        }
        if let (Some(rc), Some(mode)) = (rail_out.as_mut(), rail_mode_capture) {
            rc.track_ways.push(RawTrackWay {
                way_id,
                mode,
                dir,
                name: name.clone(),
                track_ref: track_ref.clone(),
                node_ids: node_ids.clone(),
            });
        }
    }

    if keep_bus_way {
        let dir = parse_road_way_dir(way_id, tags.iter().copied(), &no_overrides);
        out.track_ways.push(RawTrackWay {
            way_id,
            mode: TransitMode::Bus,
            dir,
            name: name.clone(),
            track_ref: None,
            node_ids: node_ids.clone(),
        });
    }

    let is_closed = node_ids.len() >= 4 && node_ids.first() == node_ids.last();
    let is_area = area_tag == Some("yes") || (area_tag != Some("no") && is_closed);

    // 2. Platforms
    if is_platform {
        let osm_id = OsmId::Way(way_id);
        let (ptags, explicit_mode, extra_tags) = build_platform_tags(tags, osm_id, &no_overrides);
        let plat = RawPlatformWay {
            osm_id,
            node_ids: node_ids.clone(),
            is_area,
            tags: ptags,
            explicit_mode,
            extra_tags,
        };
        out.platform_ways.push(plat.clone());
        if let Some(rc) = rail_out.as_mut() {
            rc.platform_ways.push(plat);
        }
    }

    // 3. Station buildings
    if let Some(building_type) = building_type {
        let bldg = RawBuildingWay {
            osm_id: way_id,
            node_ids: node_ids.clone(),
            name: name.clone(),
            building_type,
            level: level.clone(),
            wheelchair: wheelchair.clone(),
        };
        out.building_ways.push(bldg.clone());
        if let Some(rc) = rail_out.as_mut() {
            rc.building_ways.push(bldg);
        }
    }

    // 4. Station passages
    if let Some(passage_type) = passage_type {
        let pass = RawPassageWay {
            osm_id: way_id,
            node_ids,
            is_area,
            passage_type,
            name,
            level,
            layer,
        };
        out.passage_ways.push(pass.clone());
        if let Some(rc) = rail_out.as_mut() {
            rc.passage_ways.push(pass);
        }
    }
}

fn process_relation(
    rel: &osmpbf::Relation<'_>,
    out: &mut ExtractedOsm,
    rail_out: &mut Option<ExtractedOsm>,
) {
    let tags: Vec<(&str, &str)> = rel.tags().collect();
    let mut rel_type: Option<&str> = None;
    let mut pt: Option<&str> = None;
    let mut name: Option<String> = None;
    let mut level: Option<String> = None;
    let mut layer: Option<i8> = None;
    let mut wheelchair: Option<Wheelchair> = None;

    for &(k, v) in &tags {
        let t = v.trim();
        match k {
            "type" => rel_type = Some(t),
            "public_transport" => pt = Some(t),
            "name" if !t.is_empty() => name = Some(t.to_string()),
            "level" if !t.is_empty() => level = Some(t.to_string()),
            "layer" => layer = parse_osm_layer(t),
            "wheelchair" if !t.is_empty() => wheelchair = Some(Wheelchair::from_osm(t)),
            _ => {}
        }
    }

    if pt == Some("stop_area") {
        let mut members = Vec::new();
        for m in rel.members() {
            let typed_id = match m.member_type {
                RelMemberType::Node => OsmId::Node(m.member_id),
                RelMemberType::Way => OsmId::Way(m.member_id),
                RelMemberType::Relation => OsmId::Relation(m.member_id),
            };
            members.push(typed_id);
        }
        if members.len() >= 2 {
            let area = RawStopArea { members };
            out.stop_areas.push(area.clone());
            if let Some(rc) = rail_out.as_mut() {
                rc.stop_areas.push(area);
            }
        }
        return;
    }

    if rel_type != Some("multipolygon") {
        return;
    }

    let no_overrides = OsmOverrides::default();
    let kind = if is_platform_tags(tags.iter().copied()) {
        let osm_id = OsmId::Relation(rel.id());
        let (ptags, explicit_mode, extra_tags) = build_platform_tags(&tags, osm_id, &no_overrides);
        Some(MultipolygonKind::Platform {
            tags: ptags,
            explicit_mode,
            extra_tags,
        })
    } else if let Some(building_type) = classify_building(tags.iter().copied()) {
        Some(MultipolygonKind::Building {
            name,
            building_type,
            level,
            wheelchair,
        })
    } else {
        classify_passage(tags.iter().copied()).map(|passage_type| MultipolygonKind::Passage {
            passage_type,
            name,
            level,
            layer,
        })
    };

    let Some(kind) = kind else {
        return;
    };

    let mut outer_way_ids = Vec::new();
    let mut inner_way_ids = Vec::new();
    for m in rel.members() {
        if m.member_type != RelMemberType::Way {
            continue;
        }
        let role = m.role().unwrap_or("");
        if role == "inner" {
            inner_way_ids.push(m.member_id);
        } else {
            outer_way_ids.push(m.member_id);
        }
    }
    if outer_way_ids.is_empty() {
        return;
    }

    let mp = RawMultipolygon {
        rel_id: rel.id(),
        kind,
        outer_way_ids,
        inner_way_ids,
    };
    out.multipolygons.push(mp.clone());
    if let Some(rc) = rail_out.as_mut() {
        rc.multipolygons.push(mp);
    }
}

fn collect_needed_mp_ways(extracted: &ExtractedOsm, out: &mut FastHashSet<i64>) {
    for mp in &extracted.multipolygons {
        for &wid in &mp.outer_way_ids {
            out.insert(wid);
        }
        for &wid in &mp.inner_way_ids {
            out.insert(wid);
        }
    }
}

fn collect_needed_nodes(extracted: &ExtractedOsm, out: &mut FastHashSet<i64>) {
    for w in &extracted.track_ways {
        out.extend(w.node_ids.iter().copied());
    }
    for w in &extracted.platform_ways {
        out.extend(w.node_ids.iter().copied());
    }
    for w in &extracted.building_ways {
        out.extend(w.node_ids.iter().copied());
    }
    for w in &extracted.passage_ways {
        out.extend(w.node_ids.iter().copied());
    }
    for nodes in extracted.mp_member_ways.values() {
        out.extend(nodes.iter().copied());
    }
}

/// Reads a single `.osm.pbf` file with compact fixed-point `(i64, i32, i32)` coordinate storage,
/// parallel blob filtering, parallel multipolygon way seeks, full PBF error propagation, and
/// optional unclipped rail/station capture for zero-I/O reuse by rail-only regions.
pub(crate) fn read_single_pbf(
    path: &Path,
    bbox: BBox,
    config: &MatchConfig,
    capture_rail: bool,
) -> MatcherResult<(ExtractedOsm, Option<ExtractedOsm>)> {
    let rail_capture_cfg = capture_rail.then(|| MatchConfig {
        include_buses: false,
        ..MatchConfig::default()
    });
    let coord_bbox = bbox.expand(0.05);

    // Pass 1: Parallel scan of tagged nodes, ways, and relations.
    let mut reader =
        BlobReader::from_path(path).map_err(|err| MatcherError::osm_pbf(path, err.to_string()))?;
    let mut extracted = ExtractedOsm::default();
    let mut rail_captured = capture_rail.then(ExtractedOsm::default);
    let mut first_way_offset: Option<u64> = None;

    loop {
        let batch = read_blob_batch(&mut reader, path)?;
        if batch.is_empty() {
            break;
        }
        let batch_results: Vec<Pass1BatchOut> = batch
            .into_par_iter()
            .map(|(offset, blob)| -> MatcherResult<Pass1BatchOut> {
                let mut local = Pass1BatchOut {
                    first_way_offset: None,
                    has_ways_or_rels: false,
                    extracted: ExtractedOsm::default(),
                    rail_capture: capture_rail.then(ExtractedOsm::default),
                };
                match blob
                    .decode()
                    .map_err(|err| MatcherError::osm_pbf(path, err.to_string()))?
                {
                    BlobDecode::OsmHeader(_) => {}
                    BlobDecode::OsmData(block) => {
                        let mut tag_buf: Vec<(&str, &str)> = Vec::new();
                        for element in block.elements() {
                            match element {
                                Element::DenseNode(dn) => {
                                    tag_buf.clear();
                                    tag_buf.extend(dn.tags());
                                    if !tag_buf.is_empty() {
                                        let lon = dn.lon();
                                        let lat = dn.lat();
                                        let in_bbox = coord_bbox.contains(lon, lat);
                                        process_tagged_node(
                                            dn.id(),
                                            [lon, lat],
                                            &tag_buf,
                                            in_bbox,
                                            capture_rail,
                                            &mut local,
                                        );
                                    }
                                }
                                Element::Node(n) => {
                                    tag_buf.clear();
                                    tag_buf.extend(n.tags());
                                    if !tag_buf.is_empty() {
                                        let lon = n.lon();
                                        let lat = n.lat();
                                        let in_bbox = coord_bbox.contains(lon, lat);
                                        process_tagged_node(
                                            n.id(),
                                            [lon, lat],
                                            &tag_buf,
                                            in_bbox,
                                            capture_rail,
                                            &mut local,
                                        );
                                    }
                                }
                                Element::Way(w) => {
                                    if !local.has_ways_or_rels {
                                        local.has_ways_or_rels = true;
                                        local.first_way_offset = offset;
                                    }
                                    tag_buf.clear();
                                    tag_buf.extend(w.tags());
                                    if !tag_buf.is_empty() {
                                        process_way(
                                            &w,
                                            &tag_buf,
                                            config,
                                            rail_capture_cfg.as_ref(),
                                            &mut local,
                                        );
                                    }
                                }
                                Element::Relation(r) => {
                                    if !local.has_ways_or_rels {
                                        local.has_ways_or_rels = true;
                                        local.first_way_offset = offset;
                                    }
                                    process_relation(
                                        &r,
                                        &mut local.extracted,
                                        &mut local.rail_capture,
                                    );
                                }
                            }
                        }
                    }
                    BlobDecode::Unknown(_) => {}
                }
                Ok(local)
            })
            .collect::<MatcherResult<Vec<_>>>()?;

        for item in batch_results {
            if let Some(off) = item.first_way_offset {
                first_way_offset = Some(first_way_offset.map_or(off, |cur| cur.min(off)));
            }
            extracted.extend(item.extracted);
            if let (Some(dst), Some(src)) = (rail_captured.as_mut(), item.rail_capture) {
                dst.extend(src);
            }
        }
    }

    // Pass 1.5: Parallel seek & fetch of untagged multipolygon member ways.
    let mut needed_mp_ways: FastHashSet<i64> = FastHashSet::default();
    collect_needed_mp_ways(&extracted, &mut needed_mp_ways);
    if let Some(rc) = rail_captured.as_ref() {
        collect_needed_mp_ways(rc, &mut needed_mp_ways);
    }

    struct MpWayBatch {
        ways: Vec<(i64, Vec<i64>)>,
        rel_only: bool,
    }

    if !needed_mp_ways.is_empty() {
        let mut way_reader = BlobReader::from_path(path)
            .map_err(|err| MatcherError::osm_pbf(path, err.to_string()))?;
        if let Some(off) = first_way_offset {
            let _ = way_reader.seek(ByteOffset(off));
        }
        let mut found_ways: FastHashMap<i64, Vec<i64>> = FastHashMap::default();
        loop {
            let batch = read_blob_batch(&mut way_reader, path)?;
            if batch.is_empty() {
                break;
            }
            let partial: Vec<MpWayBatch> = batch
                .into_par_iter()
                .map(|(_, blob)| -> MatcherResult<MpWayBatch> {
                    let mut ways = Vec::new();
                    let mut saw_rel_only = false;
                    let mut saw_way = false;
                    if let BlobDecode::OsmData(block) = blob
                        .decode()
                        .map_err(|err| MatcherError::osm_pbf(path, err.to_string()))?
                    {
                        for el in block.elements() {
                            match el {
                                Element::Way(w) => {
                                    saw_way = true;
                                    if needed_mp_ways.contains(&w.id()) {
                                        ways.push((w.id(), w.refs().collect()));
                                    }
                                }
                                Element::Relation(_) => saw_rel_only = true,
                                _ => {}
                            }
                        }
                    }
                    Ok(MpWayBatch {
                        ways,
                        rel_only: saw_rel_only && !saw_way,
                    })
                })
                .collect::<MatcherResult<Vec<_>>>()?;

            let mut all_past_ways = true;
            for item in partial {
                if !item.rel_only {
                    all_past_ways = false;
                }
                for (wid, refs) in item.ways {
                    found_ways.insert(wid, refs);
                }
            }
            if found_ways.len() >= needed_mp_ways.len() || all_past_ways {
                break;
            }
        }
        if let Some(rc) = rail_captured.as_mut() {
            for mp in &rc.multipolygons {
                for &wid in mp.outer_way_ids.iter().chain(mp.inner_way_ids.iter()) {
                    if let Some(refs) = found_ways.get(&wid) {
                        rc.mp_member_ways.insert(wid, refs.clone());
                    }
                }
            }
        }
        extracted.mp_member_ways = found_ways;
    }

    // Pass 2: Parallel scan of node blobs ONLY (stopping at first way blob) into compact 16-byte coords.
    let mut needed_nodes: FastHashSet<i64> = FastHashSet::default();
    collect_needed_nodes(&extracted, &mut needed_nodes);
    let mut rail_needed_nodes: FastHashSet<i64> = FastHashSet::default();
    if let Some(rc) = rail_captured.as_ref() {
        collect_needed_nodes(rc, &mut rail_needed_nodes);
    }

    if !needed_nodes.is_empty() || !rail_needed_nodes.is_empty() {
        let mut node_reader = BlobReader::from_path(path)
            .map_err(|err| MatcherError::osm_pbf(path, err.to_string()))?;
        let mut main_chunks: Vec<Vec<CompactCoord>> = Vec::new();
        let mut rail_chunks: Vec<Vec<CompactCoord>> = Vec::new();

        loop {
            let batch = read_blob_batch(&mut node_reader, path)?;
            if batch.is_empty() {
                break;
            }
            let stop_after_batch = first_way_offset.is_some_and(|way_off| {
                batch
                    .last()
                    .and_then(|(off, _)| *off)
                    .is_some_and(|last_off| last_off >= way_off)
            });

            let chunk_results: Vec<(Vec<CompactCoord>, Vec<CompactCoord>, bool)> = batch
                .into_par_iter()
                .map(|(_, blob)| -> MatcherResult<(Vec<CompactCoord>, Vec<CompactCoord>, bool)> {
                    let mut main_vec = Vec::new();
                    let mut rail_vec = Vec::new();
                    let mut saw_nodes = false;
                    let mut saw_ways_or_rels = false;
                    if let BlobDecode::OsmData(block) = blob
                        .decode()
                        .map_err(|err| MatcherError::osm_pbf(path, err.to_string()))?
                    {
                        for el in block.elements() {
                            match el {
                                Element::DenseNode(dn) => {
                                    saw_nodes = true;
                                    let id = dn.id();
                                    let need_main = needed_nodes.contains(&id);
                                    let need_rail = capture_rail && rail_needed_nodes.contains(&id);
                                    if need_main || need_rail {
                                        let lon = dn.lon();
                                        let lat = dn.lat();
                                        let cc = CompactCoord::from_wgs84(id, lon, lat);
                                        if need_main && coord_bbox.contains(lon, lat) {
                                            main_vec.push(cc);
                                        }
                                        if need_rail {
                                            rail_vec.push(cc);
                                        }
                                    }
                                }
                                Element::Node(n) => {
                                    saw_nodes = true;
                                    let id = n.id();
                                    let need_main = needed_nodes.contains(&id);
                                    let need_rail = capture_rail && rail_needed_nodes.contains(&id);
                                    if need_main || need_rail {
                                        let lon = n.lon();
                                        let lat = n.lat();
                                        let cc = CompactCoord::from_wgs84(id, lon, lat);
                                        if need_main && coord_bbox.contains(lon, lat) {
                                            main_vec.push(cc);
                                        }
                                        if need_rail {
                                            rail_vec.push(cc);
                                        }
                                    }
                                }
                                Element::Way(_) | Element::Relation(_) => {
                                    saw_ways_or_rels = true;
                                }
                            }
                        }
                    }
                    Ok((main_vec, rail_vec, saw_ways_or_rels && !saw_nodes))
                })
                .collect::<MatcherResult<Vec<_>>>()?;

            let mut all_past_nodes = true;
            for (mv, rv, past_nodes) in chunk_results {
                if !past_nodes {
                    all_past_nodes = false;
                }
                if !mv.is_empty() {
                    main_chunks.push(mv);
                }
                if !rv.is_empty() {
                    rail_chunks.push(rv);
                }
            }
            if stop_after_batch || all_past_nodes {
                break;
            }
        }

        let main_total: usize = main_chunks.iter().map(Vec::len).sum();
        extracted.coords.reserve(main_total);
        for chunk in main_chunks {
            for cc in chunk {
                extracted.coords.insert(cc.id, (cc.lng_e7, cc.lat_e7));
            }
        }

        if let Some(rc) = rail_captured.as_mut() {
            let rail_total: usize = rail_chunks.iter().map(Vec::len).sum();
            rc.coords.reserve(rail_total);
            for chunk in rail_chunks {
                for cc in chunk {
                    rc.coords.insert(cc.id, (cc.lng_e7, cc.lat_e7));
                }
            }
        }
    }

    Ok((extracted, rail_captured))
}

/// Resolves a multipolygon's outer and inner way chains into one or more valid polygons
/// (supporting multi-outer-ring multipolygons and matching inner cutout holes to their parent outer ring).
pub fn resolve_multipolygon_shapes(
    outer_way_ids: &[i64],
    inner_way_ids: &[i64],
    mp_member_ways: &FastHashMap<i64, Vec<i64>>,
    coords_e7: &FastHashMap<i64, (i32, i32)>,
) -> Vec<(ShapeGeom, usize)> {
    let mut local_coords: FastHashMap<i64, [f64; 2]> = FastHashMap::default();
    let collect_ways = |ids: &[i64], lc: &mut FastHashMap<i64, [f64; 2]>| -> Vec<Vec<i64>> {
        let mut ways = Vec::with_capacity(ids.len());
        for &wid in ids {
            if let Some(nodes) = mp_member_ways.get(&wid) {
                for &nid in nodes {
                    if let Some(&(lng_e7, lat_e7)) = coords_e7.get(&nid) {
                        lc.entry(nid)
                            .or_insert_with(|| CompactCoord::to_wgs84(lng_e7, lat_e7));
                    }
                }
                ways.push(nodes.clone());
            }
        }
        ways
    };

    let outer_ways = collect_ways(outer_way_ids, &mut local_coords);
    let inner_ways = collect_ways(inner_way_ids, &mut local_coords);

    let mut outer_rings = stitch_rings(outer_ways, &local_coords);
    if outer_rings.is_empty() {
        return Vec::new();
    }
    let inner_rings = stitch_rings(inner_ways, &local_coords);

    // Sort outer rings by descending vertex count for deterministic ordering.
    outer_rings.sort_by_key(|ring| std::cmp::Reverse(ring.len()));

    let mut result = Vec::with_capacity(outer_rings.len());
    for outer in outer_rings {
        let mut rings = vec![outer];
        let mut holes = 0usize;
        for inner in &inner_rings {
            if let Some(&first_pt) = inner.first()
                && point_in_ring(first_pt, &rings[0])
            {
                rings.push(inner.clone());
                holes += 1;
            }
        }
        result.push((ShapeGeom::Polygon(rings), holes));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::point_to_shape_dist_m;

    #[test]
    fn compact_coord_roundtrips_within_2cm() {
        let pt = [24.9412345, 60.1712345];
        let cc = CompactCoord::from_wgs84(42, pt[0], pt[1]);
        assert_eq!(std::mem::size_of::<CompactCoord>(), 16);
        let back = CompactCoord::to_wgs84(cc.lng_e7, cc.lat_e7);
        assert!((back[0] - pt[0]).abs() < 1e-7);
        assert!((back[1] - pt[1]).abs() < 1e-7);
    }

    #[test]
    fn resolves_multi_outer_ring_multipolygon_with_inner_hole() {
        // Two separate outer squares (island A and island B), with an inner hole inside island A.
        let mut coords = FastHashMap::default();
        let insert_pt = |map: &mut FastHashMap<i64, (i32, i32)>, id: i64, lng: f64, lat: f64| {
            let cc = CompactCoord::from_wgs84(id, lng, lat);
            map.insert(id, (cc.lng_e7, cc.lat_e7));
        };
        // Island A: [21.000..21.010, 52.000..52.010]
        insert_pt(&mut coords, 1, 21.000, 52.000);
        insert_pt(&mut coords, 2, 21.010, 52.000);
        insert_pt(&mut coords, 3, 21.010, 52.010);
        insert_pt(&mut coords, 4, 21.000, 52.010);
        // Hole inside A: [21.003..21.007, 52.003..52.007]
        insert_pt(&mut coords, 5, 21.003, 52.003);
        insert_pt(&mut coords, 6, 21.007, 52.003);
        insert_pt(&mut coords, 7, 21.007, 52.007);
        insert_pt(&mut coords, 8, 21.003, 52.007);
        // Island B: [21.020..21.025, 52.000..52.005]
        insert_pt(&mut coords, 9, 21.020, 52.000);
        insert_pt(&mut coords, 10, 21.025, 52.000);
        insert_pt(&mut coords, 11, 21.025, 52.005);
        insert_pt(&mut coords, 12, 21.020, 52.005);

        let mut member_ways = FastHashMap::default();
        // Split Island A outer across 2 ways to test stitching too!
        member_ways.insert(101, vec![1, 2, 3]);
        member_ways.insert(102, vec![3, 4, 1]);
        member_ways.insert(103, vec![9, 10, 11, 12, 9]);
        member_ways.insert(201, vec![5, 6, 7, 8, 5]);

        let shapes = resolve_multipolygon_shapes(&[101, 102, 103], &[201], &member_ways, &coords);
        assert_eq!(shapes.len(), 2, "both outer islands must be preserved");

        let with_hole = shapes.iter().find(|(_, holes)| *holes == 1).unwrap();
        let island_b = shapes.iter().find(|(_, holes)| *holes == 0).unwrap();
        // Inside island A outside hole -> 0m
        assert_eq!(point_to_shape_dist_m([21.001, 52.001], &with_hole.0), 0.0);
        // Inside island A's inner hole -> positive distance
        assert!(point_to_shape_dist_m([21.005, 52.005], &with_hole.0) > 50.0);
        // Inside island B -> 0m
        assert_eq!(point_to_shape_dist_m([21.022, 52.002], &island_b.0), 0.0);
    }

    #[test]
    fn corrupt_pbf_propagates_error() {
        let dir = std::env::temp_dir().join(format!("corrupt_pbf_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("bad.osm.pbf");
        std::fs::write(&bad, b"not a valid osm pbf file at all").unwrap();
        let res = read_single_pbf(
            &bad,
            BBox {
                min_lng: 20.0,
                min_lat: 51.0,
                max_lng: 22.0,
                max_lat: 53.0,
            },
            &MatchConfig::default(),
            false,
        );
        assert!(res.is_err(), "corrupt PBF must propagate MatcherError::OsmPbf");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
