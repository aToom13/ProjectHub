//! Container cleanup, environment removal and safe project deletion.

use std::{fs, io, os::unix::fs::MetadataExt, path::Path};

use super::{
    Hub, descriptor_path, exists, lstat_exists, open_directory, rename_no_replace,
    types::ApplyRecovery,
};
use crate::{
    build::image_tag,
    error::{CoreError, after_recovery, invalid, io_error},
    podman_spec::{mount_path, strings},
    registry::{ProjectEntry, lock_registry, private_dir, read_json},
    runner::CommandRunner,
};

impl<R: CommandRunner> Hub<R> {
    /// Remove runtime state while preserving the workspace.
    pub fn clean(&self, entry: &ProjectEntry) -> Result<(), CoreError> {
        self.clean_with_image(entry, false)
    }

    /// Reset an environment, optionally pruning its locally built image.
    ///
    /// # Errors
    /// Returns cleanup errors and retains the project registration for a retry.
    pub fn clean_with_image(
        &self,
        entry: &ProjectEntry,
        prune_image: bool,
    ) -> Result<(), CoreError> {
        let _lock = self.lock_project(entry)?;
        self.remove_environment(entry)?;
        if prune_image {
            self.remove_build(entry)?;
        }
        Ok(())
    }

    /// Remove the environment, workspace and registry entry.
    ///
    /// # Errors
    /// Refuses a changed or unverified workspace. A failed removal retains the registry
    /// entry so a later call can resume deletion.
    pub fn delete(&self, entry: &ProjectEntry) -> Result<(), CoreError> {
        let _lock = self.lock_project(entry)?;
        self.check_workspace_path(&entry.workspace_path)?;
        let workspace = &entry.workspace_path;
        let parent = workspace
            .parent()
            .ok_or_else(|| invalid("Workspace has no parent directory"))?;
        let staging = parent.join(format!(".phub-deleting-{}", entry.id));
        let pending = staging.join("workspace");
        let pending_exists = lstat_exists(&pending)?;
        let workspace_exists = lstat_exists(workspace)?;
        if pending_exists {
            private_dir(&staging)?;
            entry.verify_deletion_target(&pending)?;
        } else if workspace_exists {
            entry.verify_deletion_target(workspace)?;
        }

        self.remove_environment(entry)?;
        self.remove_build(entry)?;
        self.remove_snapshot_state(entry)?;
        self.delete_terminal_preferences(entry)?;
        if pending_exists || workspace_exists || lstat_exists(&staging)? {
            private_dir(&staging)?;
            let directory = open_directory(&staging)?;
            let anchored_pending = descriptor_path(&directory).join("workspace");
            let moved = !pending_exists && workspace_exists;
            if moved {
                rename_no_replace(workspace, &anchored_pending)?;
            }
            if moved || pending_exists {
                let checked = open_directory(&anchored_pending).and_then(|tree| {
                    entry.verify_deletion_file(&pending, &tree)?;
                    Ok(tree)
                });
                let tree = match checked {
                    Ok(tree) => tree,
                    Err(err) => {
                        let rollback = if moved {
                            rename_no_replace(&anchored_pending, workspace)
                                .and_then(|()| remove_empty_directory(&staging, &directory))
                        } else {
                            Ok(())
                        };
                        return after_recovery(Err(err), rollback);
                    }
                };
                self.remove_workspace_contents(&tree)?;
                remove_empty_directory(&anchored_pending, &tree)?;
            }
            remove_empty_directory(&staging, &directory)?;
        }
        let _registry_lock = lock_registry(&self.data)?;
        self.delete_root_policy(entry)?;
        let mut registry = self.check_registered(entry)?;
        registry
            .projects
            .retain(|registered| registered.id != entry.id);
        registry.save(&self.data)?;
        let lock = self.project_lock_path(entry);
        fs::remove_file(&lock).map_err(|err| io_error("Remove project lock", &lock, err))
    }

    pub(super) fn remove_runtime(&self, entry: &ProjectEntry) -> Result<(), CoreError> {
        let meta = self.meta(entry)?;
        let recovery: Option<ApplyRecovery> = read_json(&self.apply_recovery_path(entry))?;
        self.remove_runtime_slot(
            entry,
            meta.as_ref().is_some_and(|meta| meta.alternate),
            meta.is_some_and(|meta| meta.pod),
        )?;
        if let Some(recovery) = recovery {
            let alternate = !recovery.previous.alternate;
            self.remove_runtime_slot(entry, alternate, true)?;
            self.remove_runtime_slot(entry, recovery.previous.alternate, recovery.previous.pod)?;
        }
        Ok(())
    }

