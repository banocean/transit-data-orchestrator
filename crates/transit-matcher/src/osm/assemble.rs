use rstar::{AABB, PointDistance, RTree, RTreeObject};
use transit_registry::platforms::{PlatformModes, PlatformTags};
use transit_registry::stations::{
    ExitAttachment, StationBuilding, StationExit, StationPassage, StationTrack,
};
use transit_registry::stops::StopPlacement;
use transit_registry::{OsmId, ShapeGeom, TransitMode, WayDir};

use crate::config::{
    MatchConfig, NamePolicy, OsmLookupView, OsmOverrides, RegionHooks, StopPlacementMatch,
};
use crate::fast_hash::{FastHashMap, FastHashSet};
use crate::geo::{
    BBox, LocalProjection, dist_m, point_to_shape_dist_m, project_point_to_segment_xy, shape_bbox,
    shape_center,
};

use super::pbf::{CompactCoord, ExtractedOsm, MultipolygonKind, resolve_multipolygon_shapes};

#[derive(Debug, Clone)]
pub struct OsmTrackWay {
    pub way_id: i64,
    pub mode: TransitMode,
    pub dir: WayDir,
    pub name: Option<String>,
    pub track_ref: Option<String>,
    pub node_ids: Vec<i64>,
    pub coords: Vec<[f64; 2]>,
}

