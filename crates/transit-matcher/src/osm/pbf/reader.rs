use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use osmpbf::{Blob, BlobDecode, BlobReader, ByteOffset, Element};
use rayon::prelude::*;
use transit_registry::ShapeGeom;

use crate::config::MatchConfig;
use crate::error::{MatcherError, MatcherResult};
use crate::fast_hash::{FastHashMap, FastHashSet};
use crate::geo::{BoundingBox, point_in_ring, stitch_rings};

use super::extract::{
    Pass1BatchOutput, collect_needed_multipolygon_ways, collect_needed_nodes, process_relation,
    process_tagged_node, process_way,
};
use super::raw_types::{CompactCoord, ExtractedOsm};

const BLOB_BATCH_SIZE: usize = 64;

fn read_blob_batch(
    reader: &mut BlobReader<BufReader<File>>,
    path: &Path,
) -> MatcherResult<Vec<(Option<u64>, Blob)>> {
    let mut batch = Vec::with_capacity(BLOB_BATCH_SIZE);
    for _ in 0..BLOB_BATCH_SIZE {
        let Some(next) = reader.next() else {
            break;
        };
        let blob = next.map_err(|error| MatcherError::osm_pbf(path, error.to_string()))?;
        let offset = blob.offset().map(|byte_offset| byte_offset.0);
        batch.push((offset, blob));
    }
    Ok(batch)
}

/// Reads a single `.osm.pbf` file into extracted features and compact coordinates, optionally
/// capturing unclipped rail/station anatomy for reuse by subsequent rail-only regions.
pub(crate) fn read_single_pbf(
    path: &Path,
    bbox: BoundingBox,
    config: &MatchConfig,
    capture_rail: bool,
) -> MatcherResult<(ExtractedOsm, Option<ExtractedOsm>)> {
    let coord_bbox = bbox.expand(0.05);
    let (mut extracted, mut rail_captured, first_way_offset) =
        scan_features_pass(path, coord_bbox, config, capture_rail)?;

    fetch_multipolygon_member_ways(
        path,
        first_way_offset,
        &mut extracted,
        rail_captured.as_mut(),
    )?;

    resolve_needed_node_coords(
        path,
        coord_bbox,
        first_way_offset,
        capture_rail,
        &mut extracted,
        rail_captured.as_mut(),
    )?;

    Ok((extracted, rail_captured))
}

