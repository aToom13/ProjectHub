//! Versioned local project index and atomic state storage.

use std::{
    collections::HashSet,
    env, fs,
    fs::File,
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use crate::{
    config::{CONFIG_FILE, ProjectConfig, validate_name},
    error::{CoreError, invalid, io_error},
};

/// A registered workspace and its stable environment identity.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectEntry {
    /// Eight-character local project ID.
    pub id: String,
    /// Unique project name.
    pub name: String,
    /// Absolute workspace path.
    pub workspace_path: PathBuf,
    /// Base Podman name shared by the project's runtime slots.
    pub container_name: String,
    /// Registered template identifier.
    pub template: Option<String>,
    /// Registration time in UTC.
    pub created_at: String,
    // Optional for registry records without a recorded filesystem identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_identity: Option<(u64, u64)>,
    /// Optional stable filesystem identifier (`f_fsid`) when reported by the kernel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_fsid: Option<u64>,
}

impl ProjectEntry {
    pub(crate) fn new(
        config: &ProjectConfig,
        workspace_path: PathBuf,
        projects: &[Self],
    ) -> Result<Self, CoreError> {
        let id = loop {
            let candidate = Uuid::new_v4().simple().to_string()[..8].to_owned();
            if projects.iter().all(|entry| entry.id != candidate) {
                break candidate;
            }
        };
        let workspace_identity = identity(&workspace_path)?;
        Ok(Self {
            container_name: format!("phub-{}-{id}", config.name),
            id,
            name: config.name.clone(),
            template: config.template.clone(),
            workspace_path,
            created_at: OffsetDateTime::now_utc()
                .format(&Rfc3339)
                .map_err(|err| invalid(format!("Format registration time: {err}")))?,
            workspace_identity: Some((workspace_identity.dev, workspace_identity.ino)),
            workspace_fsid: workspace_identity.fsid,
        })
    }

    pub(crate) fn verify_workspace(&self) -> Result<(), CoreError> {
        self.verify_workspace_at(&self.workspace_path, false)
    }

    pub(crate) fn verify_deletion_target(&self, path: &Path) -> Result<(), CoreError> {
        self.verify_workspace_at(path, true)
    }

    pub(crate) fn verify_deletion_file(&self, path: &Path, file: &File) -> Result<(), CoreError> {
        let metadata = file
            .metadata()
            .map_err(|err| io_error("Read workspace at", path, err))?;
        let stat = rustix::fs::fstatvfs(file)
            .map_err(|err| io_error("Inspect filesystem at", path, err.into()))?;
        let actual = WorkspaceIdentity {
            dev: metadata.dev(),
            ino: metadata.ino(),
            fsid: fsid_from_statvfs(&stat),
        };
        verify_identity(
            self.workspace_identity,
            self.workspace_fsid,
            actual,
            path,
            true,
        )
    }

    pub(crate) fn record_identity(&mut self) -> Result<bool, CoreError> {
        self.verify_workspace()?;
        let actual = identity(&self.workspace_path)?;
        let mut changed = false;
        if self.workspace_identity.is_none() {
            self.workspace_identity = Some((actual.dev, actual.ino));
            changed = true;
        }
        if self.workspace_fsid.is_none() && actual.fsid.is_some() {
            self.workspace_fsid = actual.fsid;
            changed = true;
        }
        Ok(changed)
    }

    /// Re-record the workspace filesystem identity from its current canonical directory.
    ///
    /// # Errors
    /// Returns an error when the workspace path is missing, a symlink, or no longer a directory.
    pub fn refresh_identity(&mut self) -> Result<bool, CoreError> {
        let actual = identity(&self.workspace_path)?;
        let expected_identity = Some((actual.dev, actual.ino));
        let changed =
            self.workspace_identity != expected_identity || self.workspace_fsid != actual.fsid;
        self.workspace_identity = expected_identity;
        self.workspace_fsid = actual.fsid;
        Ok(changed)
    }