#[derive(Debug, Clone)]
pub struct OsmStationNode {
    pub osm_id: OsmId,
    pub point: [f64; 2],
    pub name: String,
    pub normalized_name: String,
    pub level: Option<String>,
    pub layer: Option<i8>,
    pub modes: PlatformModes,
    pub extra_tags: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct OsmStopNode {
    pub osm_id: OsmId,
    pub point: [f64; 2],
    pub name: Option<String>,
    pub normalized_name: String,
    pub ref_code: Option<String>,
    pub level: Option<String>,
    pub layer: Option<i8>,
    pub modes: PlatformModes,
    pub extra_tags: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct OsmPlatform {
    pub osm_id: OsmId,
    pub geometry: ShapeGeom,
    pub center: [f64; 2],
    pub inner_holes: usize,
    pub tags: PlatformTags,
    pub explicit_mode: bool,
    pub normalized_name: String,
    pub station_name: Option<String>,
    pub normalized_station_name: String,
    pub track_refs: Vec<String>,
    pub track_way_ids: Vec<i64>,
    pub extra_tags: Vec<(String, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsmFeatureRef {
    StationNode(usize),
    StopNode(usize),
    Platform(usize),
}

/// Metric-projected point entry in an R-Tree (distances are true meters even at 60°–70° N).
#[derive(Debug, Clone, Copy)]
pub struct MetricPointEntry {
    pub xy: [f64; 2],
    pub index: usize,
}

impl RTreeObject for MetricPointEntry {
    type Envelope = AABB<[f64; 2]>;

    fn envelope(&self) -> Self::Envelope {
        AABB::from_point(self.xy)
    }
}

impl PointDistance for MetricPointEntry {
    fn distance_2(&self, point: &[f64; 2]) -> f64 {
        let dx = self.xy[0] - point[0];
        let dy = self.xy[1] - point[1];
        dx * dx + dy * dy
    }
}

/// Metric-projected AABB entry in an R-Tree so 200m–400m long platforms are never missed by centroid search.
#[derive(Debug, Clone, Copy)]
pub struct MetricAabbEntry {
    pub envelope: AABB<[f64; 2]>,
    pub index: usize,
}

impl RTreeObject for MetricAabbEntry {
    type Envelope = AABB<[f64; 2]>;

    fn envelope(&self) -> Self::Envelope {
        self.envelope
    }
}

impl PointDistance for MetricAabbEntry {
    fn distance_2(&self, point: &[f64; 2]) -> f64 {
        self.envelope.distance_2(point)
    }
}

#[derive(Debug, Clone)]
struct StationAnchor {
    name: String,
    point: [f64; 2],
}

/// Assembled OSM transit network & station anatomy with metric R-Trees and O(1) tag/ID indices.
pub struct OsmData {
    pub projection: LocalProjection,
    pub bbox: BBox,
    pub station_names_policy: String,
    pub mode_ways: FastHashMap<TransitMode, Vec<OsmTrackWay>>,
    pub station_nodes: Vec<OsmStationNode>,
    pub stop_nodes: Vec<OsmStopNode>,
    pub platforms: Vec<OsmPlatform>,
    pub buildings: Vec<StationBuilding>,
    pub passages: Vec<StationPassage>,
    pub exits: Vec<StationExit>,
    pub station_tracks: Vec<StationTrack>,
    pub stop_area_count: usize,
    pub stop_area_links: FastHashMap<OsmId, Vec<OsmId>>,
    pub station_node_rtree: RTree<MetricPointEntry>,
    pub stop_node_rtree: RTree<MetricPointEntry>,
    pub platform_rtree: RTree<MetricAabbEntry>,
    pub osm_id_index: FastHashMap<OsmId, OsmFeatureRef>,
    pub tag_index: FastHashMap<(String, String), Vec<OsmFeatureRef>>,
}

fn resolve_way_coords(
    node_ids: &[i64],
    coords_e7: &FastHashMap<i64, (i32, i32)>,
) -> Option<Vec<[f64; 2]>> {
    let mut out = Vec::with_capacity(node_ids.len());
    for &nid in node_ids {
        let &(lng_e7, lat_e7) = coords_e7.get(&nid)?;
        out.push(CompactCoord::to_wgs84(lng_e7, lat_e7));
    }
    if out.len() >= 2 { Some(out) } else { None }
}

fn shape_metric_aabb(geom: &ShapeGeom, proj: &LocalProjection) -> AABB<[f64; 2]> {
    let bb = shape_bbox(geom);
    let min_xy = proj.project([bb.min_lng, bb.min_lat]);
    let max_xy = proj.project([bb.max_lng, bb.max_lat]);
    AABB::from_corners(
        [min_xy[0].min(max_xy[0]), min_xy[1].min(max_xy[1])],
        [min_xy[0].max(max_xy[0]), min_xy[1].max(max_xy[1])],
    )
}

fn min_dist_to_polyline_xy(pt_xy: [f64; 2], coords: &[[f64; 2]], proj: &LocalProjection) -> f64 {
    let mut best = f64::INFINITY;
    for win in coords.windows(2) {
        let (_, d) = project_point_to_segment_xy(pt_xy, proj.project(win[0]), proj.project(win[1]));
        if d < best {
            best = d;
        }
    }
    best
}

struct StationAnchorIndex<'a> {
    proj: &'a LocalProjection,
    anchor_rtree: &'a RTree<MetricPointEntry>,
    anchors: &'a [StationAnchor],
    stop_area_links: &'a FastHashMap<OsmId, Vec<OsmId>>,
    anchor_name_by_osm: &'a FastHashMap<OsmId, String>,
    osm_overrides: &'a OsmOverrides,
    region_hooks: &'a dyn RegionHooks,
}

impl StationAnchorIndex<'_> {
    fn resolve(
        &self,
        point: [f64; 2],
        feature_name: Option<&str>,
        osm_id: Option<OsmId>,
        radius_m: f64,
    ) -> Option<String> {
        if let Some(id) = osm_id
            && let Some(forced) = self.osm_overrides.station_name_override(id)
        {
            return Some(forced.to_string());
        }
        if let Some(id) = osm_id
            && let Some(linked) = self.stop_area_links.get(&id)
        {
            for &member in linked {
                if let Some(name) = self.anchor_name_by_osm.get(&member) {
                    return Some(name.clone());
                }
            }
        }

        let query_xy = self.proj.project(point);
        let search_r = radius_m * self.proj.search_radius_factor(point[1]);
        let radius_sq = search_r * search_r;
        let mut best: Option<(f64, &str)> = None;
        for entry in self.anchor_rtree.nearest_neighbor_iter_with_distance_2(&query_xy) {
            if entry.1 > radius_sq {
                break;
            }
            let anchor = &self.anchors[entry.0.index];
            let d_m = dist_m(point, anchor.point);
            if d_m > radius_m {
                continue;
            }
            let score = self
                .region_hooks
                .score_station_anchor(feature_name, &anchor.name, d_m);
            if score > radius_m {
                continue;
            }
            if best.is_none_or(|(best_score, _)| score < best_score) {
                best = Some((score, anchor.name.as_str()));
            }
        }
        best.map(|(_, name)| name.to_string())
    }
}

struct LinkedPlatformRef {
    osm_id: i64,
    ref_code: Option<String>,
}

/// Assembles extracted PBF data into metric-projected R-Trees, station anatomy, track-platform links,
/// and O(1) lookup tables.
pub(crate) fn assemble_osm_data(
    extracted: ExtractedOsm,
    bbox: BBox,
    config: &MatchConfig,
    osm_overrides: &OsmOverrides,
    station_names: &NamePolicy,
    region_hooks: &dyn RegionHooks,
) -> OsmData {
    let projection = LocalProjection::from_bbox(bbox);
    let filter_bbox = bbox.expand(0.05);

    // 1. Assemble track ways grouped by TransitMode (applying region OsmOverrides uniformly
    //    for both fresh PBF loads and RailCapture reuses!).
    let mut mode_ways: FastHashMap<TransitMode, Vec<OsmTrackWay>> = FastHashMap::default();
    let mut seen_track_ways: FastHashSet<(TransitMode, i64)> = FastHashSet::default();
    for raw in extracted.track_ways {
        if !seen_track_ways.insert((raw.mode, raw.way_id)) {
            continue;
        }
        if osm_overrides.is_way_ignored(raw.way_id) {
            continue;
        }
        let Some(coords) = resolve_way_coords(&raw.node_ids, &extracted.coords) else {
            continue;
        };
        if !coords.iter().any(|c| filter_bbox.contains(c[0], c[1])) {
            continue;
        }
        let dir = osm_overrides
            .way_dir_override(raw.way_id)
            .unwrap_or(raw.dir);
        mode_ways.entry(raw.mode).or_default().push(OsmTrackWay {
            way_id: raw.way_id,
            mode: raw.mode,
            dir,
            name: raw.name,
            track_ref: raw.track_ref,
            node_ids: raw.node_ids,
            coords,
        });
    }

    // 2. Assemble stop_area bidirectional links (typed OsmId -> Vec<OsmId>).
    let stop_area_count = extracted.stop_areas.len();
    let mut stop_area_links: FastHashMap<OsmId, Vec<OsmId>> = FastHashMap::default();
    for area in &extracted.stop_areas {
        for &a in &area.members {
            let list = stop_area_links.entry(a).or_default();
            for &b in &area.members {
                if a != b && !list.contains(&b) {
                    list.push(b);
                }
            }
        }
    }

    // 3. Assemble station nodes, stop nodes, buildings, passages, exits, and platforms.
    let mut seen_stations: FastHashSet<OsmId> = FastHashSet::default();
    let mut station_nodes: Vec<OsmStationNode> = Vec::new();
    let mut anchor_name_by_osm: FastHashMap<OsmId, String> = FastHashMap::default();
    let mut anchors: Vec<StationAnchor> = Vec::new();

    for raw in extracted.station_nodes {
        if !filter_bbox.contains(raw.point[0], raw.point[1]) || !seen_stations.insert(raw.osm_id) {
            continue;
        }
        let name = osm_overrides
            .station_name_override(raw.osm_id)
            .map(str::to_string)
            .unwrap_or(raw.name);
        let normalized_name = station_names.normalize_station_name(&name);
        anchor_name_by_osm.insert(raw.osm_id, name.clone());
        anchors.push(StationAnchor {
            name: name.clone(),
            point: raw.point,
        });
        station_nodes.push(OsmStationNode {
            osm_id: raw.osm_id,
            point: raw.point,
            name,
            normalized_name,
            level: raw.level,
            layer: raw.layer,
            modes: raw.modes,
            extra_tags: raw.extra_tags,
        });
    }

    let mut seen_stops: FastHashSet<OsmId> = FastHashSet::default();
    let mut stop_nodes: Vec<OsmStopNode> = Vec::new();
    for raw in extracted.stop_nodes {
        if !filter_bbox.contains(raw.point[0], raw.point[1]) || !seen_stops.insert(raw.osm_id) {
            continue;
        }
        let modes = osm_overrides
            .platform_modes_override(raw.osm_id)
            .unwrap_or(raw.modes);
        let normalized_name = raw
            .name
            .as_deref()
            .map(|n| station_names.normalize_stop_name(n))
            .unwrap_or_default();
        stop_nodes.push(OsmStopNode {
            osm_id: raw.osm_id,
            point: raw.point,
            name: raw.name,
            normalized_name,
            ref_code: raw.ref_code,
            level: raw.level,
            layer: raw.layer,
            modes,
            extra_tags: raw.extra_tags,
        });
    }

    let mut buildings: Vec<StationBuilding> = Vec::new();
    let mut seen_buildings: FastHashSet<OsmId> = FastHashSet::default();
    for raw in extracted.building_ways {
        if !seen_buildings.insert(OsmId::Way(raw.osm_id)) {
            continue;
        }
        let Some(mut coords) = resolve_way_coords(&raw.node_ids, &extracted.coords) else {
            continue;
        };
        if !coords.iter().any(|c| filter_bbox.contains(c[0], c[1])) {
            continue;
        }
        let geom = if coords.len() >= 4 && coords.first() == coords.last() {
            ShapeGeom::Polygon(vec![coords])
        } else if coords.len() >= 3 {
            coords.push(coords[0]);
            ShapeGeom::Polygon(vec![coords])
        } else {
            ShapeGeom::LineString(coords)
        };
        if let Some(ref bname) = raw.name {
            let center = shape_center(&geom);
            anchor_name_by_osm.insert(OsmId::Way(raw.osm_id), bname.clone());
            anchors.push(StationAnchor {
                name: bname.clone(),
                point: center,
            });
        }
        buildings.push(StationBuilding {
            osm_id: raw.osm_id,
            geometry: geom,
            name: raw.name,
            building_type: raw.building_type,
            level: raw.level,
            wheelchair: raw.wheelchair,
        });
    }

    let mut platforms: Vec<OsmPlatform> = Vec::new();
    let mut seen_plat_ways: FastHashSet<OsmId> = FastHashSet::default();
    for mut raw in extracted.platform_ways {
        if !seen_plat_ways.insert(raw.osm_id) {
            continue;
        }
        let Some(coords) = resolve_way_coords(&raw.node_ids, &extracted.coords) else {
            continue;
        };
        if !coords.iter().any(|c| filter_bbox.contains(c[0], c[1])) {
            continue;
        }
        if let Some(overridden) = osm_overrides.platform_modes_override(raw.osm_id) {
            raw.tags.platform_modes = overridden;
            raw.explicit_mode = true;
        }
        let geometry = if raw.is_area && coords.len() >= 4 && coords.first() == coords.last() {
            ShapeGeom::Polygon(vec![coords])
        } else {
            ShapeGeom::LineString(coords)
        };
        let center = shape_center(&geometry);
        let normalized_name = raw
            .tags
            .name
            .as_deref()
            .map(|n| station_names.normalize_stop_name(n))
            .unwrap_or_default();
        platforms.push(OsmPlatform {
            osm_id: raw.osm_id,
            geometry,
            center,
            inner_holes: 0,
            tags: raw.tags,
            explicit_mode: raw.explicit_mode,
            normalized_name,
            station_name: None,
            normalized_station_name: String::new(),
            track_refs: Vec::new(),
            track_way_ids: Vec::new(),
            extra_tags: raw.extra_tags,
        });
    }

    // Multipolygons (platforms, buildings, passages) — supporting multi-outer-ring polygons + holes!
    let mut typed_passages: Vec<(OsmId, StationPassage)> = Vec::new();
    let mut seen_rels: FastHashSet<i64> = FastHashSet::default();
    for mp in extracted.multipolygons {
        if !seen_rels.insert(mp.rel_id) {
            continue;
        }
        let resolved = resolve_multipolygon_shapes(
            &mp.outer_way_ids,
            &mp.inner_way_ids,
            &extracted.mp_member_ways,
            &extracted.coords,
        );
        let mp_plat_override = if matches!(mp.kind, MultipolygonKind::Platform { .. }) {
            osm_overrides.platform_modes_override(OsmId::Relation(mp.rel_id))
        } else {
            None
        };
        for (geometry, inner_holes) in resolved {
            let center = shape_center(&geometry);
            if !filter_bbox.contains(center[0], center[1]) {
                continue;
            }
            match &mp.kind {
                MultipolygonKind::Platform {
                    tags,
                    explicit_mode,
                    extra_tags,
                } => {
                    let mut ptags = tags.clone();
                    let mut exp = *explicit_mode;
                    if let Some(overridden) = mp_plat_override {
                        ptags.platform_modes = overridden;
                        exp = true;
                    }
                    let normalized_name = ptags
                        .name
                        .as_deref()
                        .map(|n| station_names.normalize_stop_name(n))
                        .unwrap_or_default();
                    platforms.push(OsmPlatform {
                        osm_id: OsmId::Relation(mp.rel_id),
                        geometry,
                        center,
                        inner_holes,
                        tags: ptags,
                        explicit_mode: exp,
                        normalized_name,
                        station_name: None,
                        normalized_station_name: String::new(),
                        track_refs: Vec::new(),
                        track_way_ids: Vec::new(),
                        extra_tags: extra_tags.clone(),
                    });
                }
                MultipolygonKind::Building {
                    name,
                    building_type,
                    level,
                    wheelchair,
                } => {
                    if let Some(bname) = name {
                        anchor_name_by_osm.insert(OsmId::Relation(mp.rel_id), bname.clone());
                        anchors.push(StationAnchor {
                            name: bname.clone(),
                            point: center,
                        });
                    }
                    buildings.push(StationBuilding {
                        osm_id: mp.rel_id,
                        geometry,
                        name: name.clone(),
                        building_type: building_type.clone(),
                        level: level.clone(),
                        wheelchair: wheelchair.clone(),
                    });
                }
                MultipolygonKind::Passage {
                    passage_type,
                    name,
                    level,
                    layer,
                } => {
                    typed_passages.push((
                        OsmId::Relation(mp.rel_id),
                        StationPassage {
                            osm_id: mp.rel_id,
                            passage_type: *passage_type,
                            geometry,
                            name: name.clone(),
                            level: level.clone(),
                            layer: *layer,
                            station_name: None,
                        },
                    ));
                }
            }
        }
    }

    let mut seen_passages: FastHashSet<i64> = FastHashSet::default();
    for raw in extracted.passage_ways {
        if !seen_passages.insert(raw.osm_id) {
            continue;
        }
        let Some(coords) = resolve_way_coords(&raw.node_ids, &extracted.coords) else {
            continue;
        };
        if !coords.iter().any(|c| filter_bbox.contains(c[0], c[1])) {
            continue;
        }
        let geometry = if raw.is_area && coords.len() >= 4 && coords.first() == coords.last() {
            ShapeGeom::Polygon(vec![coords])
        } else {
            ShapeGeom::LineString(coords)
        };
        typed_passages.push((
            OsmId::Way(raw.osm_id),
            StationPassage {
                osm_id: raw.osm_id,
                passage_type: raw.passage_type,
                geometry,
                name: raw.name,
                level: raw.level,
                layer: raw.layer,
                station_name: None,
            },
        ));
    }

    // Build metric R-Tree over station anchors.
    let anchor_entries: Vec<MetricPointEntry> = anchors
        .iter()
        .enumerate()
        .map(|(index, a)| MetricPointEntry {
            xy: projection.project(a.point),
            index,
        })
        .collect();
    let anchor_rtree = RTree::bulk_load(anchor_entries);

    // 4. Build metric AABB R-Tree over rail-like track ways for track<->platform linking and
    //    untagged `railway=platform` tram reclassification.
    let mut rail_ways_flat: Vec<(TransitMode, usize)> = Vec::new();
    let mut rail_way_aabbs: Vec<MetricAabbEntry> = Vec::new();
    for (&mode, ways) in &mode_ways {
        if !mode.is_rail_like() {
            continue;
        }
        for (way_idx, way) in ways.iter().enumerate() {
            let mut bb = BBox::empty();
            for &c in &way.coords {
                bb.include(c);
            }
            let min_xy = projection.project([bb.min_lng, bb.min_lat]);
            let max_xy = projection.project([bb.max_lng, bb.max_lat]);
            let flat_idx = rail_ways_flat.len();
            rail_ways_flat.push((mode, way_idx));
            rail_way_aabbs.push(MetricAabbEntry {
                envelope: AABB::from_corners(
                    [min_xy[0].min(max_xy[0]), min_xy[1].min(max_xy[1])],
                    [min_xy[0].max(max_xy[0]), min_xy[1].max(max_xy[1])],
                ),
                index: flat_idx,
            });
        }
    }
    let rail_way_rtree = RTree::bulk_load(rail_way_aabbs);

    let anchor_index = StationAnchorIndex {
        proj: &projection,
        anchor_rtree: &anchor_rtree,
        anchors: &anchors,
        stop_area_links: &stop_area_links,
        anchor_name_by_osm: &anchor_name_by_osm,
        osm_overrides,
        region_hooks,
    };

    // 5. Link platforms to station anchors (via RegionHooks) and adjacent rail/tram tracks.
    let track_r = config.station_anatomy.station_track_radius_m;
    let tram_reclass_r = config.station_anatomy.untagged_tram_platform_radius_m;
    let search_r = track_r.max(tram_reclass_r);
    let mut track_to_platforms: FastHashMap<(TransitMode, usize), Vec<LinkedPlatformRef>> =
        FastHashMap::default();

    for platform in &mut platforms {
        let plat_aabb = shape_metric_aabb(&platform.geometry, &projection);
        let pad_x = search_r * projection.search_radius_factor(platform.center[1]);
        let expanded = AABB::from_corners(
            [plat_aabb.lower()[0] - pad_x, plat_aabb.lower()[1] - search_r],
            [plat_aabb.upper()[0] + pad_x, plat_aabb.upper()[1] + search_r],
        );

        let mut near_tram = false;
        let mut near_heavy_rail = false;
        let center_xy = projection.project(platform.center);
        let plat_raw_id = match platform.osm_id {
            OsmId::Way(id) | OsmId::Relation(id) | OsmId::Node(id) => id,
        };

        for hit in rail_way_rtree.locate_in_envelope_intersecting(&expanded) {
            let (mode, way_idx) = rail_ways_flat[hit.index];
            let way = &mode_ways[&mode][way_idx];
            // Check minimum distance from track vertices to platform geometry OR platform center to track.
            let mut min_d = min_dist_to_polyline_xy(center_xy, &way.coords, &projection);
            if min_d > search_r {
                for &pt in &way.coords {
                    let d = point_to_shape_dist_m(pt, &platform.geometry);
                    if d < min_d {
                        min_d = d;
                    }
                    if min_d <= track_r {
                        break;
                    }
                }
            }
            if min_d <= tram_reclass_r && mode == TransitMode::Tram {
                near_tram = true;
            }
            if min_d <= track_r && matches!(mode, TransitMode::Rail | TransitMode::Subway) {
                near_heavy_rail = true;
            }
            if min_d <= track_r {
                if !platform.track_way_ids.contains(&way.way_id) {
                    platform.track_way_ids.push(way.way_id);
                }
                if let Some(ref tref) = way.track_ref
                    && !platform.track_refs.contains(tref)
                {
                    platform.track_refs.push(tref.clone());
                }
                track_to_platforms
                    .entry((mode, way_idx))
                    .or_default()
                    .push(LinkedPlatformRef {
                        osm_id: plat_raw_id,
                        ref_code: platform.tags.ref_code.clone(),
                    });
            }
        }

        // Reclassify untagged legacy `railway=platform` adjacent to tram tracks (and not heavy rail).
        if !platform.explicit_mode
            && platform.tags.platform_modes == PlatformModes::RAIL
            && near_tram
            && !near_heavy_rail
        {
            platform.tags.platform_modes = PlatformModes::TRAM;
        }

        // Only assign parent station names to rail/subway/ferry/aerial platforms (not street bus/tram stops
        // unless explicitly linked by a stop_area or station anchor override).
        let eligible_station = platform.tags.platform_modes.intersects(
            PlatformModes::RAIL
                | PlatformModes::SUBWAY
                | PlatformModes::LIGHT_RAIL
                | PlatformModes::MONORAIL
                | PlatformModes::FUNICULAR
                | PlatformModes::FERRY
                | PlatformModes::AERIALWAY,
        );
        if eligible_station {
            let station_name = anchor_index.resolve(
                platform.center,
                platform.tags.name.as_deref(),
                Some(platform.osm_id),
                config.station_anatomy.station_name_radius_m,
            );
            if let Some(sname) = station_name {
                platform.normalized_station_name = station_names.normalize_station_name(&sname);
                platform.station_name = Some(sname);
            }
        }
    }

    // 6. Materialize StationTracks linked to platforms.
    let mut station_tracks: Vec<StationTrack> = Vec::with_capacity(track_to_platforms.len());
    for ((mode, way_idx), linked_plats) in track_to_platforms {
        let way = &mode_ways[&mode][way_idx];
        let mid = way.coords[way.coords.len() / 2];
        let station_name = anchor_index.resolve(
            mid,
            way.name.as_deref(),
            Some(OsmId::Way(way.way_id)),
            config.station_anatomy.station_name_radius_m,
        );
        let mut platform_osm_ids = Vec::new();
        let mut platform_refs = Vec::new();
        for linked in linked_plats {
            if !platform_osm_ids.contains(&linked.osm_id) {
                platform_osm_ids.push(linked.osm_id);
            }
            if let Some(r) = linked.ref_code
                && !platform_refs.contains(&r)
            {
                platform_refs.push(r);
            }
        }
        station_tracks.push(StationTrack {
            osm_way_id: way.way_id,
            mode,
            track_ref: way.track_ref.clone(),
            oneway: way.dir,
            station_name,
            platform_refs,
            platform_osm_ids,
            coordinates: way.coords.clone(),
        });
    }

    // 7. Filter passages and exits to those actually near a station anchor (within passage_radius_m).
    let passage_r = config.station_anatomy.passage_radius_m;
    let mut passages: Vec<StationPassage> = Vec::new();
    for (typed_id, mut passage) in typed_passages {
        let center = shape_center(&passage.geometry);
        passage.station_name = anchor_index.resolve(
            center,
            passage.name.as_deref(),
            Some(typed_id),
            passage_r,
        );
        if passage.station_name.is_some() {
            passages.push(passage);
        }
    }

    let mut exits: Vec<StationExit> = Vec::new();
    let mut seen_exits: FastHashSet<i64> = FastHashSet::default();
    for raw in extracted.exit_nodes {
        if !filter_bbox.contains(raw.point[0], raw.point[1]) || !seen_exits.insert(raw.osm_id) {
            continue;
        }
        let sname = anchor_index.resolve(
            raw.point,
            raw.name.as_deref(),
            Some(OsmId::Node(raw.osm_id)),
            passage_r,
        );
        if sname.is_some()
            || matches!(
                raw.attached_to,
                ExitAttachment::SubwayEntrance | ExitAttachment::PtEntrance
            )
        {
            exits.push(StationExit {
                osm_id: raw.osm_id,
                point: raw.point,
                name: raw.name,
                ref_code: raw.ref_code,
                entrance: raw.entrance,
                level: raw.level,
                wheelchair: raw.wheelchair,
                station_name: sname,
                attached_to: raw.attached_to,
            });
        }
    }

    // 8. Build metric R-Trees and O(1) OsmId & tag indices.
    let station_node_rtree = RTree::bulk_load(
        station_nodes
            .iter()
            .enumerate()
            .map(|(index, s)| MetricPointEntry {
                xy: projection.project(s.point),
                index,
            })
            .collect(),
    );
    let stop_node_rtree = RTree::bulk_load(
        stop_nodes
            .iter()
            .enumerate()
            .map(|(index, s)| MetricPointEntry {
                xy: projection.project(s.point),
                index,
            })
            .collect(),
    );
    let platform_rtree = RTree::bulk_load(
        platforms
            .iter()
            .enumerate()
            .map(|(index, p)| MetricAabbEntry {
                envelope: shape_metric_aabb(&p.geometry, &projection),
                index,
            })
            .collect(),
    );

    let mut osm_id_index: FastHashMap<OsmId, OsmFeatureRef> = FastHashMap::default();
    let mut tag_index: FastHashMap<(String, String), Vec<OsmFeatureRef>> = FastHashMap::default();

    for (idx, st) in station_nodes.iter().enumerate() {
        let fref = OsmFeatureRef::StationNode(idx);
        osm_id_index.insert(st.osm_id, fref);
        for (k, v) in &st.extra_tags {
            tag_index
                .entry((k.clone(), v.to_ascii_lowercase()))
                .or_default()
                .push(fref);
        }
    }
    for (idx, plat) in platforms.iter().enumerate() {
        let fref = OsmFeatureRef::Platform(idx);
        osm_id_index.entry(plat.osm_id).or_insert(fref);
        for (k, v) in &plat.extra_tags {
            tag_index
                .entry((k.clone(), v.to_ascii_lowercase()))
                .or_default()
                .push(fref);
        }
    }
    for (idx, sn) in stop_nodes.iter().enumerate() {
        let fref = OsmFeatureRef::StopNode(idx);
        osm_id_index.entry(sn.osm_id).or_insert(fref);
        for (k, v) in &sn.extra_tags {
            tag_index
                .entry((k.clone(), v.to_ascii_lowercase()))
                .or_default()
                .push(fref);
        }
    }

    OsmData {
        projection,
        bbox,
        station_names_policy: station_names.name.clone(),
        mode_ways,
        station_nodes,
        stop_nodes,
        platforms,
        buildings,
        passages,
        exits,
        station_tracks,
        stop_area_count,
        stop_area_links,
        station_node_rtree,
        stop_node_rtree,
        platform_rtree,
        osm_id_index,
        tag_index,
    }
}

impl OsmData {
    fn feature_to_match(
        &self,
        fref: OsmFeatureRef,
        gtfs_point: [f64; 2],
        reason: &'static str,
    ) -> StopPlacementMatch {
        match fref {
            OsmFeatureRef::StationNode(idx) => {
                let st = &self.station_nodes[idx];
                StopPlacementMatch {
                    point: st.point,
                    placement: StopPlacement::OsmStationExact,
                    osm_id: Some(st.osm_id),
                    osm_platform_id: None,
                    osm_name: Some(st.name.clone()),
                    level: st.level.clone(),
                    layer: st.layer,
                    snap_distance_m: dist_m(gtfs_point, st.point),
                    reason,
                    pin_single_platform: false,
                }
            }
            OsmFeatureRef::Platform(idx) => {
                let plat = &self.platforms[idx];
                StopPlacementMatch {
                    point: plat.center,
                    placement: StopPlacement::OsmPlatformCenter,
                    osm_id: Some(plat.osm_id),
                    osm_platform_id: Some(plat.osm_id),
                    osm_name: plat.tags.name.clone().or_else(|| plat.station_name.clone()),
                    level: plat.tags.level.clone(),
                    layer: plat.tags.layer,
                    snap_distance_m: point_to_shape_dist_m(gtfs_point, &plat.geometry),
                    reason,
                    pin_single_platform: false,
                }
            }
            OsmFeatureRef::StopNode(idx) => {
                let sn = &self.stop_nodes[idx];
                StopPlacementMatch {
                    point: sn.point,
                    placement: StopPlacement::OsmStopNode,
                    osm_id: Some(sn.osm_id),
                    osm_platform_id: None,
                    osm_name: sn.name.clone(),
                    level: sn.level.clone(),
                    layer: sn.layer,
                    snap_distance_m: dist_m(gtfs_point, sn.point),
                    reason,
                    pin_single_platform: false,
                }
            }
        }
    }

    fn feature_modes(&self, fref: OsmFeatureRef) -> PlatformModes {
        match fref {
            OsmFeatureRef::StationNode(idx) => self.station_nodes[idx].modes,
            OsmFeatureRef::Platform(idx) => self.platforms[idx].tags.platform_modes,
            OsmFeatureRef::StopNode(idx) => self.stop_nodes[idx].modes,
        }
    }
}

impl OsmLookupView for OsmData {
    fn find_by_tag(
        &self,
        point: [f64; 2],
        mode: TransitMode,
        tag_key: &str,
        tag_value: &str,
        max_dist_m: f64,
        config: &MatchConfig,
    ) -> Option<StopPlacementMatch> {
        let candidates = self
            .tag_index
            .get(&(tag_key.to_string(), tag_value.trim().to_ascii_lowercase()))?;
        let mut best: Option<(f64, StopPlacementMatch)> = None;
        for &fref in candidates {
            let fmodes = self.feature_modes(fref);
            if !fmodes.is_empty() && !config.mode_accepts_platform(mode, fmodes) {
                continue;
            }
            let m = self.feature_to_match(fref, point, "lookup:tag");
            if m.snap_distance_m <= max_dist_m
                && best.as_ref().is_none_or(|(bd, _)| m.snap_distance_m < *bd)
            {
                best = Some((m.snap_distance_m, m));
            }
        }
        best.map(|(_, m)| m)
    }

    fn find_platform_by_ref_or_name(
        &self,
        point: [f64; 2],
        mode: TransitMode,
        ref_or_name: &str,
        max_dist_m: f64,
        config: &MatchConfig,
    ) -> Option<StopPlacementMatch> {
        let target = ref_or_name.trim().to_ascii_lowercase();
        if target.is_empty() {
            return None;
        }
        let query_xy = self.projection.project(point);
        let pad_x = max_dist_m * self.projection.search_radius_factor(point[1]);
        let search_env = AABB::from_corners(
            [query_xy[0] - pad_x, query_xy[1] - max_dist_m],
            [query_xy[0] + pad_x, query_xy[1] + max_dist_m],
        );

        let mut best: Option<(f64, usize)> = None;
        for entry in self.platform_rtree.locate_in_envelope_intersecting(&search_env) {
            let plat = &self.platforms[entry.index];
            if !config.mode_accepts_platform(mode, plat.tags.platform_modes) {
                continue;
            }
            let matches_ref = plat
                .tags
                .ref_code
                .as_deref()
                .is_some_and(|r| r.trim().eq_ignore_ascii_case(&target));
            let matches_name = plat
                .tags
                .name
                .as_deref()
                .is_some_and(|n| n.trim().eq_ignore_ascii_case(&target));
            if !matches_ref && !matches_name {
                continue;
            }
            let d = point_to_shape_dist_m(point, &plat.geometry);
            if d <= max_dist_m && best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, entry.index));
            }
        }
        best.map(|(_, idx)| {
            self.feature_to_match(OsmFeatureRef::Platform(idx), point, "lookup:platform_ref")
        })
    }

    fn resolve_osm_id(&self, point: [f64; 2], osm_id: OsmId) -> Option<StopPlacementMatch> {
        let &fref = self.osm_id_index.get(&osm_id)?;
        Some(self.feature_to_match(fref, point, "lookup:osm_id"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::hooks::DEFAULT_REGION_HOOKS;
    use crate::osm::pbf::RawPlatformWay;

    #[test]
    fn metric_platform_aabb_finds_long_platform_at_high_latitude_without_centroid_miss() {
        // 400m long rail platform in Helsinki (60.17° N) stretching north-south.
        // Centroid is 200m away from the northern tip, yet a GTFS stop at the northern tip is 0m from the platform!
        let mut extracted = ExtractedOsm::default();
        let insert_pt = |map: &mut FastHashMap<i64, (i32, i32)>, id: i64, lng: f64, lat: f64| {
            let cc = CompactCoord::from_wgs84(id, lng, lat);
            map.insert(id, (cc.lng_e7, cc.lat_e7));
        };
        insert_pt(&mut extracted.coords, 1, 24.9410, 60.1700);
        insert_pt(&mut extracted.coords, 2, 24.9411, 60.1700);
        insert_pt(&mut extracted.coords, 3, 24.9411, 60.1736); // ~400m north!
        insert_pt(&mut extracted.coords, 4, 24.9410, 60.1736);

        extracted.platform_ways.push(RawPlatformWay {
            osm_id: OsmId::Way(9001),
            node_ids: vec![1, 2, 3, 4, 1],
            is_area: true,
            tags: PlatformTags {
                name: Some("Raide 5".into()),
                ref_code: Some("5".into()),
                level: None,
                layer: None,
                location: None,
                covered: None,
                wheelchair: None,
                tactile_paving: None,
                surface: None,
                platform_modes: PlatformModes::RAIL,
            },
            explicit_mode: true,
            extra_tags: vec![("ref:HSL".into(), "H0005".into())],
        });

        let bbox = BBox {
            min_lng: 24.93,
            min_lat: 60.16,
            max_lng: 24.95,
            max_lat: 60.18,
        };
        let cfg = MatchConfig::default();
        let osm = assemble_osm_data(
            extracted,
            bbox,
            &cfg,
            &OsmOverrides::default(),
            &NamePolicy::finnish(),
            &DEFAULT_REGION_HOOKS,
        );

        let north_tip = [24.94105, 60.17355];
        // Centroid distance is ~195m, which would miss an 80m centroid search!
        assert!(dist_m(north_tip, osm.platforms[0].center) > 150.0);

        // With metric AABB envelopes, an 80m search around north_tip finds the platform at 0m!
        let matched = osm
            .find_platform_by_ref_or_name(north_tip, TransitMode::Rail, "5", 80.0, &cfg)
            .expect("AABB R-Tree must find 400m platform from its tip");
        assert_eq!(matched.osm_id, Some(OsmId::Way(9001)));
        assert!(matched.snap_distance_m < 1.0);

        // O(1) tag lookup via OsmLookupView
        let tag_hit = osm
            .find_by_tag(north_tip, TransitMode::Rail, "ref:HSL", "H0005", 80.0, &cfg)
            .expect("ref:HSL lookup must succeed");
        assert_eq!(tag_hit.osm_id, Some(OsmId::Way(9001)));
    }
}
