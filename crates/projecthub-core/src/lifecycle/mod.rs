//! Registration, startup, command execution and cleanup.

mod delete;
mod inspect;
mod register;
mod runtime;
mod types;

use std::{
    env, fs, io,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
};

use serde::de::DeserializeOwned;

pub use self::types::{ProjectStatus, ProjectSummary, RegisterOptions};
use crate::{
    build::Recipe,
    config::ProjectConfig,
    error::{CoreError, invalid, io_error},
    podman_spec::mount_path,
    probe::HostEnvironment,
    registry::{ProjectEntry, Registry, data_directory, lock_registry, open_lock, private_dir},
    runner::{CommandOutput, CommandRunner, SystemRunner},
    templates::{TemplateSummary, catalog},
};

#[path = "../desktop_export.rs"]
pub mod desktop_export;
#[path = "../devices.rs"]
pub mod devices;
#[path = "../ide.rs"]
pub mod ide;
#[path = "../root_password.rs"]
mod root_password;
#[path = "../services.rs"]
mod services;
#[path = "../shell_tools.rs"]
mod shell_tools;
#[path = "../snapshot/mod.rs"]
mod snapshot;
#[path = "../terminal.rs"]
pub mod terminal;

use snapshot::Seed;

/// ProjectHub engine with injectable command execution.
pub struct Hub<R = SystemRunner> {
    runner: R,
    home: PathBuf,
    data: PathBuf,
}

impl Hub<SystemRunner> {
    /// Open the registry using the current user's standard data directory.
    pub fn open() -> Result<Self, CoreError> {
        if rustix::process::geteuid().is_root() {
            return Err(invalid(
                "ProjectHub requires rootless Podman; run phub as a regular user",
            ));
        }
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or_else(|| invalid("HOME must point to an absolute directory"))?;
        let data = data_directory(&home)?;
        Self::with_runner(SystemRunner, &home, &data)
    }
}

impl<R: CommandRunner> Hub<R> {
    /// Open state at an explicit path and use the supplied command runner.
    pub fn with_runner(runner: R, home: &Path, data: &Path) -> Result<Self, CoreError> {
        let home = canonical(home)?;
        let parent = data
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .ok_or_else(|| invalid("ProjectHub state requires a parent directory"))?;
        fs::create_dir_all(parent).map_err(|err| io_error("Create directory", parent, err))?;
        private_dir(data)?;
        let data = canonical(data)?;
        mount_path(&data)?;
        Ok(Self { runner, home, data })
    }

    /// Canonical location of this registry's local state.
    pub fn data_path(&self) -> &Path {
        &self.data
    }

    /// Use another command runner with this registry and home directory.
    pub fn with_command_runner<S: CommandRunner>(&self, runner: S) -> Hub<S> {
        Hub {
            runner,
            home: self.home.clone(),
            data: self.data.clone(),
        }
    }

    /// Detect the current host session.
    pub fn host(&self) -> Result<HostEnvironment, CoreError> {
        HostEnvironment::detect(&self.runner)
    }

    /// Return built-in and locally configured templates.
    pub fn templates(&self) -> Result<Vec<TemplateSummary>, CoreError> {
        catalog(&self.home)
    }

    /// List named OCI images in the local Podman store.
    pub fn local_images(&self) -> Result<Vec<String>, CoreError> {
        let output = self
            .capture(&crate::podman_spec::strings([
                "images",
                "--format",
                "{{.Repository}}:{{.Tag}}",
            ]))?
            .checked("List local Podman images")?;
        let mut images: Vec<_> = output
            .stdout
            .lines()
            .filter(|name| !name.contains("<none>") && crate::config::validate_image(name).is_ok())
            .map(str::to_owned)
            .collect();
        images.sort_unstable();
        images.dedup();
        Ok(images)
    }

    fn project_lock_path(&self, entry: &ProjectEntry) -> PathBuf {
        self.data.join("locks").join(&entry.id)
    }

    pub(super) fn lock_project(&self, entry: &ProjectEntry) -> Result<fs::File, CoreError> {
        let path = self.project_lock_path(entry);
        let lock = {
            let _registry_lock = lock_registry(&self.data)?;
            self.check_registered(entry)?;
            private_dir(&self.data.join("locks"))?;
            open_lock(&path)?
        };
        // Never hold the registry lock while waiting for this project's setup or cleanup.
        lock.lock()
            .map_err(|err| io_error("Lock project", &path, err))?;
        self.check_registered(entry)?;
        Ok(lock)
    }