    fn verify_workspace_at(&self, path: &Path, deleting: bool) -> Result<(), CoreError> {
        if deleting && self.workspace_identity.is_none() {
            return Err(invalid(
                "Workspace identity is missing; run phub init in the original workspace before deleting it",
            ));
        }
        let actual = identity(path)?;
        verify_identity(
            self.workspace_identity,
            self.workspace_fsid,
            actual,
            path,
            deleting,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WorkspaceIdentity {
    dev: u64,
    ino: u64,
    fsid: Option<u64>,
}

fn fsid_from_statvfs(stat: &rustix::fs::StatVfs) -> Option<u64> {
    (stat.f_fsid != 0).then_some(stat.f_fsid)
}

fn verify_identity(
    expected_dev_ino: Option<(u64, u64)>,
    expected_fsid: Option<u64>,
    actual: WorkspaceIdentity,
    path: &Path,
    deleting: bool,
) -> Result<(), CoreError> {
    let Some((expected_dev, expected_ino)) = expected_dev_ino else {
        if deleting {
            return Err(invalid(
                "Workspace identity is missing; run phub init in the original workspace before deleting it",
            ));
        }
        return Ok(());
    };
    let fs_matches = match (expected_fsid, actual.fsid) {
        (Some(expected), Some(current)) => expected == current,
        _ => expected_dev == actual.dev,
    };
    if actual.ino != expected_ino || !fs_matches {
        return Err(invalid(format!(
            "Workspace identity changed at {}",
            path.display()
        )));
    }
    Ok(())
}

fn identity(path: &Path) -> Result<WorkspaceIdentity, CoreError> {
    let canonical = fs::canonicalize(path).map_err(|err| io_error("Resolve", path, err))?;
    let metadata =
        fs::symlink_metadata(path).map_err(|err| io_error("Read workspace at", path, err))?;
    if canonical != path || !metadata.is_dir() {
        return Err(invalid(format!(
            "Workspace is no longer a directory at its registered path {}",
            path.display()
        )));
    }
    let stat = rustix::fs::statvfs(path)
        .map_err(|err| io_error("Inspect filesystem at", path, err.into()))?;
    Ok(WorkspaceIdentity {
        dev: metadata.dev(),
        ino: metadata.ino(),
        fsid: fsid_from_statvfs(&stat),
    })
}

/// The on-disk project index.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registry {
    version: u32,
    /// Registered projects.
    pub projects: Vec<ProjectEntry>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            version: 1,
            projects: Vec::new(),
        }
    }
}

impl Registry {
    pub(crate) fn load(data: &Path) -> Result<Self, CoreError> {
        let path = data.join("registry.json");
        let Some(registry) = read_json::<Self>(&path)? else {
            return Ok(Self::default());
        };
        if registry.version != 1 {
            return Err(invalid(format!(
                "Unsupported registry.json version {}",
                registry.version
            )));
        }

        let (mut ids, mut names, mut paths) = (HashSet::new(), HashSet::new(), HashSet::new());
        for entry in &registry.projects {
            validate_name(&entry.name)?;
            if entry.id.len() != 8
                || !entry
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
                || entry.container_name != format!("phub-{}-{}", entry.name, entry.id)
                || !entry.workspace_path.is_absolute()
                || !ids.insert(&entry.id)
                || !names.insert(&entry.name)
                || !paths.insert(&entry.workspace_path)
            {
                return Err(invalid(format!(
                    "Invalid or duplicate project entry in {}",
                    path.display()
                )));
            }
        }
        Ok(registry)
    }

    pub(crate) fn save(&self, data: &Path) -> Result<(), CoreError> {
        write_json(&data.join("registry.json"), self)
    }

    /// Refresh the stored workspace identity for the project matching `id`.
    ///
    /// # Errors
    /// Returns an error if no project has `id` or if refreshing its workspace identity fails.
    pub fn refresh_workspace_identity(&mut self, id: &str) -> Result<bool, CoreError> {
        let entry = self
            .projects
            .iter_mut()
            .find(|entry| entry.id == id)
            .ok_or_else(|| invalid(format!("Unknown project ID {id:?}")))?;
        entry.refresh_identity()
    }
}

pub(crate) fn data_directory(home: &Path) -> Result<PathBuf, CoreError> {
    let Some(dir) = env::var_os("PROJECTHUB_DATA_DIR").map(PathBuf::from) else {
        return Ok(home.join(".local/share/projecthub"));
    };
    if !dir.is_absolute() {
        return Err(invalid("PROJECTHUB_DATA_DIR must be an absolute path"));
    }
    Ok(dir)
}

pub(crate) fn private_dir(path: &Path) -> Result<(), CoreError> {
    fs::DirBuilder::new()
        .mode(0o700)
        .create(path)
        .or_else(|err| {
            if err.kind() != io::ErrorKind::AlreadyExists {
                return Err(err);
            }
            let metadata = fs::symlink_metadata(path)?;
            if metadata.is_dir()
                && metadata.uid() == rustix::process::geteuid().as_raw()
                && metadata.mode() & 0o077 == 0
            {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Expected a user-owned directory with private permissions (0700)",
                ))
            }
        })
        .map_err(|err| io_error("Open state directory", path, err))
}