    pub(super) fn remove_runtime_slot(
        &self,
        entry: &ProjectEntry,
        alternate: bool,
        pod: bool,
    ) -> Result<(), CoreError> {
        if pod {
            self.remove_pod_slot(entry, alternate)?;
        }
        match self.inspect_slot(entry, alternate) {
            Ok(Some(container)) => {
                self.capture(&strings(["rm", "-f", "--ignore", &container.id]))?
                    .checked("Remove container")?;
            }
            Ok(None) => {}
            Err(CoreError::Execute { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
                if self.meta(entry)?.is_some() {
                    return Err(invalid(
                        "Podman is required to remove the project's previously created container",
                    ));
                }
            }
            Err(err) => return Err(err),
        }
        Ok(())
    }

    pub(super) fn remove_environment(&self, entry: &ProjectEntry) -> Result<(), CoreError> {
        if self
            .meta(entry)?
            .is_some_and(|meta| meta.task_gate.is_some())
        {
            self.stop_runtime(entry)?;
        }
        self.remove_runtime(entry)?;
        let dir = self.env_dir(entry);
        if !exists(&dir)? {
            return Ok(());
        }
        private_dir(&self.data.join("envs"))?;
        private_dir(&dir)?;
        self.remove_exports(entry)?;
        let removed = self
            .capture(&strings(["unshare", "rm", "-rf", "--", mount_path(&dir)?]))
            .and_then(|out| out.checked("Remove isolated home in Podman's user namespace"));
        if removed.is_err() || exists(&dir)? {
            self.remove_tree(&dir)
                .map_err(|err| removed.err().unwrap_or(err))?;
        }
        Ok(())
    }

    fn remove_workspace_contents(&self, directory: &fs::File) -> Result<(), CoreError> {
        let path = descriptor_path(directory);
        match remove_contents(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                // The user namespace cannot open the parent's /proc entry. Inherit the
                // directory as stdin so find and rm work inside the already verified inode.
                let args = strings([
                    "unshare",
                    "find",
                    "/proc/self/fd/0/.",
                    "-mindepth",
                    "1",
                    "-maxdepth",
                    "1",
                    "-exec",
                    "rm",
                    "-rf",
                    "--",
                    "{}",
                    "+",
                ]);
                self.runner
                    .run_capture_with_directory("podman", &args, directory)?
                    .checked("Remove workspace contents in Podman's user namespace")?;
                Ok(())
            }
            Err(err) => Err(io_error("Remove workspace contents in", &path, err)),
        }
    }

    pub(super) fn remove_tree(&self, path: &Path) -> Result<(), CoreError> {
        match fs::remove_dir_all(path) {
            Ok(()) => Ok(()),
            Err(err)
                if err.kind() == io::ErrorKind::NotFound
                    && fs::symlink_metadata(path)
                        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound) =>
            {
                Ok(())
            }
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                self.capture(&strings(["unshare", "rm", "-rf", "--", mount_path(path)?]))?
                    .checked("Remove files in Podman's user namespace")?;
                Ok(())
            }
            Err(err) => Err(io_error("Remove directory", path, err)),
        }
    }

    pub(super) fn remove_build(&self, entry: &ProjectEntry) -> Result<(), CoreError> {
        let marker = self.data.join("builds").join(&entry.id);
        if !exists(&marker)? {
            return Ok(());
        }
        let tag = image_tag(entry);
        if self.owned_build_exists(entry, &tag)? {
            self.capture(&strings(["rmi", "--", &tag]))?
                .checked("Remove local build image")?;
        }
        self.prune_builds(entry)?;
        fs::remove_file(&marker).map_err(|err| io_error("Remove image state", &marker, err))
    }
}

pub(super) fn remove_contents(path: &Path) -> io::Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn remove_empty_directory(path: &Path, directory: &fs::File) -> Result<(), CoreError> {
    let checked = directory
        .metadata()
        .map_err(|err| io_error("Read pinned directory at", path, err))?;
    let present =
        fs::symlink_metadata(path).map_err(|err| io_error("Read directory at", path, err))?;
    if !present.is_dir() || (present.dev(), present.ino()) != (checked.dev(), checked.ino()) {
        return Err(invalid(format!(
            "Directory was moved or replaced while deleting {}",
            path.display()
        )));
    }
    fs::remove_dir(path).map_err(|err| io_error("Remove empty directory", path, err))
}
