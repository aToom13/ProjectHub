//! Container snapshots and checksummed portable project archives.

mod acl;
mod bundle;
mod validate;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use self::{
    acl::{HostAcls, apply_host_acls, read_host_acls},
    bundle::{Bundle, hash_file, read_bundle, write_bundle},
    validate::{validate_images, validate_tree},
};
use super::{Hub, Recipe, canonical, exists, is_drifted, open_directory, rename_no_replace};
use crate::{
    config::{CONFIG_FILE, ProjectConfig},
    error::{CoreError, after_recovery, invalid, io_error},
    podman_spec::{mount_path, strings},
    registry::{
        ProjectEntry, Registry, lock_registry, open_lock, private_dir, read_json, write_json,
    },
    runner::CommandRunner,
};

const PIECES: [&str; 3] = ["images.tar", "workspace.tar", "data.tar"];
const ACLS_PART: &str = "host-acls.json";

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Seed {
    pub(super) main_image: String,
    pub(super) services: BTreeMap<String, String>,
    pub(super) build_hash: Option<String>,
    digest: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    retired: bool,
}

impl Seed {
    fn images(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.main_image.as_str()).chain(self.services.values().map(String::as_str))
    }
}

impl<R: CommandRunner> Hub<R> {
    /// Commit a project's writable container layer under a named snapshot tag.
    ///
    /// # Errors
    /// Returns project startup, snapshot collision or Podman commit errors.
    pub fn snapshot(
        &self,
        entry: &ProjectEntry,
        tag: Option<&str>,
        notify: impl Fn(&str),
    ) -> Result<String, CoreError> {
        let generated = Uuid::new_v4().simple().to_string();
        let tag = tag.unwrap_or(&generated[..12]);
        validate_tag(tag)?;
        let _lock = self.lock_project(entry)?;
        self.reconcile_apply_recovery(entry, true)?;
        let index = self.snapshot_index(entry);
        let mut tags: BTreeSet<String> = read_json(&index)?.unwrap_or_default();
        let image = snapshot_image(entry, tag);
        if self.image_exists(&image)? {
            return Err(invalid(format!(
                "Snapshot {tag:?} already exists for {}",
                entry.name
            )));
        }
        let config = self.load_config(entry)?;
        let container = if let Some(container) = self.inspect(entry)? {
            self.require_applied_root_policy(entry)?;
            if !self.meta(entry)?.is_some_and(|meta| meta.setup_completed) {
                return Err(invalid(
                    "Project setup is incomplete. Run phub shell to finish setup before taking a snapshot.",
                ));
            }
            container.id
        } else {
            self.ensure_started(entry, &config, &mut self.host()?, notify)?
        };
        private_dir(&self.data.join("snapshots"))?;
        tags.insert(tag.to_owned());
        write_json(&index, &tags)?;
        if let Err(err) = self.commit_image(&container, &image) {
            let recovery = self.remove_images([image.as_str()]).and_then(|()| {
                tags.remove(tag);
                write_json(&index, &tags)
            });
            return after_recovery(Err(err), recovery);
        }
        Ok(image)
    }

