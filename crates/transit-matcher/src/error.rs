use std::path::PathBuf;

use thiserror::Error;

/// Contextual error type returned across `transit-matcher` operations.
#[derive(Debug, Error)]
pub enum MatcherError {
    #[error("I/O error at '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("GTFS error in feed '{feed}' ({file} in '{path}'): {message}")]
    Gtfs {
        feed: String,
        path: PathBuf,
        file: String,
        message: String,
    },

    #[error("OSM PBF error reading '{path}': {message}")]
    OsmPbf { path: PathBuf, message: String },

    #[error("Invalid configuration for '{target}': {message}")]
    Config { target: String, message: String },

    #[error("Unknown {kind} '{name}'")]
    NotFound { kind: &'static str, name: String },

    #[error("Serialization error at '{path}': {message}")]
    Serialization { path: PathBuf, message: String },

    #[error("Snapshot error at '{path}': {message}")]
    Snapshot { path: PathBuf, message: String },
}

pub type MatcherResult<T> = Result<T, MatcherError>;

impl MatcherError {
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }

    pub fn gtfs(
        feed: impl Into<String>,
        path: impl Into<PathBuf>,
        file: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self::Gtfs {
            feed: feed.into(),
            path: path.into(),
            file: file.into(),
            message: message.into(),
        }
    }

    pub fn osm_pbf(path: impl Into<PathBuf>, message: impl Into<String>) -> Self {
        Self::OsmPbf {
            path: path.into(),
            message: message.into(),
        }
    }

    pub fn config(target: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Config {
            target: target.into(),
            message: message.into(),
        }
    }

    pub fn not_found(kind: &'static str, name: impl Into<String>) -> Self {
        Self::NotFound {
            kind,
            name: name.into(),
        }
    }

    pub fn serialization(path: impl Into<PathBuf>, message: impl Into<String>) -> Self {
        Self::Serialization {
            path: path.into(),
            message: message.into(),
        }
    }

    pub fn snapshot(path: impl Into<PathBuf>, message: impl Into<String>) -> Self {
        Self::Snapshot {
            path: path.into(),
            message: message.into(),
        }
    }
}
