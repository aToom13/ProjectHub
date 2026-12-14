//! Container snapshots and checksummed portable project archives.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs::{self, File},
    io::{self, Read},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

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
const ACL_NAMES: [&str; 2] = ["system.posix_acl_access", "system.posix_acl_default"];

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HostAcls {
    workspace: Vec<FileAcl>,
    isolated: Vec<FileAcl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    workspace_fifos: Vec<FifoLink>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    isolated_fifos: Vec<FifoLink>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct FifoLink {
    path: Vec<u8>,
    target: Vec<u8>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct FileAcl {
    path: Vec<u8>,
    access: Option<Vec<u8>>,
    default: Option<Vec<u8>>,
}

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

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Bundle {
    version: u32,
    transfer: String,
    seed: Seed,
    files: BTreeMap<String, Part>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Part {
    size: u64,
    sha256: String,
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

    fn read_fifo_links(
        &self,
        root: &Path,
        entries: &BTreeMap<PathBuf, tar::EntryType>,
    ) -> Result<Vec<FifoLink>, CoreError> {
        let mut pipes = BTreeMap::<(u64, u64), &Path>::new();
        let mut links = Vec::new();
        for (relative, kind) in entries {
            if !kind.is_fifo() {
                continue;
            }
            let path = root.join(relative);
            let identity = match fs::symlink_metadata(&path) {
                Ok(meta) => (meta.dev(), meta.ino()),
                Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                    let out = self
                        .runner
                        .run_capture_os(
                            "podman",
                            &[
                                "unshare".into(),
                                "stat".into(),
                                "-c".into(),
                                "%d:%i".into(),
                                "--".into(),
                                path.into_os_string(),
                            ],
                        )?
                        .checked("Read FIFO identity")?;
                    out.stdout
                        .trim()
                        .split_once(':')
                        .and_then(|(dev, ino)| Some((dev.parse().ok()?, ino.parse().ok()?)))
                        .ok_or_else(|| invalid("Invalid FIFO identity returned by stat"))?
                }
                Err(err) => return Err(io_error("Inspect archived FIFO", &path, err)),
            };
            if let Some(target) = pipes.get(&identity) {
                links.push(FifoLink {
                    path: relative.as_os_str().as_bytes().to_vec(),
                    target: target.as_os_str().as_bytes().to_vec(),
                });
            } else {
                pipes.insert(identity, relative);
            }
        }
        Ok(links)
    }

    fn restore_fifo_links(
        &self,
        root: &Path,
        entries: &BTreeMap<PathBuf, tar::EntryType>,
        links: &[FifoLink],
    ) -> Result<(), CoreError> {
        let mut seen = BTreeSet::new();
        for link in links {
            let path = archive_file_path(&link.path)?;
            let target = archive_file_path(&link.target)?;
            if path == target
                || !seen.insert(path.clone())
                || [&path, &target]
                    .into_iter()
                    .any(|name| !entries.get(name).is_some_and(|kind| kind.is_fifo()))
            {
                return Err(invalid("Invalid archived FIFO hard link"));
            }
            self.runner
                .run_capture_os(
                    "podman",
                    &[
                        "unshare".into(),
                        "ln".into(),
                        "--force".into(),
                        "--no-dereference".into(),
                        "--".into(),
                        root.join(target).into_os_string(),
                        root.join(path).into_os_string(),
                    ],
                )?
                .checked("Restore FIFO hard link")?;
        }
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

fn hash_file(path: &Path) -> Result<Part, CoreError> {
    let mut file = open(path)?;
    let mut sha256 = Sha256::new();
    let size =
        io::copy(&mut file, &mut sha256).map_err(|err| io_error("Read and hash", path, err))?;
    Ok(Part {
        size,
        sha256: format!("{:x}", sha256.finalize()),
    })
}

fn open(path: &Path) -> Result<File, CoreError> {
    File::open(path).map_err(|err| io_error("Open", path, err))
}

fn write_bundle(stage: &Path, output: &Path, manifest: &Bundle) -> Result<(), CoreError> {
    let parent = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut outfile = tempfile::NamedTempFile::new_in(parent)
        .map_err(|err| io_error("Create temporary archive for", output, err))?;
    let archive_err = |err| io_error("Write compressed archive", output, err);
    let mut compressor =
        zstd::stream::write::Encoder::new(outfile.as_file_mut(), 3).map_err(archive_err)?;
    compressor.include_checksum(true).map_err(archive_err)?;
    let mut tar = tar::Builder::new(compressor);
    let serialized = serde_json::to_vec(manifest).map_err(|source| CoreError::Json {
        path: output.to_owned(),
        source,
    })?;
    let mut header = tar::Header::new_gnu();
    header.set_size(serialized.len() as u64);
    header.set_mode(0o600);
    tar.append_data(&mut header, "manifest.json", serialized.as_slice())
        .map_err(archive_err)?;
    for name in manifest.files.keys() {
        tar.append_path_with_name(stage.join(name), name)
            .map_err(archive_err)?;
    }
    tar.into_inner()
        .map_err(archive_err)?
        .finish()
        .map_err(archive_err)?;
    outfile.as_file().sync_all().map_err(archive_err)?;
    outfile
        .persist_noclobber(output)
        .map_err(|err| io_error("Install archive at", output, err.error))?;
    Ok(())
}

fn read_bundle(path: &Path, stage: &Path) -> Result<Bundle, CoreError> {
    let archive_err = |err| io_error("Read compressed archive", path, err);
    let decoder = zstd::stream::read::Decoder::new(open(path)?).map_err(archive_err)?;
    let mut tar = tar::Archive::new(decoder);
    let mut entries = tar.entries().map_err(archive_err)?;
    let entry = entries
        .next()
        .transpose()
        .map_err(archive_err)?
        .ok_or_else(|| invalid("Archive contains no manifest"))?;
    if !entry.header().entry_type().is_file()
        || entry.path().map_err(archive_err)?.as_ref() != Path::new("manifest.json")
        || entry.size() > 256 * 1024
    {
        return Err(invalid("Archive must begin with a valid manifest.json"));
    }
    let manifest: Bundle = serde_json::from_reader(entry).map_err(|source| CoreError::Json {
        path: path.to_owned(),
        source,
    })?;
    validate_manifest(&manifest)?;
    let mut found = BTreeSet::new();
    for item in entries {
        let mut item = item.map_err(archive_err)?;
        let name = item
            .path()
            .map_err(archive_err)?
            .to_str()
            .ok_or_else(|| invalid("Invalid archive member name"))?
            .to_owned();
        let part = manifest
            .files
            .get(&name)
            .ok_or_else(|| invalid(format!("Unexpected archive member {name:?}")))?;
        if !found.insert(name.clone())
            || !item.header().entry_type().is_file()
            || item.size() != part.size
        {
            return Err(invalid(format!("Invalid archive member {name:?}")));
        }
        let dest = stage.join(&name);
        let mut file =
            File::create_new(&dest).map_err(|err| io_error("Stage archive member", &dest, err))?;
        io::copy(&mut item, &mut file).map_err(archive_err)?;
        let actual = hash_file(&dest)?;
        if actual.size != part.size || actual.sha256 != part.sha256 {
            return Err(invalid(format!("Checksum mismatch in {name}")));
        }
    }
    if found.len() != manifest.files.len() {
        return Err(invalid("Archive is missing a required member"));
    }
    // Consume the frame checksum and reject data appended after the tar terminator.
    let mut tail = tar.into_inner();
    let mut buffer = [0; 8192];
    loop {
        let read = tail.read(&mut buffer).map_err(archive_err)?;
        if read == 0 {
            break;
        }
        if buffer[..read].iter().any(|byte| *byte != 0) {
            return Err(invalid("Unexpected data after the archive"));
        }
    }
    Ok(manifest)
}

fn validate_manifest(manifest: &Bundle) -> Result<(), CoreError> {
    let transfer = &manifest.transfer;
    let file_count = match manifest.version {
        1 => PIECES.len(),
        2 if manifest.files.contains_key(ACLS_PART) => PIECES.len() + 1,
        _ => return Err(invalid("Unsupported ProjectHub archive version")),
    };
    if manifest.seed.retired
        || transfer.len() != 32
        || !transfer.bytes().all(|c| c.is_ascii_hexdigit())
        || manifest.seed.main_image != transfer_image(transfer, "main")
        || manifest.files.len() != file_count
        || PIECES
            .iter()
            .any(|name| !manifest.files.contains_key(*name))
    {
        return Err(invalid("Invalid ProjectHub export manifest"));
    }
    for (name, image) in &manifest.seed.services {
        crate::config::validate_name(name)?;
        if *image != transfer_image(transfer, &format!("service-{name}")) {
            return Err(invalid("Invalid archived sidecar image reference"));
        }
    }
    Ok(())
}

fn validate_images(path: &Path, seed: &Seed) -> Result<(), CoreError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Image {
        repo_tags: Vec<String>,
    }
    let mut archive = tar::Archive::new(open(path)?);
    let archive_err = |err| io_error("Read OCI image archive", path, err);
    let mut entries = BTreeSet::new();
    let mut manifest = None;
    for entry in archive.entries_with_seek().map_err(archive_err)? {
        let entry = entry.map_err(archive_err)?;
        let member = normal_path(&entry.path().map_err(archive_err)?)?;
        if !entries.insert(member.clone()) {
            return Err(invalid("Duplicate file in OCI image archive"));
        }
        let kind = entry.header().entry_type();
        if kind.is_symlink() {
            let link = entry
                .link_name()
                .map_err(archive_err)?
                .ok_or_else(|| invalid("Missing OCI layer link"))?;
            let mut parts = link.components();
            // Podman writes legacy Docker layer links in HASH/layer.tar pointing to ../HASH.tar.
            if member.components().count() != 2
                || member.file_name().is_none_or(|name| name != "layer.tar")
                || !matches!((parts.next(), parts.next(), parts.next()),
                    (Some(Component::ParentDir), Some(Component::Normal(name)), None)
                        if Path::new(name).extension().is_some_and(|ext| ext == "tar"))
            {
                return Err(invalid("Unexpected link in OCI image archive"));
            }
        } else if !kind.is_file() && !kind.is_dir() {
            return Err(invalid("Unsupported file type in OCI image archive"));
        }
        if member != Path::new("manifest.json") {
            continue;
        }
        if !kind.is_file() || entry.size() > 1024 * 1024 {
            break;
        }
        manifest = Some(
            serde_json::from_reader::<_, Vec<Image>>(entry).map_err(|source| CoreError::Json {
                path: path.to_owned(),
                source,
            })?,
        );
    }
    let contents =
        manifest.ok_or_else(|| invalid("Archived OCI image manifest is missing or invalid"))?;
    let expected = seed.images().collect::<BTreeSet<_>>();
    let actual = contents
        .iter()
        .flat_map(|image| image.repo_tags.iter().map(String::as_str))
        .collect::<BTreeSet<_>>();
    if actual != expected {
        return Err(invalid(
            "Archived OCI image tags do not match the project manifest",
        ));
    }
    Ok(())
}

fn normal_path(path: &Path) -> Result<PathBuf, CoreError> {
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(name) => clean.push(name),
            Component::CurDir => {}
            _ => {
                return Err(invalid(format!(
                    "Unsafe path in archive: {}",
                    path.display()
                )));
            }
        }
    }
    Ok(clean)
}

fn validate_tree(
    path: &Path,
    isolated: bool,
) -> Result<BTreeMap<PathBuf, tar::EntryType>, CoreError> {
    let mut archive = tar::Archive::new(open(path)?);
    let archive_err = |err| io_error("Read exported files", path, err);
    let mut types = BTreeMap::new();
    let mut home = false;
    for entry in archive.entries_with_seek().map_err(archive_err)? {
        let entry = entry.map_err(archive_err)?;
        let kind = entry.header().entry_type();
        let path = normal_path(&entry.path().map_err(archive_err)?)?;
        if !(kind.is_file()
            || kind.is_dir()
            || kind.is_symlink()
            || kind.is_hard_link()
            || kind.is_fifo())
            || (path.as_os_str().is_empty() && !kind.is_dir())
        {
            return Err(invalid(format!(
                "Unsupported archived entry at {}",
                path.display()
            )));
        }
        if isolated {
            let top = path.components().next().map(|part| part.as_os_str());
            if !matches!(top.and_then(|name| name.to_str()), Some("home" | "volumes"))
                || (path.components().count() == 1 && !kind.is_dir())
            {
                return Err(invalid(format!(
                    "Unexpected isolated path {}",
                    path.display()
                )));
            }
            home |= path == Path::new("home");
        }
        if kind.is_hard_link() {
            let link = entry
                .link_name()
                .map_err(archive_err)?
                .ok_or_else(|| invalid("Missing hard link target"))?;
            let link = normal_path(&link)?;
            if !types.get(&link).is_some_and(|kind: &tar::EntryType| {
                kind.is_file() || kind.is_hard_link() || kind.is_fifo()
            }) {
                return Err(invalid(
                    "Archive hard link must target an earlier regular file",
                ));
            }
        }
        if types.insert(path, kind).is_some() {
            return Err(invalid("Duplicate archive file path"));
        }
    }
    if isolated && !home {
        return Err(invalid("Archive is missing its isolated home"));
    }
    for path in types.keys() {
        for ancestor in path.ancestors().skip(1) {
            if types.get(ancestor).is_some_and(|kind| !kind.is_dir()) {
                return Err(invalid(format!(
                    "Archive path crosses a non-directory: {}",
                    path.display()
                )));
            }
        }
    }
    Ok(types)
}

fn read_host_acls(
    root: &Path,
    entries: &BTreeMap<PathBuf, tar::EntryType>,
) -> Result<Vec<FileAcl>, CoreError> {
    let uid = rustix::process::geteuid().as_raw();
    let mut acls = Vec::new();
    for (relative, kind) in entries {
        if kind.is_symlink() {
            continue;
        }
        let path = root.join(relative);
        match fs::symlink_metadata(&path) {
            Ok(meta) if !meta.is_symlink() && meta.uid() == uid => {}
            Ok(_) => continue,
            // Subordinate-owned paths are already covered by GNU tar inside the user namespace.
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => continue,
            Err(err) => return Err(io_error("Inspect ACL owner", &path, err)),
        }
        let [access, default] = ACL_NAMES.map(|name| read_acl(&path, name));
        let (access, default) = (access?, default?);
        if access.is_some() || default.is_some() {
            acls.push(FileAcl {
                path: relative.as_os_str().as_bytes().to_vec(),
                access,
                default,
            });
        }
    }
    Ok(acls)
}

fn read_acl(path: &Path, name: &str) -> Result<Option<Vec<u8>>, CoreError> {
    use rustix::io::Errno;
    let size = match rustix::fs::lgetxattr_query(path, name) {
        Ok(size) => size,
        Err(Errno::NODATA | Errno::NOTSUP) => return Ok(None),
        Err(err) => return Err(io_error("Read ACL size", path, err.into())),
    };
    let mut bytes = vec![0; size];
    let used = rustix::fs::lgetxattr(path, name, bytes.as_mut_slice())
        .map_err(|err| io_error("Read ACL", path, err.into()))?;
    bytes.truncate(used);
    Ok(Some(bytes))
}

fn apply_host_acls(
    root: &Path,
    entries: &BTreeMap<PathBuf, tar::EntryType>,
    acls: &[FileAcl],
) -> Result<(), CoreError> {
    let mut seen = BTreeSet::new();
    for acl in acls {
        let relative = archive_file_path(&acl.path)?;
        if !seen.insert(relative.clone())
            || !entries
                .get(&relative)
                .is_some_and(|kind| !kind.is_symlink())
        {
            return Err(invalid(
                "Archive ACL does not reference a unique restored file",
            ));
        }
        let path = root.join(&relative);
        for (name, bytes) in ACL_NAMES.into_iter().zip([&acl.access, &acl.default]) {
            if let Some(bytes) = bytes {
                rustix::fs::lsetxattr(&path, name, bytes, rustix::fs::XattrFlags::empty())
                    .map_err(|err| io_error("Restore host ACL", &path, err.into()))?;
            }
        }
    }
    Ok(())
}

fn archive_file_path(raw: &[u8]) -> Result<PathBuf, CoreError> {
    let path = PathBuf::from(OsString::from_vec(raw.to_vec()));
    if normal_path(&path)? == path {
        Ok(path)
    } else {
        Err(invalid("Invalid archived file metadata path"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_rejects_files_beneath_symlinks() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("unsafe.tar");
        let mut tar = tar::Builder::new(File::create(&path).unwrap());
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        tar.append_link(&mut header, "jump", "/tmp").unwrap();
        let mut header = tar::Header::new_gnu();
        header.set_size(3);
        tar.append_data(&mut header, "jump/file", b"abc".as_slice())
            .unwrap();
        tar.finish().unwrap();
        assert!(
            validate_tree(&path, false)
                .unwrap_err()
                .to_string()
                .contains("non-directory")
        );
    }
}
