//! Typed representations of common OpenStreetMap (OSM) tags.
//!
//! Because OSM tags are non-exhaustive and mappers may use custom values, these enums
//! include an `Other(String)` variant to preserve unexpected values losslessly while
//! providing self-documenting, strongly typed variants for standard values.
//!
//! All enums serialize to and deserialize from flat JSON strings (e.g. `"yes"`, `"limited"`).

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Parses an OSM [`layer`](https://wiki.openstreetmap.org/wiki/Key:layer) tag value into an `i8`.
///
/// The OSM Wiki recommends `-5..=5`, though values outside that range occasionally appear;
/// `i8` (`-128..=127`) accepts both standard and out-of-range integers as well as leading `+` signs.
pub fn parse_osm_layer(raw: &str) -> Option<i8> {
    raw.trim().parse::<i8>().ok()
}

macro_rules! osm_open_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $(
                $(#[$vmeta:meta])*
                $variant:ident => $str_val:literal $(| $alias:literal)*,
            )+
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        #[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
        pub enum $name {
            $(
                $(#[$vmeta])*
                $variant,
            )+
            /// Any non-standard or custom OSM tag value, preserved verbatim.
            Other(String),
        }

        impl $name {
            /// Parses a raw OSM tag value into the corresponding variant, preserving unknown values in `Other`.
            pub fn from_osm(raw: &str) -> Self {
                let trimmed = raw.trim();
                match trimmed.to_ascii_lowercase().as_str() {
                    $(
                        $str_val $(| $alias)* => Self::$variant,
                    )+
                    _ => Self::Other(trimmed.to_string()),
                }
            }

            /// Returns the canonical OSM tag string for this value.
            pub fn as_str(&self) -> &str {
                match self {
                    $(Self::$variant => $str_val,)+
                    Self::Other(value) => value.as_str(),
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value = String::deserialize(deserializer)?;
                Ok(Self::from_osm(&value))
            }
        }
    };
}

osm_open_enum! {
    /// Wheelchair accessibility status (OSM [`wheelchair`](https://wiki.openstreetmap.org/wiki/Key:wheelchair)).
    pub enum Wheelchair {
        /// Fully wheelchair accessible (`"yes"`).
        Yes => "yes",
        /// Not wheelchair accessible (`"no"`).
        No => "no",
        /// Partially accessible or requires assistance (`"limited"`).
        Limited => "limited",
        /// Specifically designated for wheelchair users (`"designated"`).
        Designated => "designated",
    }
}

osm_open_enum! {
    /// Whether a platform or feature is sheltered from weather (OSM [`covered`](https://wiki.openstreetmap.org/wiki/Key:covered)).
    pub enum Covered {
        /// Fully covered (`"yes"`).
        Yes => "yes",
        /// Open to the sky (`"no"`).
        No => "no",
        /// Partially covered (`"partial"`).
        Partial => "partial",
        /// Covered by a small booth or shelter (`"booth"`).
        Booth => "booth",
    }
}

osm_open_enum! {
    /// Presence of tactile paving for visually impaired passengers
    /// (OSM [`tactile_paving`](https://wiki.openstreetmap.org/wiki/Key:tactile_paving)).
    pub enum TactilePaving {
        /// Tactile paving is present (`"yes"`).
        Yes => "yes",
        /// No tactile paving (`"no"`).
        No => "no",
        /// High-contrast tactile paving (`"contrasted"`).
        Contrasted => "contrasted",
        /// Present but improperly installed (`"incorrect"`).
        Incorrect => "incorrect",
        /// Basic/primitive tactile warning (`"primitive"`).
        Primitive => "primitive",
    }
}

osm_open_enum! {
    /// Vertical placement relative to ground (OSM [`location`](https://wiki.openstreetmap.org/wiki/Key:location)).
    pub enum VerticalLocation {
        /// Below ground level (`"underground"`).
        Underground => "underground",
        /// At ground level (`"surface"`).
        Surface => "surface",
        /// Elevated above ground level (`"overground"`).
        Overground => "overground",
        /// Suspended overhead (`"overhead"`).
        Overhead => "overhead",
        /// Below water (`"underwater"`).
        Underwater => "underwater",
        /// Inside a building (`"indoor"`).
        Indoor => "indoor",
    }
}

osm_open_enum! {
    /// Station entrance/exit classification
    /// (OSM [`entrance`](https://wiki.openstreetmap.org/wiki/Key:entrance) /
    /// [`railway=subway_entrance`](https://wiki.openstreetmap.org/wiki/Tag:railway%3Dsubway_entrance)).
    pub enum EntranceType {
        /// Dedicated metro/subway entrance (`"subway_entrance"`).
        SubwayEntrance => "subway_entrance",
        /// Public transport station entrance (`"public_transport_entrance"`).
        PublicTransportEntrance => "public_transport_entrance",
        /// Primary entrance (`"main"`).
        Main => "main",
        /// Exit-only door or gate (`"exit"`).
        Exit => "exit",
        /// Generic entrance (`"yes"`).
        Yes => "yes",
        /// Staff/service entrance (`"service"`).
        Service => "service",
        /// Staircase entrance (`"staircase"`).
        Staircase => "staircase",
    }
}