pub(crate) fn lock_registry(data: &Path) -> Result<File, CoreError> {
    let path = data.join("registry.lock");
    let lock = open_lock(&path)?;
    lock.lock()
        .map_err(|err| io_error("Lock registry", &path, err))?;
    Ok(lock)
}

pub(crate) fn open_lock(path: &Path) -> Result<File, CoreError> {
    use rustix::fs::{Mode, OFlags, open};

    open(
        path,
        OFlags::CREATE | OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .map(File::from)
    .map_err(|err| io_error("Open lock", path, err.into()))
}

pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, CoreError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(io_error("Read", path, err)),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|source| CoreError::Json {
            path: path.to_owned(),
            source,
        })
}

pub(crate) fn write_json(path: &Path, data: &impl Serialize) -> Result<(), CoreError> {
    let bytes = serde_json::to_vec_pretty(data).map_err(|source| CoreError::Json {
        path: path.to_owned(),
        source,
    })?;
    write_bytes(path, &bytes, 0o600)
}

pub(crate) fn write_bytes(path: &Path, bytes: &[u8], mode: u32) -> Result<(), CoreError> {
    stage_bytes(path, bytes, mode, "tmp")?
        .persist(path)
        .map_err(|err| io_error("Replace", path, err.error))?;
    sync_parent(path)
}

pub(crate) fn write_bytes_if_unchanged(
    path: &Path,
    bytes: &[u8],
    mode: u32,
    original: Option<&str>,
) -> Result<Option<PathBuf>, CoreError> {
    let staged = stage_bytes(path, bytes, mode, "phub-previous")?;
    let Some(original) = original else {
        staged
            .persist_noclobber(path)
            .map_err(|err| io_error("Create", path, err.error))?;
        sync_parent(path)?;
        return Ok(None);
    };

    let generated = staged
        .as_file()
        .metadata()
        .map_err(|err| io_error("Inspect pending edit for", path, err))?;
    let mut exchanged = staged.into_temp_path();
    if !exchange_files(&exchanged, path)? {
        return persist_if_unchanged(path, exchanged, mode, original);
    }
    if file_matches(&exchanged, original.as_bytes(), mode).unwrap_or(false) {
        exchanged
            .close()
            .map_err(|err| io_error("Remove temporary backup for", path, err))?;
        sync_parent(path)?;
        return Ok(None);
    }

    // The exchange captures exactly what was present at replacement. Restore it if the
    // generated version is still current. A second concurrent edit must also be retained.
    let generated_at = |path: &Path| {
        fs::symlink_metadata(path)
            .is_ok_and(|meta| (meta.dev(), meta.ino()) == (generated.dev(), generated.ino()))
            && file_matches(path, bytes, mode).unwrap_or(false)
    };
    if generated_at(path)
        && exchange_files(&exchanged, path).is_ok_and(|exchanged_back| exchanged_back)
        && generated_at(&exchanged)
    {
        sync_parent(path)?;
        return Err(invalid(format!(
            "Retained the competing save at {}. Retry the ProjectHub update.",
            path.display()
        )));
    }
    exchanged.disable_cleanup(true);
    sync_parent(path)?;
    Err(invalid(format!(
        "{} changed during the update. A competing version is saved at {}.",
        path.display(),
        exchanged.display()
    )))
}

fn persist_if_unchanged(
    path: &Path,
    staged: tempfile::TempPath,
    mode: u32,
    original: &str,
) -> Result<Option<PathBuf>, CoreError> {
    match file_matches(path, original.as_bytes(), mode) {
        Ok(true) => {
            staged
                .persist(path)
                .map_err(|err| io_error("Replace", path, err.error))?;
            sync_parent(path)?;
            Ok(None)
        }
        Ok(false) => {
            drop(staged);
            Err(invalid(format!(
                "Retained the competing save at {}. Retry the ProjectHub update.",
                path.display()
            )))
        }
        Err(err) => Err(io_error("Inspect", path, err)),
    }
}

fn file_matches(path: &Path, bytes: &[u8], mode: u32) -> io::Result<bool> {
    let metadata = fs::symlink_metadata(path)?;
    Ok(metadata.is_file() && metadata.mode() & 0o777 == mode && fs::read(path)? == bytes)
}

