use std::fmt;

use serde::Serialize;
use transit_registry::platforms::PlatformModes;
use transit_registry::{OsmId, WayDir};

use super::selectors::TrackedRule;

#[derive(Debug, Clone, Serialize)]
pub struct OsmWayDirOverride {
    pub way_id: i64,
    pub direction: WayDir,
}

impl fmt::Display for OsmWayDirOverride {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "osm.override_way_dir({}, {})",
            self.way_id,
            self.direction.as_str()
        )
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct OsmPlatformModesOverride {
    pub osm_id: OsmId,
    pub modes: PlatformModes,
}

impl fmt::Display for OsmPlatformModesOverride {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "osm.override_platform_modes({:?}, {})",
            self.osm_id, self.modes
        )
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct OsmStationNameOverride {
    pub osm_id: OsmId,
    pub station_name: String,
}

impl fmt::Display for OsmStationNameOverride {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "osm.force_station_name({:?}, {:?})",
            self.osm_id, self.station_name
        )
    }
}

macro_rules! define_osm_overrides {
    (
        $(
            $field:ident : $rule_ty:ty => fn $builder:ident ( $($arg:ident : $arg_ty:ty),* ) => $construct:expr
        ),* $(,)?
    ) => {
        /// Region-scoped overrides for fixing broken upstream OSM tags (e.g. missing `oneway:bus=no`).
        #[derive(Debug, Clone, Default, Serialize)]
        pub struct OsmOverrides {
            $( pub $field: Vec<TrackedRule<$rule_ty>>, )*
        }

        impl OsmOverrides {
            pub fn is_empty(&self) -> bool {
                true $( && self.$field.is_empty() )*
            }

            $(
                pub fn $builder(&mut self, $($arg: $arg_ty),*) -> &mut Self {
                    self.$field.push(TrackedRule::new($construct));
                    self
                }
            )*

            pub fn reset_hits(&self) {
                $(
                    for entry in &self.$field {
                        entry.reset();
                    }
                )*
            }
        }
    };
}

define_osm_overrides! {
    ignore_ways: i64 => fn ignore_way(way_id: i64) => way_id,
    way_directions: OsmWayDirOverride => fn override_way_dir(way_id: i64, direction: WayDir) => OsmWayDirOverride { way_id, direction },
    platform_modes: OsmPlatformModesOverride => fn override_platform_modes(osm_id: OsmId, modes: PlatformModes) => OsmPlatformModesOverride { osm_id, modes },
    station_names: OsmStationNameOverride => fn force_station_name(osm_id: OsmId, station_name: impl Into<String>) => OsmStationNameOverride { osm_id, station_name: station_name.into() },
}

impl OsmOverrides {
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

    pub fn stale_descriptions(&self, region_id: &str) -> Vec<String> {
        let mut stale = Vec::new();
        for entry in &self.ignore_ways {
            if entry.hits() == 0 {
                stale.push(format!("{region_id}: osm.ignore_way({})", entry.rule));
            }
        }
        collect_stale(&self.way_directions, region_id, &mut stale);
        collect_stale(&self.platform_modes, region_id, &mut stale);
        collect_stale(&self.station_names, region_id, &mut stale);
        stale
    }
}

fn collect_stale<T: fmt::Display>(rules: &[TrackedRule<T>], region_id: &str, out: &mut Vec<String>) {
    for entry in rules {
        if entry.hits() == 0 {
            out.push(format!("{region_id}: {}", entry.rule));
        }
    }
}