    fn check_workspace_path(&self, path: &Path) -> Result<(), CoreError> {
        mount_path(path)?;
        if self.home.starts_with(path)
            || self.data.starts_with(path)
            || path.starts_with(&self.data)
            || path.parent().is_some_and(|parent| {
                matches!(parent.to_str(), Some("/" | "/home" | "/root" | "/var/home"))
            })
        {
            return Err(invalid(format!(
                "Refusing to use protected workspace path {}",
                path.display()
            )));
        }
        Ok(())
    }

    fn check_registered(&self, entry: &ProjectEntry) -> Result<Registry, CoreError> {
        let registry = Registry::load(&self.data)?;
        if registry.projects.iter().any(|project| {
            project.id == entry.id
                && project.workspace_path == entry.workspace_path
                && project.container_name == entry.container_name
        }) {
            return Ok(registry);
        }
        Err(CoreError::ProjectNotFound(format!(
            "Project {:?} changed or was removed; resolve it again",
            entry.name
        )))
    }

    fn load_config(&self, entry: &ProjectEntry) -> Result<ProjectConfig, CoreError> {
        self.check_workspace_path(&entry.workspace_path)?;
        entry.verify_workspace()?;
        let config = ProjectConfig::load(&entry.workspace_path)?;
        if entry.name != config.name {
            return Err(invalid(format!(
                "projecthub.yaml name differs from registered name {:?}; restore the registered name",
                entry.name
            )));
        }
        Ok(config)
    }

    fn env_dir(&self, entry: &ProjectEntry) -> PathBuf {
        self.data.join("envs").join(&entry.id)
    }

    pub(crate) fn capture(&self, args: &[String]) -> Result<CommandOutput, CoreError> {
        self.runner.run_capture("podman", args)
    }
}

pub(super) fn open_directory(path: &Path) -> Result<fs::File, CoreError> {
    use rustix::fs::{Mode, OFlags, open};

    open(
        path,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map(fs::File::from)
    .map_err(|err| io_error("Open directory", path, err.into()))
}

pub(super) fn descriptor_path(directory: &fs::File) -> PathBuf {
    Path::new("/proc/self/fd").join(directory.as_raw_fd().to_string())
}

pub(super) fn rename_no_replace(from: &Path, to: &Path) -> Result<(), CoreError> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};

    renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)
        .map_err(|err| io_error("Move workspace to or from", to, err.into()))
}

pub(in crate::lifecycle) fn is_drifted(
    meta: Option<&types::Meta>,
    config: &ProjectConfig,
    entry: &ProjectEntry,
    allow_legacy_build: bool,
) -> Result<bool, CoreError> {
    let digest = config.digest()?;
    let Some(meta) = meta.filter(|meta| meta.digest == digest) else {
        return Ok(true);
    };
    let Some(build) = &config.build else {
        return Ok(false);
    };
    Ok(!Recipe::matches_saved(
        &entry.workspace_path,
        build,
        meta.build_hash.as_deref(),
        allow_legacy_build,
    )?)
}

pub(super) fn runtime_name(entry: &ProjectEntry, alternate: bool) -> String {
    if alternate {
        format!("{}.alt", entry.container_name)
    } else {
        entry.container_name.clone()
    }
}

pub(super) fn exists(path: &Path) -> Result<bool, CoreError> {
    path.try_exists()
        .map_err(|err| io_error("Check", path, err))
}

pub(super) fn lstat_exists(path: &Path) -> Result<bool, CoreError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(io_error("Check", path, err)),
    }
}

pub(super) fn canonical(path: &Path) -> Result<PathBuf, CoreError> {
    fs::canonicalize(path).map_err(|err| io_error("Resolve", path, err))
}

pub(super) fn identity(host: &HostEnvironment, root: bool) -> String {
    if root {
        "0:0".into()
    } else {
        format!("{}:{}", host.uid, host.gid)
    }
}

pub(super) fn stop_args(kind: Option<&str>, id: &str, timeout: Option<u16>) -> Vec<String> {
    let mut args = kind
        .into_iter()
        .chain(["stop"])
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if let Some(seconds) = timeout {
        args.push(format!("--time={seconds}"));
    }
    args.push(id.into());
    args
}

pub(super) fn parse_output<T: DeserializeOwned>(
    output: &str,
    program: &str,
) -> Result<T, CoreError> {
    serde_json::from_str(output).map_err(|source| CoreError::Json {
        path: program.into(),
        source,
    })
}

#[cfg(test)]
mod tests;