fn scan_features_pass(
    path: &Path,
    coord_bbox: BoundingBox,
    config: &MatchConfig,
    capture_rail: bool,
) -> MatcherResult<(ExtractedOsm, Option<ExtractedOsm>, Option<u64>)> {
    let rail_capture_config = capture_rail.then(|| {
        let mut rail_config = MatchConfig::default();
        rail_config.exclude_modes(&[
            transit_registry::TransitMode::Bus,
            transit_registry::TransitMode::Trolleybus,
        ]);
        rail_config
    });
    let mut reader =
        BlobReader::from_path(path).map_err(|error| MatcherError::osm_pbf(path, error.to_string()))?;
    let mut extracted = ExtractedOsm::default();
    let mut rail_captured = capture_rail.then(ExtractedOsm::default);
    let mut first_way_offset: Option<u64> = None;

    loop {
        let batch = read_blob_batch(&mut reader, path)?;
        if batch.is_empty() {
            break;
        }
        let batch_results: Vec<Pass1BatchOutput> = batch
            .into_par_iter()
            .map(|(offset, blob)| -> MatcherResult<Pass1BatchOutput> {
                let mut local = Pass1BatchOutput {
                    first_way_offset: None,
                    has_ways_or_relations: false,
                    extracted: ExtractedOsm::default(),
                    rail_capture: capture_rail.then(ExtractedOsm::default),
                };
                if let BlobDecode::OsmData(block) = blob
                    .decode()
                    .map_err(|error| MatcherError::osm_pbf(path, error.to_string()))?
                {
                    let mut tag_buffer: Vec<(&str, &str)> = Vec::new();
                    for element in block.elements() {
                        match element {
                            Element::DenseNode(dense_node) => {
                                tag_buffer.clear();
                                tag_buffer.extend(dense_node.tags());
                                if !tag_buffer.is_empty() {
                                    let lng = dense_node.lon();
                                    let lat = dense_node.lat();
                                    let in_bbox = coord_bbox.contains(lng, lat);
                                    process_tagged_node(
                                        dense_node.id(),
                                        [lng, lat],
                                        &tag_buffer,
                                        in_bbox,
                                        capture_rail,
                                        &mut local,
                                    );
                                }
                            }
                            Element::Node(node) => {
                                tag_buffer.clear();
                                tag_buffer.extend(node.tags());
                                if !tag_buffer.is_empty() {
                                    let lng = node.lon();
                                    let lat = node.lat();
                                    let in_bbox = coord_bbox.contains(lng, lat);
                                    process_tagged_node(
                                        node.id(),
                                        [lng, lat],
                                        &tag_buffer,
                                        in_bbox,
                                        capture_rail,
                                        &mut local,
                                    );
                                }
                            }
                            Element::Way(way) => {
                                if !local.has_ways_or_relations {
                                    local.has_ways_or_relations = true;
                                    local.first_way_offset = offset;
                                }
                                tag_buffer.clear();
                                tag_buffer.extend(way.tags());
                                if !tag_buffer.is_empty() {
                                    process_way(
                                        &way,
                                        &tag_buffer,
                                        config,
                                        rail_capture_config.as_ref(),
                                        &mut local,
                                    );
                                }
                            }
                            Element::Relation(relation) => {
                                if !local.has_ways_or_relations {
                                    local.has_ways_or_relations = true;
                                    local.first_way_offset = offset;
                                }
                                process_relation(
                                    &relation,
                                    &mut local.extracted,
                                    &mut local.rail_capture,
                                );
                            }
                        }
                    }
                }
                Ok(local)
            })
            .collect::<MatcherResult<Vec<_>>>()?;

        for item in batch_results {
            if let Some(offset) = item.first_way_offset {
                first_way_offset = Some(first_way_offset.map_or(offset, |current| current.min(offset)));
            }
            extracted.extend(item.extracted);
            if let (Some(destination), Some(source)) = (rail_captured.as_mut(), item.rail_capture) {
                destination.extend(source);
            }
        }
    }

    Ok((extracted, rail_captured, first_way_offset))
}

