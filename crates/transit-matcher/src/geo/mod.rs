pub mod polyline;
pub mod primitives;
pub mod projection;
pub mod shapes;

pub use transit_registry::ShapeGeom;

pub use polyline::{smooth_path_bezier_points, subsample_shape};
pub use primitives::{
    centroid_of, distance_meters, project_point_to_segment, project_point_to_segment_xy,
    unit_vector_meters, unit_vector_xy,
};
pub use projection::{
    BoundingBox, LocalProjection, cell_coords, is_valid_wgs84, uniform_grid_step,
};
pub use shapes::{
    point_in_ring, point_to_shape_distance_meters, shape_bounding_box, shape_center, stitch_rings,
};

const METERS_PER_DEGREE_LNG_EQUATOR: f64 = 111_320.0;
const METERS_PER_DEGREE_LAT: f64 = 110_540.0;
