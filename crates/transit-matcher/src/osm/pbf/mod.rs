mod extract;
mod raw_types;
mod reader;

pub use raw_types::{CompactCoord, RailCapture};
pub(crate) use raw_types::{ExtractedOsm, MultipolygonKind};
#[cfg(test)]
pub(crate) use raw_types::{RawPlatformWay, RawStationNode, RawTrackWay};
pub use reader::resolve_multipolygon_shapes;
pub(crate) use reader::read_single_pbf;

#[cfg(test)]
mod tests {
    use crate::config::MatchConfig;
    use crate::fast_hash::FastHashMap;
    use crate::geo::{BoundingBox, point_to_shape_distance_meters};

    use super::*;

    #[test]
    fn compact_coord_roundtrips_within_2cm() {
        let point = [24.9412345, 60.1712345];
        let compact = CompactCoord::from_wgs84(42, point[0], point[1]);
        assert_eq!(std::mem::size_of::<CompactCoord>(), 16);
        let decoded = CompactCoord::to_wgs84(compact.lng_e7, compact.lat_e7);
        assert!((decoded[0] - point[0]).abs() < 1e-7);
        assert!((decoded[1] - point[1]).abs() < 1e-7);
    }

    #[test]
    fn resolves_multi_outer_ring_multipolygon_with_inner_hole() {
        let mut coords = FastHashMap::default();
        let insert_point = |map: &mut FastHashMap<i64, (i32, i32)>, id: i64, lng: f64, lat: f64| {
            let coord = CompactCoord::from_wgs84(id, lng, lat);
            map.insert(id, (coord.lng_e7, coord.lat_e7));
        };
        insert_point(&mut coords, 1, 21.000, 52.000);
        insert_point(&mut coords, 2, 21.010, 52.000);
        insert_point(&mut coords, 3, 21.010, 52.010);
        insert_point(&mut coords, 4, 21.000, 52.010);
        insert_point(&mut coords, 5, 21.003, 52.003);
        insert_point(&mut coords, 6, 21.007, 52.003);
        insert_point(&mut coords, 7, 21.007, 52.007);
        insert_point(&mut coords, 8, 21.003, 52.007);
        insert_point(&mut coords, 9, 21.020, 52.000);
        insert_point(&mut coords, 10, 21.025, 52.000);
        insert_point(&mut coords, 11, 21.025, 52.005);
        insert_point(&mut coords, 12, 21.020, 52.005);

        let mut member_ways = FastHashMap::default();
        member_ways.insert(101, vec![1, 2, 3]);
        member_ways.insert(102, vec![3, 4, 1]);
        member_ways.insert(103, vec![9, 10, 11, 12, 9]);
        member_ways.insert(201, vec![5, 6, 7, 8, 5]);

        let shapes = resolve_multipolygon_shapes(&[101, 102, 103], &[201], &member_ways, &coords);
        assert_eq!(shapes.len(), 2, "both outer islands must be preserved");

        let with_hole = shapes.iter().find(|(_, holes)| *holes == 1).unwrap();
        let island_b = shapes.iter().find(|(_, holes)| *holes == 0).unwrap();
        assert_eq!(point_to_shape_distance_meters([21.001, 52.001], &with_hole.0), 0.0);
        assert!(point_to_shape_distance_meters([21.005, 52.005], &with_hole.0) > 50.0);
        assert_eq!(point_to_shape_distance_meters([21.022, 52.002], &island_b.0), 0.0);
    }

    #[test]
    fn corrupt_pbf_propagates_error() {
        let directory = std::env::temp_dir().join(format!("corrupt_pbf_test_{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let bad_file = directory.join("bad.osm.pbf");
        std::fs::write(&bad_file, b"not a valid osm pbf file at all").unwrap();
        let result = read_single_pbf(
            &bad_file,
            BoundingBox {
                min_lng: 20.0,
                min_lat: 51.0,
                max_lng: 22.0,
                max_lat: 53.0,
            },
            &MatchConfig::default(),
            false,
        );
        assert!(result.is_err(), "corrupt PBF must propagate MatcherError::OsmPbf");
        let _ = std::fs::remove_dir_all(&directory);
    }
}