    /// Save the container state, images, workspace and isolated data in one archive.
    ///
    /// # Errors
    /// Returns configuration, image, archive or state-restoration errors. An existing output file is preserved.
    pub fn export_project(
        &self,
        entry: &ProjectEntry,
        output: &Path,
        tag: Option<&str>,
        notify: impl Fn(&str),
    ) -> Result<(), CoreError> {
        let _lock = self.lock_project(entry)?;
        self.reconcile_apply_recovery(entry, true)?;
        let config = self.load_config(entry)?;
        if fs::symlink_metadata(output).is_ok() {
            return Err(invalid(format!(
                "Archive already exists at {}",
                output.display()
            )));
        }
        let parent = output
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if !parent.is_dir() {
            return Err(invalid(format!(
                "Archive output directory does not exist: {}",
                parent.display()
            )));
        }
        let previous = self.inspect(entry)?;
        // Let older runtimes export a backup before applying the new fingerprint.
        // Their archives still validate against the original build hash.
        if previous.is_some() && is_drifted(self.meta(entry)?.as_ref(), &config, entry, true)? {
            return Err(invalid(
                "Run phub apply before exporting a changed configuration",
            ));
        }
        let selected_snapshot = if let Some(tag) = tag {
            validate_tag(tag)?;
            let image = snapshot_image(entry, tag);
            let snapshots: BTreeSet<String> =
                read_json(&self.snapshot_index(entry))?.unwrap_or_default();
            if !snapshots.contains(tag) || !self.image_exists(&image)? {
                return Err(invalid(format!(
                    "Snapshot {tag:?} does not exist for {}",
                    entry.name
                )));
            }
            Some(image)
        } else {
            None
        };
        let existed = previous.is_some();
        let (container, main_running) = if let Some(container) = previous {
            self.require_applied_root_policy(entry)?;
            if !self.meta(entry)?.is_some_and(|meta| meta.setup_completed) {
                return Err(invalid(
                    "Project setup is incomplete. Run phub shell to finish setup before exporting.",
                ));
            }
            let running = match container.state.status.as_str() {
                "running" => true,
                "created" | "initialized" | "configured" | "exited" | "stopped" => false,
                _ => {
                    return Err(invalid(
                        "Project container is paused or in transition. Stop it before exporting.",
                    ));
                }
            };
            (container.id, running)
        } else {
            (
                self.ensure_started(entry, &config, &mut self.host()?, &notify)?,
                true,
            )
        };
        let (pod, running) = if config.services.is_empty() {
            (
                None,
                main_running
                    .then(|| container.clone())
                    .into_iter()
                    .collect::<Vec<_>>(),
            )
        } else {
            let (pod, running) = self.pod_running_members(entry)?;
            (Some(pod), running)
        };
        let (kind, unit) = pod
            .as_deref()
            .map_or((None, container.as_str()), |pod| (Some("pod"), pod));
        let quiesced = if !running.is_empty() {
            self.stop_for_export(
                kind,
                unit,
                self.meta(entry)?.and_then(|meta| meta.task_stop_timeout),
            )
        } else {
            Ok(())
        };
        let result = quiesced.and_then(|()| {
            self.export_stopped(
                entry,
                &config,
                &container,
                output,
                selected_snapshot.as_deref(),
            )
        });
        if existed && !running.is_empty() {
            let mut args = vec!["start".to_owned()];
            args.extend(running);
            let resumed = self
                .capture(&args)
                .and_then(|out| out.checked("Restart project containers after export"))
                .map(|_| ());
            return match (result, resumed) {
                (Ok(()), Err(source)) => Err(CoreError::ExportRestart {
                    archive: output.to_owned(),
                    project: entry.name.clone(),
                    source: Box::new(source),
                }),
                (result, resumed) => after_recovery(result, resumed),
            };
        }
        result
    }