fn exchange_files(left: &Path, right: &Path) -> Result<bool, CoreError> {
    use rustix::{
        fs::{CWD, RenameFlags, renameat_with},
        io::Errno,
    };
    match renameat_with(CWD, left, CWD, right, RenameFlags::EXCHANGE) {
        Ok(()) => Ok(true),
        Err(Errno::INVAL | Errno::NOSYS | Errno::NOTSUP) => Ok(false),
        Err(err) => Err(io_error("Exchange saved version at", right, err.into())),
    }
}

fn stage_bytes(
    path: &Path,
    bytes: &[u8],
    mode: u32,
    label: &str,
) -> Result<tempfile::NamedTempFile, CoreError> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("State file has no parent directory"))?;
    let prefix = format!(
        "{}.{label}.{}.",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("state"),
        std::process::id()
    );
    let mut tmp = tempfile::Builder::new()
        .prefix(&prefix)
        .tempfile_in(parent)
        .map_err(|err| io_error("Create temporary state for", path, err))?;
    tmp.write_all(bytes)
        .and_then(|()| {
            tmp.as_file()
                .set_permissions(fs::Permissions::from_mode(mode))
        })
        .and_then(|()| tmp.as_file().sync_all())
        .map_err(|err| io_error("Write temporary state for", path, err))?;
    Ok(tmp)
}

pub(crate) fn sync_parent(path: &Path) -> Result<(), CoreError> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("State file has no parent directory"))?;
    File::open(parent)
        .and_then(|dir| dir.sync_all())
        .map_err(|source| CoreError::StateSync {
            path: parent.to_owned(),
            source,
        })
}