fn fetch_multipolygon_member_ways(
    path: &Path,
    first_way_offset: Option<u64>,
    extracted: &mut ExtractedOsm,
    rail_captured: Option<&mut ExtractedOsm>,
) -> MatcherResult<()> {
    let mut needed_ways: FastHashSet<i64> = FastHashSet::default();
    collect_needed_multipolygon_ways(extracted, &mut needed_ways);
    if let Some(capture) = rail_captured.as_deref() {
        collect_needed_multipolygon_ways(capture, &mut needed_ways);
    }
    if needed_ways.is_empty() {
        return Ok(());
    }

    struct MultipolygonWayBatch {
        ways: Vec<(i64, Vec<i64>)>,
        relations_only: bool,
    }

    let mut way_reader =
        BlobReader::from_path(path).map_err(|error| MatcherError::osm_pbf(path, error.to_string()))?;
    if let Some(offset) = first_way_offset {
        let _ = way_reader.seek(ByteOffset(offset));
    }

    let mut found_ways: FastHashMap<i64, Vec<i64>> = FastHashMap::default();
    loop {
        let batch = read_blob_batch(&mut way_reader, path)?;
        if batch.is_empty() {
            break;
        }
        let partial: Vec<MultipolygonWayBatch> = batch
            .into_par_iter()
            .map(|(_, blob)| -> MatcherResult<MultipolygonWayBatch> {
                let mut ways = Vec::new();
                let mut saw_relation = false;
                let mut saw_way = false;
                if let BlobDecode::OsmData(block) = blob
                    .decode()
                    .map_err(|error| MatcherError::osm_pbf(path, error.to_string()))?
                {
                    for element in block.elements() {
                        match element {
                            Element::Way(way) => {
                                saw_way = true;
                                if needed_ways.contains(&way.id()) {
                                    ways.push((way.id(), way.refs().collect()));
                                }
                            }
                            Element::Relation(_) => saw_relation = true,
                            _ => {}
                        }
                    }
                }
                Ok(MultipolygonWayBatch {
                    ways,
                    relations_only: saw_relation && !saw_way,
                })
            })
            .collect::<MatcherResult<Vec<_>>>()?;

        let mut all_past_ways = true;
        for item in partial {
            if !item.relations_only {
                all_past_ways = false;
            }
            for (way_id, refs) in item.ways {
                found_ways.insert(way_id, refs);
            }
        }
        if found_ways.len() >= needed_ways.len() || all_past_ways {
            break;
        }
    }

    if let Some(capture) = rail_captured {
        for multipolygon in &capture.multipolygons {
            for &way_id in multipolygon
                .outer_way_ids
                .iter()
                .chain(multipolygon.inner_way_ids.iter())
            {
                if let Some(refs) = found_ways.get(&way_id) {
                    capture.mp_member_ways.insert(way_id, refs.clone());
                }
            }
        }
    }
    extracted.mp_member_ways = found_ways;
    Ok(())
}

fn resolve_needed_node_coords(
    path: &Path,
    coord_bbox: BoundingBox,
    first_way_offset: Option<u64>,
    capture_rail: bool,
    extracted: &mut ExtractedOsm,
    rail_captured: Option<&mut ExtractedOsm>,
) -> MatcherResult<()> {
    let mut needed_nodes: FastHashSet<i64> = FastHashSet::default();
    collect_needed_nodes(extracted, &mut needed_nodes);
    let mut rail_needed_nodes: FastHashSet<i64> = FastHashSet::default();
    if let Some(capture) = rail_captured.as_deref() {
        collect_needed_nodes(capture, &mut rail_needed_nodes);
    }
    if needed_nodes.is_empty() && rail_needed_nodes.is_empty() {
        return Ok(());
    }

    let mut node_reader =
        BlobReader::from_path(path).map_err(|error| MatcherError::osm_pbf(path, error.to_string()))?;
    let mut main_chunks: Vec<Vec<CompactCoord>> = Vec::new();
    let mut rail_chunks: Vec<Vec<CompactCoord>> = Vec::new();

    loop {
        let batch = read_blob_batch(&mut node_reader, path)?;
        if batch.is_empty() {
            break;
        }
        let stop_after_batch = first_way_offset.is_some_and(|way_offset| {
            batch
                .last()
                .and_then(|(offset, _)| *offset)
                .is_some_and(|last_offset| last_offset >= way_offset)
        });

        let chunk_results: Vec<(Vec<CompactCoord>, Vec<CompactCoord>, bool)> = batch
            .into_par_iter()
            .map(
                |(_, blob)| -> MatcherResult<(Vec<CompactCoord>, Vec<CompactCoord>, bool)> {
                    let mut main_coords = Vec::new();
                    let mut rail_coords = Vec::new();
                    let mut saw_nodes = false;
                    let mut saw_ways_or_relations = false;
                    if let BlobDecode::OsmData(block) = blob
                        .decode()
                        .map_err(|error| MatcherError::osm_pbf(path, error.to_string()))?
                    {
                        for element in block.elements() {
                            match element {
                                Element::DenseNode(dense_node) => {
                                    saw_nodes = true;
                                    let id = dense_node.id();
                                    let need_main = needed_nodes.contains(&id);
                                    let need_rail = capture_rail && rail_needed_nodes.contains(&id);
                                    if need_main || need_rail {
                                        let lng = dense_node.lon();
                                        let lat = dense_node.lat();
                                        let coord = CompactCoord::from_wgs84(id, lng, lat);
                                        if need_main && coord_bbox.contains(lng, lat) {
                                            main_coords.push(coord);
                                        }
                                        if need_rail {
                                            rail_coords.push(coord);
                                        }
                                    }
                                }
                                Element::Node(node) => {
                                    saw_nodes = true;
                                    let id = node.id();
                                    let need_main = needed_nodes.contains(&id);
                                    let need_rail = capture_rail && rail_needed_nodes.contains(&id);
                                    if need_main || need_rail {
                                        let lng = node.lon();
                                        let lat = node.lat();
                                        let coord = CompactCoord::from_wgs84(id, lng, lat);
                                        if need_main && coord_bbox.contains(lng, lat) {
                                            main_coords.push(coord);
                                        }
                                        if need_rail {
                                            rail_coords.push(coord);
                                        }
                                    }
                                }
                                Element::Way(_) | Element::Relation(_) => {
                                    saw_ways_or_relations = true;
                                }
                            }
                        }
                    }
                    Ok((main_coords, rail_coords, saw_ways_or_relations && !saw_nodes))
                },
            )
            .collect::<MatcherResult<Vec<_>>>()?;

        let mut all_past_nodes = true;
        for (main_coords, rail_coords, past_nodes) in chunk_results {
            if !past_nodes {
                all_past_nodes = false;
            }
            if !main_coords.is_empty() {
                main_chunks.push(main_coords);
            }
            if !rail_coords.is_empty() {
                rail_chunks.push(rail_coords);
            }
        }
        if stop_after_batch || all_past_nodes {
            break;
        }
    }

    let main_total: usize = main_chunks.iter().map(Vec::len).sum();
    extracted.coords.reserve(main_total);
    for chunk in main_chunks {
        for coord in chunk {
            extracted.coords.insert(coord.id, (coord.lng_e7, coord.lat_e7));
        }
    }

    if let Some(capture) = rail_captured {
        let rail_total: usize = rail_chunks.iter().map(Vec::len).sum();
        capture.coords.reserve(rail_total);
        for chunk in rail_chunks {
            for coord in chunk {
                capture.coords.insert(coord.id, (coord.lng_e7, coord.lat_e7));
            }
        }
    }

    Ok(())
}