    fn export_stopped(
        &self,
        entry: &ProjectEntry,
        config: &ProjectConfig,
        container: &str,
        output: &Path,
        snapshot: Option<&str>,
    ) -> Result<(), CoreError> {
        let stage = tempfile::tempdir_in(&self.data)
            .map_err(|err| io_error("Stage project export in", &self.data, err))?;
        let transfer = Uuid::new_v4().simple().to_string();
        let main_image = transfer_image(&transfer, "main");
        let services = config
            .services
            .keys()
            .map(|name| {
                (
                    name.to_owned(),
                    transfer_image(&transfer, &format!("service-{name}")),
                )
            })
            .collect();
        let seed = Seed {
            main_image,
            services,
            build_hash: self.meta(entry)?.and_then(|meta| meta.build_hash),
            digest: config.digest()?,
            retired: false,
        };
        let mut manifest = Bundle {
            version: 2,
            transfer,
            seed,
            files: BTreeMap::new(),
        };
        let result = (|| {
            let seed = &manifest.seed;
            if let Some(snapshot) = snapshot {
                self.capture(&strings(["tag", "--", snapshot, &seed.main_image]))?
                    .checked("Tag snapshot for export")?;
            } else {
                self.commit_image(container, &seed.main_image)?;
            }
            for (service, image) in &seed.services {
                let alternate = self.meta(entry)?.is_some_and(|meta| meta.alternate);
                let name = format!(
                    "{}{service}",
                    super::services::service_prefix(entry, alternate)
                );
                let service = self.inspect_owned(entry, &name)?;
                self.commit_image(&service.id, image)?;
            }
            let mut args = strings([
                "save",
                "--format=docker-archive",
                "--multi-image-archive",
                "--output",
                mount_path(&stage.path().join(PIECES[0]))?,
                "--",
            ])
            .to_vec();
            args.extend(seed.images().map(str::to_owned));
            self.capture(&args)?.checked("Save project images")?;
            self.pack_tree(&entry.workspace_path, &stage.path().join(PIECES[1]), &["."])?;
            let env = self.env_dir(entry);
            let members = if env.join("volumes").is_dir() {
                &["home", "volumes"][..]
            } else {
                &["home"][..]
            };
            self.pack_tree(&env, &stage.path().join(PIECES[2]), members)?;
            let workspace = validate_tree(&stage.path().join(PIECES[1]), false)?;
            let isolated = validate_tree(&stage.path().join(PIECES[2]), true)?;
            // The user namespace maps IDs outside its range to an overflow value. Keep the
            // host ACL for host-owned files so named ACL users survive export/import exactly.
            write_json(
                &stage.path().join(ACLS_PART),
                &HostAcls {
                    workspace: read_host_acls(&entry.workspace_path, &workspace)?,
                    isolated: read_host_acls(&env, &isolated)?,
                    workspace_fifos: self.read_fifo_links(&entry.workspace_path, &workspace)?,
                    isolated_fifos: self.read_fifo_links(&env, &isolated)?,
                },
            )?;
            manifest.files = PIECES
                .into_iter()
                .chain([ACLS_PART])
                .map(|name| Ok((name.to_owned(), hash_file(&stage.path().join(name))?)))
                .collect::<Result<_, CoreError>>()?;
            write_bundle(stage.path(), output, &manifest)
        })();
        after_recovery(result, self.remove_images(manifest.seed.images()))
    }