pub(crate) fn find_workspace(directory: &Path) -> Result<Option<&Path>, CoreError> {
    for dir in directory.ancestors() {
        let config = dir.join(CONFIG_FILE);
        if config
            .try_exists()
            .map_err(|err| io_error("Find", &config, err))?
        {
            return Ok(Some(dir));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_writes_install_the_requested_modes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("launcher");
        for mode in [0o700, 0o644] {
            write_bytes(&file, b"data", mode).unwrap();
            assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, mode);
            assert_eq!(fs::read(&file).unwrap(), b"data");
        }
    }

    #[test]
    fn conditional_save_preserves_a_concurrent_creation_or_edit() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        write_bytes(&file, b"user save", 0o644).unwrap();
        for previous in [None, Some("old version")] {
            assert!(write_bytes_if_unchanged(&file, b"generated save", 0o644, previous).is_err());
            assert_eq!(fs::read(&file).unwrap(), b"user save");
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        }
        assert_eq!(
            write_bytes_if_unchanged(&file, b"merged save", 0o644, Some("user save")).unwrap(),
            None
        );
        assert_eq!(fs::read(&file).unwrap(), b"merged save");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn normal_edit_cleans_up_backup_and_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        write_bytes(&path, b"original", 0o644).unwrap();
        let result = write_bytes_if_unchanged(&path, b"merged", 0o644, Some("original")).unwrap();
        assert_eq!(result, None);
        assert_eq!(fs::read(&path).unwrap(), b"merged");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn fallback_replace_if_unchanged_handles_match_and_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        write_bytes(&path, b"original", 0o644).unwrap();

        let mismatch_staged = stage_bytes(&path, b"next", 0o644, "phub-previous")
            .unwrap()
            .into_temp_path();
        assert!(persist_if_unchanged(&path, mismatch_staged, 0o644, "stale").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);

        let match_staged = stage_bytes(&path, b"next", 0o644, "phub-previous")
            .unwrap()
            .into_temp_path();
        assert_eq!(
            persist_if_unchanged(&path, match_staged, 0o644, "original").unwrap(),
            None
        );
        assert_eq!(fs::read(&path).unwrap(), b"next");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn workspace_fsid_tolerates_dev_change_and_rejects_ino_or_fsid_change() {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let config = crate::templates::configure("drone", None, None).unwrap();
        let mut entry = ProjectEntry::new(&config, workspace.path().into(), &[]).unwrap();
        let actual = identity(workspace.path()).unwrap();
        assert_eq!(entry.workspace_identity, Some((actual.dev, actual.ino)));
        assert_eq!(entry.workspace_fsid, actual.fsid);

        // Save/load round-trip preserves workspace_fsid, and legacy JSON without it loads as None.
        let mut registry = Registry::default();
        registry.projects.push(entry.clone());
        registry.save(data.path()).unwrap();
        let loaded = Registry::load(data.path()).unwrap();
        assert_eq!(loaded.projects[0].workspace_fsid, entry.workspace_fsid);

        let reg_path = data.path().join("registry.json");
        let mut raw = read_json::<serde_json::Value>(&reg_path).unwrap().unwrap();
        raw["projects"][0]
            .as_object_mut()
            .unwrap()
            .remove("workspace_fsid");
        write_json(&reg_path, &raw).unwrap();
        let mut legacy = Registry::load(data.path()).unwrap();
        assert_eq!(legacy.projects[0].workspace_fsid, None);
        if actual.fsid.is_some() {
            assert!(legacy.projects[0].record_identity().unwrap());
            assert_eq!(legacy.projects[0].workspace_fsid, actual.fsid);
            assert!(!legacy.projects[0].record_identity().unwrap());
        }

        // Direct verify_identity checks covering fsid tolerance, inode/fsid mismatch, and fsid=0 fallback.
        let path = workspace.path();
        verify_identity(
            Some((100, 42)),
            Some(999),
            WorkspaceIdentity {
                dev: 200,
                ino: 42,
                fsid: Some(999),
            },
            path,
            true,
        )
        .unwrap();
        assert!(
            verify_identity(
                Some((100, 42)),
                Some(999),
                WorkspaceIdentity {
                    dev: 100,
                    ino: 43,
                    fsid: Some(999),
                },
                path,
                true,
            )
            .is_err()
        );
        assert!(
            verify_identity(
                Some((100, 42)),
                Some(999),
                WorkspaceIdentity {
                    dev: 100,
                    ino: 42,
                    fsid: Some(1000),
                },
                path,
                true,
            )
            .is_err()
        );
        verify_identity(
            Some((100, 42)),
            Some(999),
            WorkspaceIdentity {
                dev: 100,
                ino: 42,
                fsid: None,
            },
            path,
            true,
        )
        .unwrap();
        assert!(
            verify_identity(
                Some((100, 42)),
                Some(999),
                WorkspaceIdentity {
                    dev: 200,
                    ino: 42,
                    fsid: None,
                },
                path,
                true,
            )
            .is_err()
        );
        assert!(
            verify_identity(
                Some((100, 42)),
                None,
                WorkspaceIdentity {
                    dev: 200,
                    ino: 42,
                    fsid: Some(999),
                },
                path,
                true,
            )
            .is_err()
        );

        // verify_deletion_file accepts open directory handle and refresh_identity updates stale values.
        let dir_handle = File::open(workspace.path()).unwrap();
        entry
            .verify_deletion_file(workspace.path(), &dir_handle)
            .unwrap();
        entry.workspace_identity = Some((actual.dev.wrapping_add(1), actual.ino));
        entry.workspace_fsid = Some(actual.fsid.unwrap_or(1).wrapping_add(1));
        assert!(entry.verify_workspace().is_err());
        assert!(entry.refresh_identity().unwrap());
        entry.verify_workspace().unwrap();
        assert!(!entry.refresh_identity().unwrap());

        // Registry::refresh_workspace_identity refreshes by id and rejects symlinks.
        legacy.projects[0].workspace_identity = Some((0, 0));
        assert!(legacy.refresh_workspace_identity(&entry.id).unwrap());
        assert!(legacy.refresh_workspace_identity("00000000").is_err());

        let link_target = tempfile::tempdir().unwrap();
        let symlink_path = data.path().join("link-ws");
        std::os::unix::fs::symlink(link_target.path(), &symlink_path).unwrap();
        let mut symlink_entry = entry.clone();
        symlink_entry.workspace_path = symlink_path;
        assert!(symlink_entry.refresh_identity().is_err());
    }

    #[test]
    fn registry_atomic_replace_add_and_remove() {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let mut registry = Registry::load(data.path()).unwrap();
        let config = crate::templates::configure("drone", None, None).unwrap();
        registry
            .projects
            .push(ProjectEntry::new(&config, workspace.path().into(), &[]).unwrap());
        registry.save(data.path()).unwrap();
        let mut registry = Registry::load(data.path()).unwrap();
        assert_eq!(registry.projects[0].name, "drone");
        registry.projects.clear();
        registry.save(data.path()).unwrap();
        assert!(Registry::load(data.path()).unwrap().projects.is_empty());
        assert_eq!(fs::read_dir(data.path()).unwrap().count(), 1);
    }

    #[test]
    fn resolves_workspace_from_a_nested_directory() {
        let workspace = tempfile::tempdir().unwrap();
        let nested = workspace.path().join("src/deep");
        fs::create_dir_all(&nested).unwrap();
        crate::templates::configure("drone", None, None)
            .unwrap()
            .write_new(workspace.path())
            .unwrap();
        assert_eq!(find_workspace(&nested).unwrap(), Some(workspace.path()));
    }
}
