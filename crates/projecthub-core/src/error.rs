//! Errors returned by the ProjectHub engine.

use std::{
    io,
    path::{Path, PathBuf},
};

/// Configuration, filesystem or Podman failure.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    /// An operation failed and recovery also reported an error.
    #[error("{operation}. Recovery also failed: {recovery}")]
    Recovery {
        /// Original operation error.
        #[source]
        operation: Box<CoreError>,
        /// Error from the recovery operation.
        recovery: Box<CoreError>,
    },
    /// An archive was saved, but the original runtime could not be restarted.
    #[error("Exported archive to {archive}. Could not restart {project}: {source}")]
    ExportRestart {
        /// Successfully written archive path.
        archive: PathBuf,
        /// Project that remains stopped or partially running.
        project: String,
        /// Podman start failure.
        #[source]
        source: Box<CoreError>,
    },
    /// A restore registered the workspace, but the registry directory failed to sync.
    #[error("Imported workspace at {workspace}. Registry sync failed: {source}")]
    ImportPublished {
        /// Installed workspace path.
        workspace: PathBuf,
        /// Error syncing the newly published registry.
        #[source]
        source: Box<CoreError>,
    },
    /// A root password policy was saved, but the running container could not be updated.
    #[error("Root password policy saved. Updating the running container failed: {source}")]
    RootPolicyPublished {
        /// Error checking or updating the running container.
        #[source]
        source: Box<CoreError>,
    },
    /// A state file was installed, but its containing directory could not be synced.
    #[error("State saved in {path}. Directory sync failed: {source}")]
    StateSync {
        /// State directory already containing the new file.
        path: PathBuf,
        /// Original filesystem error.
        #[source]
        source: io::Error,
    },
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
    /// JSON parsing or encoding failed.
    #[error("JSON error for {path}: {source}")]
    Json {
        /// Affected file or command.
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

pub(crate) fn after_recovery<T>(
    result: Result<T, CoreError>,
    recovery: Result<(), CoreError>,
) -> Result<T, CoreError> {
    match (result, recovery) {
        (Err(operation), Err(recovery)) => Err(CoreError::Recovery {
            operation: Box::new(operation),
            recovery: Box::new(recovery),
        }),
        (Err(err), _) | (_, Err(err)) => Err(err),
        (Ok(value), Ok(())) => Ok(value),
    }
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