    /// Restore an export as a registered project in a new directory.
    ///
    /// # Errors
    /// Rejects invalid archives and existing project names, images or target paths.
    /// [`CoreError::ImportPublished`] means the workspace and registration are available,
    /// but syncing the registry directory failed after persistence.
    pub fn import_project(
        &self,
        archive: &Path,
        destination: &Path,
    ) -> Result<ProjectEntry, CoreError> {
        let leaf = destination
            .file_name()
            .ok_or_else(|| invalid("Specify a new project directory"))?;
        let parent = canonical(
            destination
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        )?;
        let destination = parent.join(leaf);
        self.check_workspace_path(&destination)?;
        if fs::symlink_metadata(&destination).is_ok() {
            return Err(invalid("Import destination already exists"));
        }
        let incoming = tempfile::tempdir_in(&self.data)
            .map_err(|err| io_error("Stage archive in", &self.data, err))?;
        let manifest = read_bundle(archive, incoming.path())?;
        validate_images(&incoming.path().join(PIECES[0]), &manifest.seed)?;
        let data_archive = incoming.path().join(PIECES[2]);
        let source_archive = incoming.path().join(PIECES[1]);
        let source_files = validate_tree(&source_archive, false)?;
        let isolated_files = validate_tree(&data_archive, true)?;
        let acls = read_json::<HostAcls>(&incoming.path().join(ACLS_PART))?;
        let workspace_stage = tempfile::tempdir_in(&parent)
            .map_err(|err| io_error("Stage workspace in", &parent, err))?;
        let workspace = workspace_stage.path().join("workspace");
        fs::create_dir(&workspace)
            .map_err(|err| io_error("Create staged workspace", &workspace, err))?;
        let environments = self.data.join("envs");
        private_dir(&environments)?;
        let data_stage = tempfile::tempdir_in(&environments)
            .map_err(|err| io_error("Stage isolated data in", &environments, err))?;
        let data = data_stage.path().join("data");
        private_dir(&data)?;
        let imported = (|| {
            self.unpack_tree(&source_archive, &workspace)?;
            if let Some(acls) = &acls {
                apply_host_acls(&workspace, &source_files, &acls.workspace)?;
                self.restore_fifo_links(&workspace, &source_files, &acls.workspace_fifos)?;
            }
            let config_path = workspace.join(CONFIG_FILE);
            if !fs::symlink_metadata(&config_path).is_ok_and(|meta| meta.is_file()) {
                return Err(invalid("Archive is missing a regular projecthub.yaml"));
            }
            let config = ProjectConfig::load(&workspace)?;
            if config.digest()? != manifest.seed.digest
                || config.services.keys().ne(manifest.seed.services.keys())
                || match &config.build {
                    Some(build) => !Recipe::matches_saved(
                        &workspace,
                        build,
                        manifest.seed.build_hash.as_deref(),
                        true,
                    )?,
                    None => manifest.seed.build_hash.is_some(),
                }
            {
                return Err(invalid(
                    "Archived configuration does not match the image manifest",
                ));
            }
            self.check_registration(&Registry::load(&self.data)?, &config.name, &destination)?;
            self.unpack_tree(&data_archive, &data)?;
            if let Some(acls) = &acls {
                apply_host_acls(&data, &isolated_files, &acls.isolated)?;
                self.restore_fifo_links(&data, &isolated_files, &acls.isolated_fifos)?;
            }
            private_dir(&data.join("home"))?;
            let _transfer_lock = self.lock_transfer(&manifest.transfer)?;
            for image in manifest.seed.images() {
                if self.image_exists(image)? {
                    return Err(invalid(format!(
                        "An imported image already exists: {image}"
                    )));
                }
            }
            let result = self
                .capture(&strings([
                    "load",
                    "--input",
                    mount_path(&incoming.path().join(PIECES[0]))?,
                ]))
                .and_then(|out| out.checked("Load project images"))
                .and_then(|_| {
                    self.install_import(&workspace, &data, &destination, &config, &manifest.seed)
                });
            match result {
                Ok(entry) => Ok(entry),
                Err(err @ CoreError::ImportPublished { .. }) => Err(err),
                Err(err) => after_recovery(Err(err), self.remove_images(manifest.seed.images())),
            }
        })();
        // Rootless namespace owners may differ from the current user's UID.
        if let Err(err) = imported {
            let home_cleanup = self.remove_tree(&data);
            let workspace_cleanup = self.remove_tree(&workspace);
            return after_recovery(Err(err), after_recovery(home_cleanup, workspace_cleanup));
        }
        imported
    }

    fn lock_transfer(&self, transfer: &str) -> Result<File, CoreError> {
        let info = self
            .capture(&strings(["info", "--format", "{{.Store.RunRoot}}"]))?
            .checked("Read Podman runtime storage")?;
        let runtime = Path::new(info.stdout.trim());
        if !runtime.is_absolute() {
            return Err(invalid("Podman returned an invalid runtime storage path"));
        }
        let locks = runtime.join("projecthub-import-locks");
        private_dir(&locks)?;
        let path = locks.join(transfer);
        let lock = open_lock(&path)?;
        // Different PROJECTHUB_DATA_DIR values can share the same Podman image store.
        lock.lock()
            .map_err(|err| io_error("Lock archive import", &path, err))?;
        Ok(lock)
    }

