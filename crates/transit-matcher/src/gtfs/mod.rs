pub mod schedules;

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;

use csv::ByteRecord;
use transit_registry::TransitMode;
use zip::ZipArchive;

use crate::config::hooks::{MutableGtfsStop, RawRouteInfo};
use crate::config::{CrossFeedRules, FeedProfile};
use crate::error::{MatcherError, MatcherResult};
use crate::fast_hash::{FastHashMap, FastHashSet};
use crate::geo::{BBox, is_valid_wgs84};

/// Wraps a reader and strips a leading UTF-8 BOM (`0xEF 0xBB 0xBF`) if present.
pub(crate) struct BomStrippingReader<R: Read> {
    inner: R,
    prefix: [u8; 3],
    prefix_pos: usize,
    prefix_len: usize,
    checked: bool,
}

impl<R: Read> BomStrippingReader<R> {
    pub(crate) fn new(inner: R) -> Self {
        Self {
            inner,
            prefix: [0; 3],
            prefix_pos: 0,
            prefix_len: 0,
            checked: false,
        }
    }
}

impl<R: Read> Read for BomStrippingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.checked {
            self.checked = true;
            let mut read_total = 0;
            while read_total < 3 {
                let n = self.inner.read(&mut self.prefix[read_total..])?;
                if n == 0 {
                    break;
                }
                read_total += n;
            }
            if read_total == 3 && self.prefix == [0xEF, 0xBB, 0xBF] {
                self.prefix_pos = 3;
                self.prefix_len = 3;
            } else {
                self.prefix_pos = 0;
                self.prefix_len = read_total;
            }
        }
        if self.prefix_pos < self.prefix_len {
            let avail = self.prefix_len - self.prefix_pos;
            let to_copy = avail.min(buf.len());
            buf[..to_copy]
                .copy_from_slice(&self.prefix[self.prefix_pos..self.prefix_pos + to_copy]);
            self.prefix_pos += to_copy;
            return Ok(to_copy);
        }
        self.inner.read(buf)
    }
}

/// Finds a GTFS file entry inside a ZIP archive (supporting both root-level and single-subfolder zips).
pub(crate) fn find_zip_entry_name(
    archive: &mut ZipArchive<BufReader<File>>,
    filename: &str,
) -> Option<String> {
    if archive.by_name(filename).is_ok() {
        return Some(filename.to_string());
    }
    let suffix = format!("/{filename}");
    for idx in 0..archive.len() {
        if let Ok(entry) = archive.by_index(idx) {
            let name = entry.name();
            if name.eq_ignore_ascii_case(filename) || name.ends_with(&suffix) {
                return Some(name.to_string());
            }
        }
    }
    None
}

pub(crate) type GtfsCsvReader<'a> =
    csv::Reader<BufReader<BomStrippingReader<zip::read::ZipFile<'a, BufReader<File>>>>>;

pub(crate) fn open_csv_reader<'a>(
    archive: &'a mut ZipArchive<BufReader<File>>,
    entry_name: &str,
    feed: &str,
    zip_path: &Path,
) -> MatcherResult<GtfsCsvReader<'a>> {
    let entry = archive
        .by_name(entry_name)
        .map_err(|err| MatcherError::gtfs(feed, zip_path, entry_name, err.to_string()))?;
    let reader = csv::ReaderBuilder::new()
        .flexible(true)
        .trim(csv::Trim::All)
        .from_reader(BufReader::new(BomStrippingReader::new(entry)));
    Ok(reader)
}

pub(crate) fn header_index_map(headers: &ByteRecord) -> HashMap<String, usize> {
    let mut map = HashMap::with_capacity(headers.len());
    for (idx, field) in headers.iter().enumerate() {
        let name = String::from_utf8_lossy(field)
            .trim()
            .trim_start_matches('\u{feff}')
            .to_ascii_lowercase();
        map.entry(name).or_insert(idx);
    }
    map
}

#[inline]
pub(crate) fn field_bytes(record: &ByteRecord, col: Option<usize>) -> &[u8] {
    col.and_then(|idx| record.get(idx)).unwrap_or(b"")
}

#[inline]
pub(crate) fn field_str(record: &ByteRecord, col: Option<usize>) -> String {
    String::from_utf8_lossy(field_bytes(record, col))
        .trim()
        .to_string()
}

#[inline]
pub(crate) fn parse_u32_bytes(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() {
        return None;
    }
    let mut acc: u32 = 0;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        acc = acc.checked_mul(10)?.checked_add((b - b'0') as u32)?;
    }
    Some(acc)
}

#[inline]
pub(crate) fn parse_f64_bytes(bytes: &[u8]) -> Option<f64> {
    std::str::from_utf8(bytes).ok()?.trim().parse::<f64>().ok()
}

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
    pub bbox: BBox,
    pub stats: GtfsLoadStats,
}

