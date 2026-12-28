use serde::Serialize;
use transit_registry::platforms::PlatformModes;
use transit_registry::{OsmId, WayDir};

use super::selectors::TrackedRule;

#[derive(Debug, Clone, Serialize)]
pub struct OsmWayDirOverride {
    pub way_id: i64,
    pub direction: WayDir,
}

#[derive(Debug, Clone, Serialize)]
pub struct OsmPlatformModesOverride {
    pub osm_id: OsmId,
    pub modes: PlatformModes,
}

#[derive(Debug, Clone, Serialize)]
pub struct OsmStationNameOverride {
    pub osm_id: OsmId,
    pub station_name: String,
}

/// Region-scoped overrides for fixing broken upstream OSM tags (e.g. missing `oneway:bus=no`).
#[derive(Debug, Clone, Default, Serialize)]
pub struct OsmOverrides {
    pub ignore_ways: Vec<TrackedRule<i64>>,
    pub way_directions: Vec<TrackedRule<OsmWayDirOverride>>,
    pub platform_modes: Vec<TrackedRule<OsmPlatformModesOverride>>,
    pub station_names: Vec<TrackedRule<OsmStationNameOverride>>,
}

impl OsmOverrides {
    pub fn is_empty(&self) -> bool {
        self.ignore_ways.is_empty()
            && self.way_directions.is_empty()
            && self.platform_modes.is_empty()
            && self.station_names.is_empty()
    }

    pub fn ignore_way(&mut self, way_id: i64) -> &mut Self {
        self.ignore_ways.push(TrackedRule::new(way_id));
        self
    }

    pub fn override_way_dir(&mut self, way_id: i64, direction: WayDir) -> &mut Self {
        self.way_directions
            .push(TrackedRule::new(OsmWayDirOverride { way_id, direction }));
        self
    }

    pub fn override_platform_modes(&mut self, osm_id: OsmId, modes: PlatformModes) -> &mut Self {
        self.platform_modes
            .push(TrackedRule::new(OsmPlatformModesOverride { osm_id, modes }));
        self
    }

    pub fn force_station_name(
        &mut self,
        osm_id: OsmId,
        station_name: impl Into<String>,
    ) -> &mut Self {
        self.station_names
            .push(TrackedRule::new(OsmStationNameOverride {
                osm_id,
                station_name: station_name.into(),
            }));
        self
    }

    pub fn is_way_ignored(&self, way_id: i64) -> bool {
        if let Some(entry) = self.ignore_ways.iter().find(|entry| entry.rule == way_id) {
            entry.record_hit();
            return true;
        }
        false
    }

    pub fn way_dir_override(&self, way_id: i64) -> Option<WayDir> {
        self.way_directions
            .iter()
            .find(|entry| entry.rule.way_id == way_id)
            .map(|entry| {
                entry.record_hit();
                entry.rule.direction
            })
    }

    pub fn platform_modes_override(&self, osm_id: OsmId) -> Option<PlatformModes> {
        self.platform_modes
            .iter()
            .find(|entry| entry.rule.osm_id == osm_id)
            .map(|entry| {
                entry.record_hit();
                entry.rule.modes
            })
    }

    pub fn station_name_override(&self, osm_id: OsmId) -> Option<&str> {
        self.station_names
            .iter()
            .find(|entry| entry.rule.osm_id == osm_id)
            .map(|entry| {
                entry.record_hit();
                entry.rule.station_name.as_str()
            })
    }

    pub fn reset_hits(&self) {
        for entry in &self.ignore_ways {
            entry.reset();
        }
        for entry in &self.way_directions {
            entry.reset();
        }
        for entry in &self.platform_modes {
            entry.reset();
        }
        for entry in &self.station_names {
            entry.reset();
        }
    }

    pub fn stale_descriptions(&self, region_id: &str) -> Vec<String> {
        let mut stale = Vec::new();
        for entry in &self.ignore_ways {
            if entry.hits() == 0 {
                stale.push(format!("{region_id}: osm.ignore_way({})", entry.rule));
            }
        }
        for entry in &self.way_directions {
            if entry.hits() == 0 {
                stale.push(format!(
                    "{region_id}: osm.override_way_dir({}, {})",
                    entry.rule.way_id,
                    entry.rule.direction.as_str()
                ));
            }
        }
        for entry in &self.platform_modes {
            if entry.hits() == 0 {
                stale.push(format!(
                    "{region_id}: osm.override_platform_modes({:?}, {})",
                    entry.rule.osm_id, entry.rule.modes
                ));
            }
        }
        for entry in &self.station_names {
            if entry.hits() == 0 {
                stale.push(format!(
                    "{region_id}: osm.force_station_name({:?}, {:?})",
                    entry.rule.osm_id, entry.rule.station_name
                ));
            }
        }
        stale
    }
}