    fn install_import(
        &self,
        workspace: &Path,
        data: &Path,
        destination: &Path,
        config: &ProjectConfig,
        seed: &Seed,
    ) -> Result<ProjectEntry, CoreError> {
        let _lock = lock_registry(&self.data)?;
        let mut registry = Registry::load(&self.data)?;
        self.check_registration(&registry, &config.name, destination)?;
        private_dir(&self.data.join("imports"))?;
        let original = open_directory(workspace)?;
        rename_no_replace(workspace, destination)?;
        let install = (|| {
            let entry = ProjectEntry::new(config, destination.to_owned(), &registry.projects)?;
            let env = self.env_dir(&entry);
            let seed_path = self.seed_path(&entry);
            rename_no_replace(data, &env)?;
            let rollback = || {
                let move_back = rename_no_replace(&env, data);
                let remove_seed = match fs::remove_file(&seed_path) {
                    Ok(()) => Ok(()),
                    Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                    Err(err) => Err(io_error("Remove import record", &seed_path, err)),
                };
                after_recovery(move_back, remove_seed)
            };
            if let Err(err) = write_json(&seed_path, seed) {
                return after_recovery(Err(err), rollback());
            }
            registry.projects.push(entry);
            if let Err(err) = registry.save(&self.data) {
                // Atomic persistence can report a directory sync error after publishing.
                if matches!(err, CoreError::StateSync { .. }) {
                    return Err(CoreError::ImportPublished {
                        workspace: destination.to_owned(),
                        source: Box::new(err),
                    });
                }
                return after_recovery(Err(err), rollback());
            }
            registry
                .projects
                .pop()
                .ok_or_else(|| invalid("Import registration is missing"))
        })();
        if let Err(err) = install {
            if matches!(err, CoreError::ImportPublished { .. }) {
                return Err(err);
            }
            let rollback = (|| {
                let placed = fs::symlink_metadata(destination)
                    .map_err(|err| io_error("Inspect imported workspace", destination, err))?;
                let original = original
                    .metadata()
                    .map_err(|err| io_error("Inspect staged workspace", workspace, err))?;
                if !placed.is_dir()
                    || (placed.dev(), placed.ino()) != (original.dev(), original.ino())
                {
                    return Err(invalid(
                        "Import workspace was moved or replaced during rollback",
                    ));
                }
                rename_no_replace(destination, workspace)
            })();
            return after_recovery(Err(err), rollback);
        }
        install
    }

    fn pack_tree(
        &self,
        directory: &Path,
        archive: &Path,
        members: &[&str],
    ) -> Result<(), CoreError> {
        let mut args = strings([
            "unshare",
            "tar",
            "--create",
            "--format=posix",
            "--numeric-owner",
            "--acls",
            "--xattrs",
            "--xattrs-include=user.*",
            "--one-file-system",
            "--file",
            mount_path(archive)?,
            "--directory",
            mount_path(directory)?,
            "--",
        ])
        .to_vec();
        args.extend(members.iter().map(|name| (*name).to_owned()));
        self.capture(&args)?.checked("Archive project files")?;
        Ok(())
    }

    fn unpack_tree(&self, archive: &Path, directory: &Path) -> Result<(), CoreError> {
        self.capture(&strings([
            "unshare",
            "tar",
            "--extract",
            "--numeric-owner",
            "--same-owner",
            "--same-permissions",
            "--acls",
            "--xattrs",
            "--xattrs-include=user.*",
            "--keep-old-files",
            "--delay-directory-restore",
            "--file",
            mount_path(archive)?,
            "--directory",
            mount_path(directory)?,
        ]))?
        .checked("Restore project files")?;
        Ok(())
    }

    fn stop_for_export(
        &self,
        kind: Option<&str>,
        id: &str,
        timeout: Option<u16>,
    ) -> Result<(), CoreError> {
        let args = super::stop_args(kind, id, timeout);
        self.capture(&args)?.checked("Stop project for export")?;
        Ok(())
    }

