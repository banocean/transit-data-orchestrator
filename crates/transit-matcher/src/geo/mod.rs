pub mod polyline;
pub mod primitives;
pub mod projection;
pub mod shapes;

pub use transit_registry::ShapeGeom;

pub use polyline::{smooth_path_bezier_pts, subsample_shape};
pub use primitives::{
    centroid_of, dist_m, project_point_to_segment, project_point_to_segment_xy, unit_vec_m,
    unit_vec_xy,
};
pub use projection::{BBox, LocalProjection, is_valid_wgs84};
pub use shapes::{
    point_in_ring, point_to_shape_dist_m, shape_bbox, shape_center, stitch_rings,
};

const METERS_PER_DEG_LNG_EQUATOR: f64 = 111_320.0;
const METERS_PER_DEG_LAT: f64 = 110_540.0;