/// Resolves a multipolygon's outer and inner way chains into valid polygons, matching inner
/// cutout rings to their containing outer ring.
pub fn resolve_multipolygon_shapes(
    outer_way_ids: &[i64],
    inner_way_ids: &[i64],
    member_ways: &FastHashMap<i64, Vec<i64>>,
    coords_e7: &FastHashMap<i64, (i32, i32)>,
) -> Vec<(ShapeGeom, usize)> {
    let mut local_coords: FastHashMap<i64, [f64; 2]> = FastHashMap::default();
    let collect_ways = |way_ids: &[i64], coords: &mut FastHashMap<i64, [f64; 2]>| -> Vec<Vec<i64>> {
        let mut ways = Vec::with_capacity(way_ids.len());
        for &way_id in way_ids {
            if let Some(nodes) = member_ways.get(&way_id) {
                for &node_id in nodes {
                    if let Some(&(lng_e7, lat_e7)) = coords_e7.get(&node_id) {
                        coords
                            .entry(node_id)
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

    outer_rings.sort_by_key(|ring| std::cmp::Reverse(ring.len()));

    let mut polygons = Vec::with_capacity(outer_rings.len());
    for outer in outer_rings {
        let mut rings = vec![outer];
        let mut hole_count = 0usize;
        for inner in &inner_rings {
            if let Some(&first_point) = inner.first()
                && point_in_ring(first_point, &rings[0])
            {
                rings.push(inner.clone());
                hole_count += 1;
            }
        }
        polygons.push((ShapeGeom::Polygon(rings), hole_count));
    }
    polygons
}