    fn commit_image(&self, container: &str, tag: &str) -> Result<(), CoreError> {
        // Squash preserves guest UIDs when committing a stopped keep-id container.
        let output = self
            .capture(&strings(["commit", "--squash", "--", container, tag]))?
            .checked("Commit container image")?;
        if output.stdout.trim().is_empty() {
            return Err(invalid("Podman commit returned no image ID"));
        }
        Ok(())
    }

    fn image_exists(&self, image: &str) -> Result<bool, CoreError> {
        let output = self.capture(&strings(["image", "exists", "--", image]))?;
        if output.exit_code == 1 {
            return Ok(false);
        }
        output.checked("Check image existence")?;
        Ok(true)
    }

    fn remove_images<'a>(
        &self,
        images: impl IntoIterator<Item = &'a str>,
    ) -> Result<(), CoreError> {
        let mut first = Ok(());
        for image in images {
            let result = (|| {
                if self.image_exists(image)? {
                    self.capture(&strings(["rmi", "--", image]))?
                        .checked("Remove project image")?;
                }
                Ok(())
            })();
            if first.is_ok() {
                first = result;
            }
        }
        first
    }

    fn snapshot_index(&self, entry: &ProjectEntry) -> PathBuf {
        self.data.join("snapshots").join(&entry.id)
    }

    fn seed_path(&self, entry: &ProjectEntry) -> PathBuf {
        self.data.join("imports").join(&entry.id)
    }

    pub(super) fn seed(
        &self,
        entry: &ProjectEntry,
        config: &ProjectConfig,
    ) -> Result<Option<Seed>, CoreError> {
        let Some(seed) = read_json::<Seed>(&self.seed_path(entry))? else {
            return Ok(None);
        };
        if seed.retired || seed.digest != config.digest()? {
            return Ok(None);
        }
        if let Some(build) = &config.build
            && !Recipe::matches_saved(
                &entry.workspace_path,
                build,
                seed.build_hash.as_deref(),
                true,
            )?
        {
            return Ok(None);
        }
        for image in seed.images() {
            if !self.image_exists(image)? {
                return Err(invalid(format!(
                    "Imported image {image} is missing; restore the archive or run phub apply"
                )));
            }
        }
        Ok(Some(seed))
    }

    pub(super) fn retire_seed(&self, entry: &ProjectEntry) -> Result<(), CoreError> {
        let path = self.seed_path(entry);
        if let Some(mut seed) = read_json::<Seed>(&path)?
            && !seed.retired
        {
            seed.retired = true;
            write_json(&path, &seed)?;
        }
        Ok(())
    }

    pub(super) fn remove_snapshot_state(&self, entry: &ProjectEntry) -> Result<(), CoreError> {
        let index = self.snapshot_index(entry);
        if let Some(tags) = read_json::<BTreeSet<String>>(&index)? {
            for tag in &tags {
                validate_tag(tag)?;
                self.remove_images([snapshot_image(entry, tag).as_str()])?;
            }
            fs::remove_file(&index)
                .map_err(|err| io_error("Remove snapshot index", &index, err))?;
        }
        let path = self.seed_path(entry);
        if exists(&path)? {
            if let Some(seed) = read_json::<Seed>(&path)? {
                self.remove_images(seed.images())?;
            }
            fs::remove_file(&path).map_err(|err| io_error("Remove import record", &path, err))?;
        }
        Ok(())
    }
}

fn validate_tag(tag: &str) -> Result<(), CoreError> {
    if tag.is_empty()
        || tag.len() > 100
        || tag.starts_with(['.', '-'])
        || !tag
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
    {
        return Err(invalid(
            "Use a snapshot tag with letters, digits, dots, hyphens or underscores",
        ));
    }
    Ok(())
}

fn snapshot_image(entry: &ProjectEntry, tag: &str) -> String {
    format!("localhost/phub-snapshot-{}:{tag}", entry.id)
}

fn transfer_image(transfer: &str, tag: &str) -> String {
    format!("localhost/phub-transfer-{transfer}:{tag}")
}

fn open(path: &Path) -> Result<File, CoreError> {
    File::open(path).map_err(|err| io_error("Open", path, err))
}