#[derive(Debug, Clone)]
struct RawStop {
    stop_id: String,
    stop_name: String,
    stop_code: String,
    platform_code: String,
    parent_station: String,
    point: [f64; 2],
}

#[derive(Debug, Clone)]
struct ActiveRoute {
    route_id: String,
    agency_id: String,
    short_name: String,
    long_name: String,
    mode: TransitMode,
}

#[derive(Debug, Clone)]
struct PatternAccum {
    route_idx: u32,
    shape_id: String,
    headsign: String,
    best_trip_id: String,
    best_trip_stops: Vec<(u32, u32)>,
    union_stops: FastHashMap<u32, u32>,
    had_interleaved: bool,
}

/// Filters geographic outliers using Tukey's IQR fence (with a generous minimum band so city
/// feeds keep nearby suburbs and nationwide feeds keep border stations while rejecting swapped
/// lat/lon or `(1, 1)` corrupt stops).
pub fn compute_outlier_filtered_bbox(points: &[[f64; 2]]) -> (BBox, usize) {
    let valid: Vec<[f64; 2]> = points
        .iter()
        .copied()
        .filter(|pt| is_valid_wgs84(pt[0], pt[1]))
        .collect();
    if valid.is_empty() {
        return (BBox::empty(), 0);
    }
    if valid.len() < 5 {
        let mut bbox = BBox::empty();
        for pt in valid {
            bbox.include(pt);
        }
        return (bbox, 0);
    }

    let mut lngs: Vec<f64> = valid.iter().map(|pt| pt[0]).collect();
    let mut lats: Vec<f64> = valid.iter().map(|pt| pt[1]).collect();
    lngs.sort_unstable_by(f64::total_cmp);
    lats.sort_unstable_by(f64::total_cmp);

    let q1_idx = lngs.len() / 4;
    let q3_idx = (lngs.len() * 3) / 4;
    let (lng_q1, lng_q3) = (lngs[q1_idx], lngs[q3_idx]);
    let (lat_q1, lat_q3) = (lats[q1_idx], lats[q3_idx]);

    let lng_margin = ((lng_q3 - lng_q1) * 6.0).max(2.5);
    let lat_margin = ((lat_q3 - lat_q1) * 6.0).max(2.5);
    let (min_ok_lng, max_ok_lng) = (lng_q1 - lng_margin, lng_q3 + lng_margin);
    let (min_ok_lat, max_ok_lat) = (lat_q1 - lat_margin, lat_q3 + lat_margin);

    let mut bbox = BBox::empty();
    let mut excluded = 0usize;
    for pt in valid {
        if pt[0] >= min_ok_lng && pt[0] <= max_ok_lng && pt[1] >= min_ok_lat && pt[1] <= max_ok_lat
        {
            bbox.include(pt);
        } else {
            excluded += 1;
        }
    }
    (bbox, excluded)
}

/// Classifies a GTFS route's mode and checks `CrossFeedRules` suppression & `FeedOverrides` ignore
/// following the strict precedence order:
/// `FeedOverrides::override_route_modes` -> `FeedHooks::classify_route_mode` -> `MatchConfig::gtfs_route_mode`,
/// followed by `CrossFeedRules::is_route_suppressed` and `FeedOverrides::is_route_ignored`.
pub(crate) enum RouteDecision {
    Keep(TransitMode),
    Suppressed,
    Ignored,
    UnsupportedMode,
}

pub(crate) fn evaluate_route(
    profile: &FeedProfile,
    raw: &RawRouteInfo<'_>,
    cross_feed: &CrossFeedRules,
    active_feeds: &HashSet<String>,
) -> RouteDecision {
    let default_mode = profile.config.gtfs_route_mode(raw.route_type);
    let mode = profile
        .overrides
        .route_mode_override(raw.route_id, raw.route_short_name, raw.agency_id, default_mode)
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
        Some(m) => RouteDecision::Keep(m),
        None => RouteDecision::UnsupportedMode,
    }
}

