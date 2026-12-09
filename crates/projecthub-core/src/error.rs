//! Errors returned by the ProjectHub engine.

use std::{
    io,
    path::{Path, PathBuf},
};

/// Configuration, filesystem or Podman failure.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    /// An input violates the ProjectHub configuration contract.
    #[error("{0}")]
    Invalid(String),
    /// A filesystem operation failed.
    #[error("{action} {path}: {source}")]
    Io {
        /// Operation being attempted.
        action: &'static str,
        /// Affected path.
        path: PathBuf,
        /// Original operating system error.
        source: io::Error,
    },
    /// A project's YAML could not be read or rendered.
    #[error("Invalid configuration at {path}: {source}")]
    Yaml {
        /// Affected configuration file.
        path: PathBuf,
        /// Original serializer error.
        source: serde_yaml_ng::Error,
    },
    /// ProjectHub state contains malformed JSON.
    #[error("Invalid ProjectHub state at {path}: {source}")]
    Json {
        /// Affected state file.
        path: PathBuf,
        /// Original serializer error.
        source: serde_json::Error,
    },
    /// No registered project matches the selector.
    #[error("{0}")]
    ProjectNotFound(String),
    /// A configured device is unavailable.
    #[error("Device not found: {0}. Connect it or remove it from projecthub.yaml.")]
    MissingDevice(PathBuf),
    /// Starting an external command failed.
    #[error("Could not execute {program}: {source}")]
    Execute {
        /// Executable name.
        program: String,
        /// Original operating system error.
        source: io::Error,
    },
    /// An external command failed.
    #[error("{operation} failed (exit {code}){detail}")]
    Command {
        /// Operation being attempted.
        operation: &'static str,
        /// Exit status.
        code: i32,
        /// Additional diagnostic text.
        detail: String,
    },
}

pub(crate) fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::Invalid(message.into())
}

pub(crate) fn io_error(action: &'static str, path: &Path, source: io::Error) -> CoreError {
    CoreError::Io {
        action,
        path: path.to_owned(),
        source,
    }
}
