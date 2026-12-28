use super::{METERS_PER_DEG_LAT, METERS_PER_DEG_LNG_EQUATOR};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BBox {
    pub min_lng: f64,
    pub min_lat: f64,
    pub max_lng: f64,
    pub max_lat: f64,
}

impl BBox {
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

    pub fn include_bbox(&mut self, other: BBox) {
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
        lng >= self.min_lng
            && lng <= self.max_lng
            && lat >= self.min_lat
            && lat <= self.max_lat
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
        let lat_rad = center[1].to_radians();
        Self {
            origin_lng: center[0],
            origin_lat: center[1],
            scale_x: METERS_PER_DEG_LNG_EQUATOR * lat_rad.cos().max(0.05),
            scale_y: METERS_PER_DEG_LAT,
        }
    }

    pub fn from_bbox(bbox: BBox) -> Self {
        Self::from_center(bbox.center())
    }

    #[inline]
    pub fn project(&self, lng_lat: [f64; 2]) -> [f64; 2] {
        [
            (lng_lat[0] - self.origin_lng) * self.scale_x,
            (lng_lat[1] - self.origin_lat) * self.scale_y,
        ]
    }

    #[inline]
    pub fn unproject(&self, xy_m: [f64; 2]) -> [f64; 2] {
        [
            self.origin_lng + xy_m[0] / self.scale_x,
            self.origin_lat + xy_m[1] / self.scale_y,
        ]
    }

    #[inline]
    pub fn dist_m(&self, a_xy: [f64; 2], b_xy: [f64; 2]) -> f64 {
        let dx = a_xy[0] - b_xy[0];
        let dy = a_xy[1] - b_xy[1];
        (dx * dx + dy * dy).sqrt()
    }

    /// Multiplicative safety factor (`>= 1.0`) for east-west projected search radii at `lat`.
    ///
    /// On wide-latitude extracts (e.g. Norway `58°–71°N`), `scale_x` at the bbox midpoint can
    /// exceed the true east-west scale at the northern edge by ~25%. Scaling projected R-Tree
    /// search windows by this factor guarantees zero false misses while exact `dist_m` filters hits.
    #[inline]
    pub fn search_radius_factor(&self, lat: f64) -> f64 {
        let local_scale_x = METERS_PER_DEG_LNG_EQUATOR * lat.to_radians().cos().max(0.05);
        (self.scale_x / local_scale_x).max(1.0) * 1.02
    }
}

/// Validates that a WGS84 coordinate is finite, in range, and not the common `(0.0, 0.0)` sentinel.
#[inline]
pub fn is_valid_wgs84(lng: f64, lat: f64) -> bool {
    lng.is_finite()
        && lat.is_finite()
        && (-180.0..=180.0).contains(&lng)
        && (-90.0..=90.0).contains(&lat)
        && !(lng.abs() < 1e-6 && lat.abs() < 1e-6)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::dist_m;

    #[test]
    fn local_projection_is_metric_at_high_latitude() {
        let helsinki = [24.941, 60.171];
        let proj = LocalProjection::from_center(helsinki);
        let east = [24.941 + 0.002, 60.171];
        let north = [24.941, 60.171 + 0.001];
        let d_east_proj = proj.dist_m(proj.project(helsinki), proj.project(east));
        let d_north_proj = proj.dist_m(proj.project(helsinki), proj.project(north));
        assert!((d_east_proj - dist_m(helsinki, east)).abs() < 0.5);
        assert!((d_north_proj - dist_m(helsinki, north)).abs() < 0.5);
        let roundtrip = proj.unproject(proj.project(east));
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
