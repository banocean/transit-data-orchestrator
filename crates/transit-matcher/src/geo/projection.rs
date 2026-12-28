use super::{METERS_PER_DEGREE_LAT, METERS_PER_DEGREE_LNG_EQUATOR};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoundingBox {
    pub min_lng: f64,
    pub min_lat: f64,
    pub max_lng: f64,
    pub max_lat: f64,
}

impl BoundingBox {
    pub fn empty() -> Self {
        Self {
            min_lng: f64::INFINITY,
            min_lat: f64::INFINITY,
            max_lng: f64::NEG_INFINITY,
            max_lat: f64::NEG_INFINITY,
        }
    }

    pub fn is_valid(&self) -> bool {
        self.min_lng.is_finite()
            && self.min_lat.is_finite()
            && self.max_lng.is_finite()
            && self.max_lat.is_finite()
            && self.min_lng <= self.max_lng
            && self.min_lat <= self.max_lat
    }

    pub fn include(&mut self, point: [f64; 2]) {
        self.min_lng = self.min_lng.min(point[0]);
        self.min_lat = self.min_lat.min(point[1]);
        self.max_lng = self.max_lng.max(point[0]);
        self.max_lat = self.max_lat.max(point[1]);
    }

    pub fn include_bounding_box(&mut self, other: BoundingBox) {
        if other.is_valid() {
            self.include([other.min_lng, other.min_lat]);
            self.include([other.max_lng, other.max_lat]);
        }
    }

    pub fn expand(self, degrees: f64) -> Self {
        if !self.is_valid() {
            return self;
        }

        Self {
            min_lng: self.min_lng - degrees,
            min_lat: self.min_lat - degrees,
            max_lng: self.max_lng + degrees,
            max_lat: self.max_lat + degrees,
        }
    }

    #[inline]
    pub fn contains(&self, lng: f64, lat: f64) -> bool {
        lng >= self.min_lng && lng <= self.max_lng && lat >= self.min_lat && lat <= self.max_lat
    }

    pub fn center(&self) -> [f64; 2] {
        if !self.is_valid() {
            return [0.0, 0.0];
        }

        [
            (self.min_lng + self.max_lng) * 0.5,
            (self.min_lat + self.max_lat) * 0.5,
        ]
    }
}

/// Local tangent-plane equirectangular projection in meters centered on a region's latitude.
///
/// Indexing R-Trees in local metric coordinates eliminates the 2x east-west degree distortion
/// at northern latitudes (e.g. Helsinki 60.2 deg N, Oslo 59.9 deg N), guaranteeing that R-Tree
/// nearest-neighbor ordering is true metric distance.
#[derive(Debug, Clone, Copy)]
pub struct LocalProjection {
    origin_lng: f64,
    origin_lat: f64,
    scale_x: f64,
    scale_y: f64,
}

impl LocalProjection {
    pub fn from_center(center: [f64; 2]) -> Self {
        let lat_radians = center[1].to_radians();

        Self {
            origin_lng: center[0],
            origin_lat: center[1],
            scale_x: METERS_PER_DEGREE_LNG_EQUATOR * lat_radians.cos().max(0.05),
            scale_y: METERS_PER_DEGREE_LAT,
        }
    }

    pub fn from_bounding_box(bounding_box: BoundingBox) -> Self {
        Self::from_center(bounding_box.center())
    }

    #[inline]
    pub fn project(&self, lng_lat: [f64; 2]) -> [f64; 2] {
        [
            (lng_lat[0] - self.origin_lng) * self.scale_x,
            (lng_lat[1] - self.origin_lat) * self.scale_y,
        ]
    }

    #[inline]
    pub fn unproject(&self, point_meters: [f64; 2]) -> [f64; 2] {
        [
            self.origin_lng + point_meters[0] / self.scale_x,
            self.origin_lat + point_meters[1] / self.scale_y,
        ]
    }

    #[inline]
    pub fn distance_meters(&self, from: [f64; 2], to: [f64; 2]) -> f64 {
        let delta_x = from[0] - to[0];
        let delta_y = from[1] - to[1];

        (delta_x * delta_x + delta_y * delta_y).sqrt()
    }

    /// Multiplicative safety factor (`>= 1.0`) for east-west projected search radii at `lat`.
    ///
    /// On wide-latitude extracts (e.g. Norway `58°–71°N`), `scale_x` at the bounding-box midpoint
    /// can exceed the true east-west scale at the northern edge by ~25%. Scaling projected R-Tree
    /// search windows by this factor guarantees zero false misses while exact `distance_meters`
    /// filters hits.
    #[inline]
    pub fn search_radius_factor(&self, lat: f64) -> f64 {
        let local_scale_x = METERS_PER_DEGREE_LNG_EQUATOR * lat.to_radians().cos().max(0.05);

        (self.scale_x / local_scale_x).max(1.0) * 1.02
    }
}

/// Validates that a WGS84 coordinate is finite, in range, and not the common `(0.0, 0.0)` sentinel.
pub fn is_valid_wgs84(lng: f64, lat: f64) -> bool {
    lng.is_finite()
        && lat.is_finite()
        && (-180.0..=180.0).contains(&lng)
        && (-90.0..=90.0).contains(&lat)
        && !(lng.abs() < 1e-6 && lat.abs() < 1e-6)
}

/// Computes a uniform `(lng_deg, lat_deg)` spatial grid step sized for `radius_m` across all
/// given points so 3x3 neighbor cell lookups never miss pairs within `radius_m`.
pub fn uniform_grid_step(points: impl Iterator<Item = [f64; 2]>, radius_m: f64) -> (f64, f64) {
    let lat_deg = (radius_m / METERS_PER_DEGREE_LAT).max(1e-4);
    let min_cos = points
        .map(|point| point[1].to_radians().cos().abs())
        .fold(1.0_f64, f64::min)
        .max(0.15);
    let lng_deg = (radius_m / (METERS_PER_DEGREE_LNG_EQUATOR * min_cos)).max(1e-4);
    (lng_deg, lat_deg)
}

/// Maps a WGS84 `[lng, lat]` point to integer grid cell coordinates for a uniform grid step.
pub fn cell_coords(point: [f64; 2], lng_deg: f64, lat_deg: f64) -> (i64, i64) {
    (
        (point[0] / lng_deg).floor() as i64,
        (point[1] / lat_deg).floor() as i64,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::distance_meters;

    #[test]
    fn local_projection_is_metric_at_high_latitude() {
        let helsinki = [24.941, 60.171];
        let projection = LocalProjection::from_center(helsinki);

        let east = [24.941 + 0.002, 60.171];
        let north = [24.941, 60.171 + 0.001];

        let projected_east_distance =
            projection.distance_meters(projection.project(helsinki), projection.project(east));
        let projected_north_distance =
            projection.distance_meters(projection.project(helsinki), projection.project(north));

        assert!((projected_east_distance - distance_meters(helsinki, east)).abs() < 0.5);
        assert!((projected_north_distance - distance_meters(helsinki, north)).abs() < 0.5);

        let roundtrip = projection.unproject(projection.project(east));
        assert!((roundtrip[0] - east[0]).abs() < 1e-10);
        assert!((roundtrip[1] - east[1]).abs() < 1e-10);
    }

    #[test]
    fn rejects_sentinel_and_nan_wgs84() {
        assert!(!is_valid_wgs84(0.0, 0.0));
        assert!(!is_valid_wgs84(f64::NAN, 52.0));
        assert!(!is_valid_wgs84(200.0, 52.0));
        assert!(is_valid_wgs84(21.012, 52.231));
    }
}