/// Loads a GTFS `.zip` archive applying `profile` (`MatchConfig`, `NamePolicy`, `FeedOverrides`,
/// `FeedHooks`) and `CrossFeedRules`.
pub fn load_gtfs(
    zip_path: &Path,
    profile: &FeedProfile,
    cross_feed: &CrossFeedRules,
    active_feeds: &HashSet<String>,
) -> MatcherResult<GtfsData> {
    let file = File::open(zip_path).map_err(|err| MatcherError::io(zip_path, err))?;
    let mut archive = ZipArchive::new(BufReader::new(file))
        .map_err(|err| MatcherError::gtfs(&profile.id, zip_path, "<zip>", err.to_string()))?;

    let mut stats = GtfsLoadStats::default();

    // 1. Read stops.txt
    let stops_entry = find_zip_entry_name(&mut archive, "stops.txt")
        .ok_or_else(|| MatcherError::gtfs(&profile.id, zip_path, "stops.txt", "missing file"))?;
    let mut raw_stops: Vec<RawStop> = Vec::new();
    let mut stop_id_to_idx: FastHashMap<Box<[u8]>, u32> = FastHashMap::default();
    {
        let mut reader = open_csv_reader(&mut archive, &stops_entry, &profile.id, zip_path)?;
        let headers = reader
            .byte_headers()
            .map_err(|err| MatcherError::gtfs(&profile.id, zip_path, "stops.txt", err.to_string()))?
            .clone();
        let cols = header_index_map(&headers);
        let col_id = cols.get("stop_id").copied();
        let col_name = cols.get("stop_name").copied();
        let col_code = cols.get("stop_code").copied();
        let col_platform = cols.get("platform_code").copied();
        let col_lat = cols.get("stop_lat").copied();
        let col_lon = cols.get("stop_lon").copied();
        let col_parent = cols.get("parent_station").copied();

        let mut rec = ByteRecord::new();
        while reader
            .read_byte_record(&mut rec)
            .map_err(|err| MatcherError::gtfs(&profile.id, zip_path, "stops.txt", err.to_string()))?
        {
            let id_bytes = field_bytes(&rec, col_id);
            if id_bytes.is_empty() {
                stats.malformed_stop_rows += 1;
                continue;
            }
            let lat = parse_f64_bytes(field_bytes(&rec, col_lat));
            let lon = parse_f64_bytes(field_bytes(&rec, col_lon));
            let (Some(lat), Some(lon)) = (lat, lon) else {
                stats.malformed_stop_rows += 1;
                continue;
            };
            if !is_valid_wgs84(lon, lat) {
                stats.malformed_stop_rows += 1;
                continue;
            }
            let stop_id = String::from_utf8_lossy(id_bytes).trim().to_string();
            let idx = raw_stops.len() as u32;
            stop_id_to_idx.insert(stop_id.as_bytes().to_vec().into_boxed_slice(), idx);
            raw_stops.push(RawStop {
                stop_id,
                stop_name: field_str(&rec, col_name),
                stop_code: field_str(&rec, col_code),
                platform_code: field_str(&rec, col_platform),
                parent_station: field_str(&rec, col_parent),
                point: [lon, lat],
            });
        }
    }

    // 2. Read routes.txt
    let routes_entry = find_zip_entry_name(&mut archive, "routes.txt")
        .ok_or_else(|| MatcherError::gtfs(&profile.id, zip_path, "routes.txt", "missing file"))?;
    let mut active_routes: Vec<ActiveRoute> = Vec::new();
    let mut route_id_to_idx: FastHashMap<Box<[u8]>, u32> = FastHashMap::default();
    {
        let mut reader = open_csv_reader(&mut archive, &routes_entry, &profile.id, zip_path)?;
        let headers = reader
            .byte_headers()
            .map_err(|err| {
                MatcherError::gtfs(&profile.id, zip_path, "routes.txt", err.to_string())
            })?
            .clone();
        let cols = header_index_map(&headers);
        let col_id = cols.get("route_id").copied();
        let col_agency = cols.get("agency_id").copied();
        let col_short = cols.get("route_short_name").copied();
        let col_long = cols.get("route_long_name").copied();
        let col_type = cols.get("route_type").copied();

        let mut rec = ByteRecord::new();
        while reader.read_byte_record(&mut rec).map_err(|err| {
            MatcherError::gtfs(&profile.id, zip_path, "routes.txt", err.to_string())
        })? {
            let route_id = field_str(&rec, col_id);
            if route_id.is_empty() {
                continue;
            }
            let agency_id = field_str(&rec, col_agency);
            let short_name = field_str(&rec, col_short);
            let long_name = field_str(&rec, col_long);
            let route_type: i32 = std::str::from_utf8(field_bytes(&rec, col_type))
                .ok()
                .and_then(|s| s.trim().parse().ok())
                .unwrap_or(-1);

            let raw_info = RawRouteInfo {
                route_id: &route_id,
                agency_id: &agency_id,
                route_short_name: &short_name,
                route_long_name: &long_name,
                route_type,
            };
            match evaluate_route(profile, &raw_info, cross_feed, active_feeds) {
                RouteDecision::Keep(mode) => {
                    let idx = active_routes.len() as u32;
                    route_id_to_idx.insert(route_id.as_bytes().to_vec().into_boxed_slice(), idx);
                    active_routes.push(ActiveRoute {
                        route_id,
                        agency_id,
                        short_name,
                        long_name,
                        mode,
                    });
                    stats.routes_loaded += 1;
                }
                RouteDecision::Suppressed => stats.routes_suppressed += 1,
                RouteDecision::Ignored => stats.routes_ignored += 1,
                RouteDecision::UnsupportedMode => {}
            }
        }
    }

    // 3. Read trips.txt -> map each trip to a pattern (route_idx, shape_id or direction_id fallback)
    let trips_entry = find_zip_entry_name(&mut archive, "trips.txt")
        .ok_or_else(|| MatcherError::gtfs(&profile.id, zip_path, "trips.txt", "missing file"))?;
    let mut patterns_acc: Vec<PatternAccum> = Vec::new();
    let mut pattern_key_to_idx: FastHashMap<(u32, String), u32> = FastHashMap::default();
    let mut trip_id_to_idx: FastHashMap<Box<[u8]>, u32> = FastHashMap::default();
    let mut trip_to_pattern: Vec<u32> = Vec::new();
    let mut trip_ids: Vec<String> = Vec::new();
    let mut needed_shapes: FastHashMap<Box<[u8]>, u32> = FastHashMap::default();
    {
        let mut reader = open_csv_reader(&mut archive, &trips_entry, &profile.id, zip_path)?;
        let headers = reader
            .byte_headers()
            .map_err(|err| MatcherError::gtfs(&profile.id, zip_path, "trips.txt", err.to_string()))?
            .clone();
        let cols = header_index_map(&headers);
        let col_trip = cols.get("trip_id").copied();
        let col_route = cols.get("route_id").copied();
        let col_shape = cols.get("shape_id").copied();
        let col_headsign = cols.get("trip_headsign").copied();
        let col_dir = cols.get("direction_id").copied();

        let mut rec = ByteRecord::new();
        while reader
            .read_byte_record(&mut rec)
            .map_err(|err| MatcherError::gtfs(&profile.id, zip_path, "trips.txt", err.to_string()))?
        {
            let route_bytes = field_bytes(&rec, col_route);
            let Some(&route_idx) = route_id_to_idx.get(route_bytes) else {
                continue;
            };
            let trip_bytes = field_bytes(&rec, col_trip);
            if trip_bytes.is_empty() {
                continue;
            }
            let shape_id = field_str(&rec, col_shape);
            let headsign = field_str(&rec, col_headsign);
            let dir_id = field_str(&rec, col_dir);
            let pattern_key_str = if !shape_id.is_empty() {
                shape_id.clone()
            } else {
                format!("__noshape_dir_{dir_id}")
            };

            let pat_idx = *pattern_key_to_idx
                .entry((route_idx, pattern_key_str))
                .or_insert_with(|| {
                    let idx = patterns_acc.len() as u32;
                    if !shape_id.is_empty() {
                        let next_shape_idx = needed_shapes.len() as u32;
                        needed_shapes
                            .entry(shape_id.as_bytes().to_vec().into_boxed_slice())
                            .or_insert(next_shape_idx);
                    }
                    patterns_acc.push(PatternAccum {
                        route_idx,
                        shape_id: shape_id.clone(),
                        headsign: headsign.clone(),
                        best_trip_id: String::new(),
                        best_trip_stops: Vec::new(),
                        union_stops: FastHashMap::default(),
                        had_interleaved: false,
                    });
                    idx
                });

            if patterns_acc[pat_idx as usize].headsign.is_empty() && !headsign.is_empty() {
                patterns_acc[pat_idx as usize].headsign = headsign;
            }

            let trip_idx = trip_to_pattern.len() as u32;
            let trip_id = String::from_utf8_lossy(trip_bytes).trim().to_string();
            trip_id_to_idx.insert(trip_id.as_bytes().to_vec().into_boxed_slice(), trip_idx);
            trip_to_pattern.push(pat_idx);
            trip_ids.push(trip_id);
        }
    }

    // 4. Read stop_times.txt with zero-alloc ByteRecord streaming.
    //    Collects the UNION of stops across ALL trips per pattern (never drops variant/short-turn stops)
    //    while keeping the longest trip's ordered stop sequence as the canonical sequence backbone.
    let stop_times_entry = find_zip_entry_name(&mut archive, "stop_times.txt").ok_or_else(|| {
        MatcherError::gtfs(&profile.id, zip_path, "stop_times.txt", "missing file")
    })?;
    {
        let mut reader = open_csv_reader(&mut archive, &stop_times_entry, &profile.id, zip_path)?;
        let headers = reader
            .byte_headers()
            .map_err(|err| {
                MatcherError::gtfs(&profile.id, zip_path, "stop_times.txt", err.to_string())
            })?
            .clone();
        let cols = header_index_map(&headers);
        let col_trip = cols.get("trip_id").copied();
        let col_stop = cols.get("stop_id").copied();
        let col_seq = cols.get("stop_sequence").copied();

        let mut seen_flushed = vec![false; trip_to_pattern.len()];
        let mut cur_trip: Option<u32> = None;
        let mut cur_buf: Vec<(u32, u32)> = Vec::new();

        let flush_run = |trip_idx: u32,
                         buf: &mut Vec<(u32, u32)>,
                         seen_flushed: &mut [bool],
                         patterns: &mut [PatternAccum],
                         trip_to_pat: &[u32],
                         trip_ids: &[String]| {
            if buf.is_empty() {
                return;
            }
            let pat_idx = trip_to_pat[trip_idx as usize] as usize;
            let pat = &mut patterns[pat_idx];
            if seen_flushed[trip_idx as usize] {
                // Non-contiguous rows for the same trip_id: fall back to exact sequence-sorted
                // `union_stops` for this pattern so no trip fragment is ever dropped or misordered.
                pat.had_interleaved = true;
                buf.clear();
                return;
            }
            seen_flushed[trip_idx as usize] = true;
            let candidate_len = buf.len();
            let best_len = pat.best_trip_stops.len();
            if candidate_len > best_len
                || (candidate_len == best_len
                    && (pat.best_trip_id.is_empty() || trip_ids[trip_idx as usize] < pat.best_trip_id))
            {
                pat.best_trip_stops.clear();
                pat.best_trip_stops.append(buf);
                pat.best_trip_id = trip_ids[trip_idx as usize].clone();
            } else {
                buf.clear();
            }
        };

        let mut rec = ByteRecord::new();
        while reader.read_byte_record(&mut rec).map_err(|err| {
            MatcherError::gtfs(&profile.id, zip_path, "stop_times.txt", err.to_string())
        })? {
            let trip_bytes = field_bytes(&rec, col_trip);
            let Some(&trip_idx) = trip_id_to_idx.get(trip_bytes) else {
                continue;
            };
            let stop_bytes = field_bytes(&rec, col_stop);
            let Some(&stop_idx) = stop_id_to_idx.get(stop_bytes) else {
                stats.malformed_stop_time_rows += 1;
                continue;
            };
            let seq = parse_u32_bytes(field_bytes(&rec, col_seq)).unwrap_or(u32::MAX);

            let pat_idx = trip_to_pattern[trip_idx as usize] as usize;
            patterns_acc[pat_idx]
                .union_stops
                .entry(stop_idx)
                .and_modify(|min_seq| *min_seq = (*min_seq).min(seq))
                .or_insert(seq);

            if cur_trip != Some(trip_idx) {
                if let Some(prev) = cur_trip {
                    flush_run(
                        prev,
                        &mut cur_buf,
                        &mut seen_flushed,
                        &mut patterns_acc,
                        &trip_to_pattern,
                        &trip_ids,
                    );
                }
                cur_trip = Some(trip_idx);
            }
            cur_buf.push((seq, stop_idx));
        }

        if let Some(prev) = cur_trip {
            flush_run(
                prev,
                &mut cur_buf,
                &mut seen_flushed,
                &mut patterns_acc,
                &trip_to_pattern,
                &trip_ids,
            );
        }
    }

    // 5. Read shapes.txt (optional in GTFS) for referenced shapes only (zero String alloc per row).
    let mut shapes_vec: Vec<Vec<(u32, [f64; 2])>> = vec![Vec::new(); needed_shapes.len()];
    if !needed_shapes.is_empty()
        && let Some(shapes_entry) = find_zip_entry_name(&mut archive, "shapes.txt")
    {
        let mut reader = open_csv_reader(&mut archive, &shapes_entry, &profile.id, zip_path)?;
        let headers = reader
            .byte_headers()
            .map_err(|err| {
                MatcherError::gtfs(&profile.id, zip_path, "shapes.txt", err.to_string())
            })?
            .clone();
        let cols = header_index_map(&headers);
        let col_shape = cols.get("shape_id").copied();
        let col_lat = cols.get("shape_pt_lat").copied();
        let col_lon = cols.get("shape_pt_lon").copied();
        let col_seq = cols.get("shape_pt_sequence").copied();

        let mut rec = ByteRecord::new();
        while reader.read_byte_record(&mut rec).map_err(|err| {
            MatcherError::gtfs(&profile.id, zip_path, "shapes.txt", err.to_string())
        })? {
            let shape_bytes = field_bytes(&rec, col_shape);
            let Some(&shape_idx) = needed_shapes.get(shape_bytes) else {
                continue;
            };
            let lat = parse_f64_bytes(field_bytes(&rec, col_lat));
            let lon = parse_f64_bytes(field_bytes(&rec, col_lon));
            let (Some(lat), Some(lon)) = (lat, lon) else {
                stats.malformed_shape_rows += 1;
                continue;
            };
            if !is_valid_wgs84(lon, lat) {
                stats.malformed_shape_rows += 1;
                continue;
            }
            let seq = parse_u32_bytes(field_bytes(&rec, col_seq)).unwrap_or(0);
            shapes_vec[shape_idx as usize].push((seq, [lon, lat]));
        }
        for pts in &mut shapes_vec {
            pts.sort_unstable_by_key(|(seq, _)| *seq);
        }
    }

    // 6. Materialize unique `(stop_idx, mode)` entries, applying FeedOverrides & FeedHooks.
    let mut stop_modes_seen: FastHashSet<(u32, TransitMode)> = FastHashSet::default();
    let mut stops: Vec<GtfsStopEntry> = Vec::new();
    let mut ignored_stop_keys: FastHashSet<(u32, TransitMode)> = FastHashSet::default();
    let mut resolved_stop_points: FastHashMap<(u32, TransitMode), [f64; 2]> = FastHashMap::default();

    for pat in &patterns_acc {
        let mode = active_routes[pat.route_idx as usize].mode;
        for &stop_idx in pat.union_stops.keys() {
            if !stop_modes_seen.insert((stop_idx, mode)) {
                continue;
            }
            let raw = &raw_stops[stop_idx as usize];
            let mut stop_name = raw.stop_name.clone();
            let mut stop_code = raw.stop_code.clone();
            let mut platform_code = raw.platform_code.clone();
            let mut parent_station = raw.parent_station.clone();
            let mut stop_lon = raw.point[0];
            let mut stop_lat = raw.point[1];

            let initial_code = if !stop_code.is_empty() {
                Some(stop_code.as_str())
            } else if !platform_code.is_empty() {
                Some(platform_code.as_str())
            } else {
                None
            };

            if profile.overrides.is_stop_ignored(
                &raw.stop_id,
                &raw.stop_name,
                initial_code,
                mode,
                raw.point,
            ) {
                ignored_stop_keys.insert((stop_idx, mode));
                continue;
            }

            if let Some(new_pt) = profile.overrides.stop_coords_override(
                &raw.stop_id,
                &raw.stop_name,
                initial_code,
                mode,
                raw.point,
            ) {
                stop_lon = new_pt[0];
                stop_lat = new_pt[1];
            }
            if let Some(new_name) = profile.overrides.stop_name_override(
                &raw.stop_id,
                &raw.stop_name,
                initial_code,
                mode,
                raw.point,
            ) {
                stop_name = new_name.to_string();
            }
            if let Some(new_code) = profile.overrides.stop_code_override(
                &raw.stop_id,
                &raw.stop_name,
                initial_code,
                mode,
                raw.point,
            ) {
                stop_code = new_code.to_string();
            }

            let mut mutable = MutableGtfsStop {
                stop_id: &raw.stop_id,
                stop_name: &mut stop_name,
                stop_code: &mut stop_code,
                platform_code: &mut platform_code,
                parent_station: &mut parent_station,
                stop_lat: &mut stop_lat,
                stop_lon: &mut stop_lon,
            };
            if !profile.hooks.adjust_gtfs_stop(&mut mutable, mode) {
                ignored_stop_keys.insert((stop_idx, mode));
                continue;
            }
            if !is_valid_wgs84(stop_lon, stop_lat) {
                stats.malformed_stop_rows += 1;
                ignored_stop_keys.insert((stop_idx, mode));
                continue;
            }

            resolved_stop_points.insert((stop_idx, mode), [stop_lon, stop_lat]);
            let (clean_name, clean_code) = profile.names.clean_stop_name_and_code(
                &stop_name,
                &stop_code,
                &platform_code,
                &profile.config.stop_names,
            );
            stops.push(GtfsStopEntry {
                stop_id: raw.stop_id.clone(),
                raw_name: stop_name,
                clean_name,
                clean_code,
                parent_station: (!parent_station.is_empty()).then_some(parent_station),
                point: [stop_lon, stop_lat],
                mode,
            });
        }
    }
    // Sort stops deterministically for reproducible processing.
    stops.sort_unstable_by(|a, b| a.stop_id.cmp(&b.stop_id).then_with(|| a.mode.cmp(&b.mode)));
    stats.stops_loaded = stops.len();

    // 7. Materialize route patterns with full union of stops + shape fallback/hooks.
    let mut patterns: Vec<GtfsRoutePattern> = Vec::with_capacity(patterns_acc.len());
    for mut pat in patterns_acc {
        if pat.union_stops.is_empty() {
            continue;
        }
        let route = &active_routes[pat.route_idx as usize];
        let mut ordered_indices: Vec<u32> = Vec::with_capacity(pat.union_stops.len());
        let mut included: FastHashSet<u32> = FastHashSet::default();

        if !pat.had_interleaved {
            pat.best_trip_stops.sort_unstable_by_key(|(seq, _)| *seq);
            for &(_, stop_idx) in &pat.best_trip_stops {
                if !ignored_stop_keys.contains(&(stop_idx, route.mode)) && included.insert(stop_idx)
                {
                    ordered_indices.push(stop_idx);
                }
            }
        }
        // Append any extra stops observed on other trips (or all stops when trips were interleaved).
        let mut extras: Vec<(u32, u32)> = pat
            .union_stops
            .iter()
            .filter(|&(&stop_idx, _)| {
                !included.contains(&stop_idx)
                    && !ignored_stop_keys.contains(&(stop_idx, route.mode))
            })
            .map(|(&stop_idx, &min_seq)| (min_seq, stop_idx))
            .collect();
        extras.sort_unstable_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| raw_stops[a.1 as usize].stop_id.cmp(&raw_stops[b.1 as usize].stop_id))
        });
        for (_, stop_idx) in extras {
            ordered_indices.push(stop_idx);
        }

        if ordered_indices.is_empty() {
            continue;
        }

        let ignore_shape = profile.overrides.is_shape_ignored(
            &route.route_id,
            &route.short_name,
            &route.agency_id,
            &pat.shape_id,
            Some(route.mode),
        );
        let force_raw_gtfs_shape = profile.overrides.uses_raw_gtfs_shape(
            &route.route_id,
            &route.short_name,
            &route.agency_id,
            &pat.shape_id,
            Some(route.mode),
        );

        let mut points: Vec<[f64; 2]> = if !ignore_shape
            && !pat.shape_id.is_empty()
            && let Some(&shape_idx) = needed_shapes.get(pat.shape_id.as_bytes())
            && shapes_vec[shape_idx as usize].len() >= 2
        {
            shapes_vec[shape_idx as usize]
                .iter()
                .map(|&(_, pt)| pt)
                .collect()
        } else {
            ordered_indices
                .iter()
                .map(|&idx| {
                    resolved_stop_points
                        .get(&(idx, route.mode))
                        .copied()
                        .unwrap_or(raw_stops[idx as usize].point)
                })
                .collect()
        };

        if let Some(adjusted) = profile.hooks.adjust_route_shape(
            &route.route_id,
            &route.short_name,
            route.mode,
            &points,
        ) {
            points = adjusted;
        }

        if points.len() < 2 {
            continue;
        }

        let ordered_stop_ids: Vec<String> = ordered_indices
            .into_iter()
            .map(|idx| raw_stops[idx as usize].stop_id.clone())
            .collect();

        patterns.push(GtfsRoutePattern {
            route_id: route.route_id.clone(),
            agency_id: route.agency_id.clone(),
            route_short_name: route.short_name.clone(),
            route_long_name: route.long_name.clone(),
            headsign: pat.headsign,
            shape_id: pat.shape_id,
            mode: route.mode,
            points,
            ordered_stop_ids,
            force_raw_gtfs_shape,
        });
    }
    patterns.sort_unstable_by(|a, b| {
        a.route_id
            .cmp(&b.route_id)
            .then_with(|| a.shape_id.cmp(&b.shape_id))
    });
    stats.patterns_loaded = patterns.len();

    // 8. Compute outlier-filtered BBox over stops, expanded by `config.bbox_margin_deg`.
    let stop_points: Vec<[f64; 2]> = stops.iter().map(|s| s.point).collect();
    let (mut bbox, excluded) = compute_outlier_filtered_bbox(&stop_points);
    stats.outlier_stops_excluded_from_bbox = excluded;
    if !bbox.is_valid() {
        let shape_pts: Vec<[f64; 2]> = patterns.iter().flat_map(|p| p.points.iter().copied()).collect();
        let (shape_bbox, _) = compute_outlier_filtered_bbox(&shape_pts);
        bbox = shape_bbox;
    }
    bbox = bbox.expand(profile.config.bbox_margin_deg);

    Ok(GtfsData {
        feed_id: profile.id.clone(),
        patterns,
        stops,
        bbox,
        stats,
    })
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    use super::*;
    use crate::config::RouteSelector;

    fn write_test_gtfs_zip(files: &[(&str, &[u8])]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "transit_matcher_gtfs_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let zip_path = dir.join("feed.zip");
        let file = File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        for (name, content) in files {
            zip.start_file(*name, opts).unwrap();
            zip.write_all(content).unwrap();
        }
        zip.finish().unwrap();
        zip_path
    }

    #[test]
    fn loads_bom_csv_collects_multi_trip_union_and_filters_bbox_outliers() {
        let stops_with_bom = concat!(
            "\u{feff}stop_id,stop_name,stop_code,platform_code,stop_lat,stop_lon,parent_station,location_type\n",
            "P1,Main Station,,,52.2300,21.0100,,1\n",
            "S1,Stop A 01,,,52.2301,21.0101,P1,0\n",
            "S2,Stop B 02,,,52.2350,21.0150,,0\n",
            "S3,Stop C 03,,,52.2400,21.0200,,0\n",
            "S4,Variant Only Stop,,,52.2450,21.0250,,0\n",
            "S5,Stop D 05,,,52.2500,21.0300,,0\n",
            "S6,Stop E 06,,,52.2550,21.0350,,0\n",
            "BAD_ZERO,Null Island,,,0.0,0.0,,0\n",
            "OUTLIER,Swapped LatLon,,,21.0100,52.2300,,0\n"
        );
        let routes = concat!(
            "route_id,agency_id,route_short_name,route_long_name,route_type\n",
            "R1,AG1,17,North Line,0\n",
            "R_SUP,AG_DUP,S1,Duplicate SKM,2\n"
        );
        let trips = concat!(
            "route_id,service_id,trip_id,trip_headsign,shape_id\n",
            "R1,WKD,T1,North,SH1\n",
            "R1,WKD,T2,North Variant,SH1\n",
            "R_SUP,WKD,T_SUP,Airport,SH1\n"
        );
        // T1 visits S1, S2, S3, S5, S6; T2 shares SH1 and visits S4 (variant stop!) + OUTLIER.
        let stop_times = concat!(
            "trip_id,arrival_time,departure_time,stop_id,stop_sequence\n",
            "T1,08:00:00,08:00:00,S1,1\n",
            "T1,08:02:00,08:02:00,S2,2\n",
            "T1,08:04:00,08:04:00,S3,3\n",
            "T1,08:06:00,08:06:00,S5,4\n",
            "T1,08:08:00,08:08:00,S6,5\n",
            "T2,09:00:00,09:00:00,S1,1\n",
            "T2,09:05:00,09:05:00,S4,3\n",
            "T2,09:09:00,09:09:00,OUTLIER,6\n",
            "T_SUP,08:00:00,08:00:00,S1,1\n"
        );
        let shapes = concat!(
            "shape_id,shape_pt_lat,shape_pt_lon,shape_pt_sequence\n",
            "SH1,52.2301,21.0101,1\n",
            "SH1,52.2550,21.0350,2\n"
        );

        let zip_path = write_test_gtfs_zip(&[
            ("stops.txt", stops_with_bom.as_bytes()),
            ("routes.txt", routes.as_bytes()),
            ("trips.txt", trips.as_bytes()),
            ("stop_times.txt", stop_times.as_bytes()),
            ("shapes.txt", shapes.as_bytes()),
        ]);

        let profile = FeedProfile::new("test_feed");
        let cross_feed = CrossFeedRules::new().suppress_agency_when_feed_present(
            "test_feed",
            "AG_DUP",
            "preferred_feed",
        );
        let active: HashSet<String> = ["test_feed".into(), "preferred_feed".into()]
            .into_iter()
            .collect();

        let data = load_gtfs(&zip_path, &profile, &cross_feed, &active).expect("load_gtfs");
        assert_eq!(data.stats.routes_loaded, 1);
        assert_eq!(data.stats.routes_suppressed, 1);
        assert_eq!(data.stats.malformed_stop_rows, 1); // BAD_ZERO
        assert_eq!(data.stats.outlier_stops_excluded_from_bbox, 1); // OUTLIER
        assert_eq!(data.patterns.len(), 1);
        // S4 from shorter trip T2 MUST be present in the pattern's union of stops!
        assert!(data.patterns[0].ordered_stop_ids.contains(&"S4".to_string()));
        assert!(data.stops.iter().any(|s| s.stop_id == "S4"));
        // S1 retains parent_station "P1" and cleaned name/code
        let s1 = data.stops.iter().find(|s| s.stop_id == "S1").unwrap();
        assert_eq!(s1.parent_station.as_deref(), Some("P1"));
        assert_eq!(s1.clean_name, "Stop A");
        assert_eq!(s1.clean_code.as_deref(), Some("01"));
        // Outlier (52.23, 21.01) must NOT inflate Warsaw BBox!
        assert!(data.bbox.max_lng < 22.0);
        assert!(data.bbox.min_lat > 51.0);

        // Verify override_route_mode precedence (including ShortNameAndMode!)
        let mut overridden = FeedProfile::new("test_feed");
        overridden.overrides.override_route_mode(
            RouteSelector::short_name_mode("17", TransitMode::Tram),
            TransitMode::Ferry,
        );
        let data2 = load_gtfs(&zip_path, &overridden, &CrossFeedRules::new(), &active).unwrap();
        let r1 = data2.patterns.iter().find(|p| p.route_id == "R1").unwrap();
        assert_eq!(r1.mode, TransitMode::Ferry);
        assert!(!r1.force_raw_gtfs_shape);
        assert!(overridden.config.modes.get(r1.mode).allow_raw_gtfs_shape_fallback);

        let _ = std::fs::remove_dir_all(zip_path.parent().unwrap());
    }
}
