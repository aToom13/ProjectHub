//! Container creation, startup, command execution, runtime apply and recovery.

use std::{
    env, fs, io,
    os::unix::fs::FileTypeExt,
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};

use super::snapshot::Seed;
use super::{
    Hub, exists, identity, is_drifted, parse_output, runtime_name, stop_args,
    types::{ApplyRecovery, Meta, PreparedImage},
};
use crate::{
    build::{Recipe, image_tag},
    config::{IpcMode, NetworkMode, ProjectConfig, edit_config},
    error::{CoreError, after_recovery, invalid, io_error},
    podman_spec::{SHELL, create_args, exec_args, mount_path, root_setup_args, strings, with_ros},
    probe::{HostEnvironment, prepare_xauthority},
    provisioning::python_setup,
    registry::{ProjectEntry, Registry, open_lock, private_dir, read_json, write_json},
    runner::CommandRunner,
    tasks,
    templates::PYTHON_SETUP,
};

impl<R: CommandRunner> Hub<R> {
    /// Start a registered project and run its first-start setup, if pending.
    pub fn start(&self, entry: &ProjectEntry, notify: impl Fn(&str)) -> Result<(), CoreError> {
        let _lock = self.lock_project(entry)?;
        self.reconcile_apply_recovery(entry, true)?;
        self.ensure_started(entry, &self.load_config(entry)?, &mut self.host()?, notify)?;
        Ok(())
    }

    /// Run an interactive Bash or POSIX shell.
    pub fn shell(
        &self,
        entry: &ProjectEntry,
        root: bool,
        notify: impl Fn(&str),
    ) -> Result<i32, CoreError> {
        self.interactive_shell(entry, root, false, None, notify)
    }

    /// Run the interactive shell inside the dashboard's managed terminal.
    pub fn dashboard_shell(
        &self,
        entry: &ProjectEntry,
        root: bool,
        notify: impl Fn(&str),
    ) -> Result<i32, CoreError> {
        self.interactive_shell(entry, root, true, None, notify)
    }

    /// Run the interactive dashboard shell with a per-session control token.
    pub fn dashboard_shell_with_token(
        &self,
        entry: &ProjectEntry,
        root: bool,
        control_token: &str,
        notify: impl Fn(&str),
    ) -> Result<i32, CoreError> {
        validate_control_token(control_token)?;
        self.interactive_shell(entry, root, true, Some(control_token), notify)
    }

    fn interactive_shell(
        &self,
        entry: &ProjectEntry,
        root: bool,
        dashboard: bool,
        control_token: Option<&str>,
        notify: impl Fn(&str),
    ) -> Result<i32, CoreError> {
        self.stream_command(
            entry,
            root,
            true,
            &strings([
                "/bin/sh",
                "-c",
                SHELL,
                "phub-shell",
                if dashboard { "dashboard" } else { "direct" },
            ]),
            notify,
            true,
            control_token,
        )
    }

    /// Run a command with streams forwarded from the calling terminal or pipeline.
    pub fn execute(
        &self,
        entry: &ProjectEntry,
        root: bool,
        tty: bool,
        command: &[String],
        notify: impl Fn(&str),
    ) -> Result<i32, CoreError> {
        self.stream_command(entry, root, tty, command, notify, false, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn stream_command(
        &self,
        entry: &ProjectEntry,
        root: bool,
        tty: bool,
        command: &[String],
        notify: impl Fn(&str),
        shell_tools: bool,
        control_token: Option<&str>,
    ) -> Result<i32, CoreError> {
        if command.is_empty() || command[0].is_empty() {
            return Err(invalid("Specify a command to run"));
        }
        if command[0].starts_with('-') {
            return Err(invalid("The command name cannot begin with '-'"));
        }
        if shell_tools {
            notify(&format!("Opening project {}…", entry.name));
        }
        let mut host = self.host()?;
        let (id, shell, protected) = {
            let _lock = self.lock_project(entry)?;
            self.reconcile_apply_recovery(entry, true)?;
            let config = self.load_config(entry)?;
            let id = self.ensure_runtime(entry, &config, &mut host, shell_tools, &notify)?;
            let shell = if shell_tools {
                let shell = if root {
                    super::terminal::Shell::Auto
                } else {
                    self.read_terminal_preferences(entry)?.shell
                };
                self.ensure_shell(&id, shell, &notify)?;
                if let Err(err) = self.ensure_fastfetch(&id, &notify) {
                    notify(&format!("Fastfetch unavailable: {err}"));
                }
                Some(shell)
            } else {
                None
            };
            let protected = root && self.has_root_password(entry)?;
            (id, shell, protected)
        };
        if protected && !tty {
            return Err(invalid(
                "Container root authentication requires a terminal. Open phub shell and use phub sudo.",
            ));
        }
        let mut args = exec_args(&id, &identity(&host, root && !protected), Some(tty), &host);
        let projects = if shell_tools {
            Registry::load(&self.data)?
                .projects
                .into_iter()
                .map(|entry| entry.name)
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            String::new()
        };
        if protected {
            args.extend(strings(["/usr/bin/sudo", "-H", "-u", "root", "--"]));
        }
        if shell_tools || root {
            args.push("/usr/bin/env".into());
            if root {
                args.extend(strings(["HOME=/root", "USER=root", "LOGNAME=root"]));
            }
            if shell_tools {
                if env::var_os("PROJECTHUB_TMUX").as_deref() == Some(std::ffi::OsStr::new("1")) {
                    args.push("PHUB_TMUX=1".into());
                }
                if let Some(token) = control_token {
                    args.push(format!("PHUB_CONTROL_TOKEN={token}"));
                }
                args.extend([
                    format!("PHUB_PROJECT={}", entry.name),
                    format!("PHUB_PROJECTS={projects}"),
                ]);
            }
        }
        with_ros(&mut args);
        args.extend_from_slice(command);
        if let Some(shell) = shell {
            args.push(shell.command().into());
        }
        self.runner.run_streaming("podman", &args)
    }

    /// Stop a running container while preserving its writable layer and isolated home.
    pub fn stop(&self, entry: &ProjectEntry) -> Result<(), CoreError> {
        let _lock = self.lock_project(entry)?;
        self.reconcile_apply_recovery(entry, false)?;
        self.stop_runtime(entry)
    }

    /// Enable a private GUI and isolated networking in the desired configuration.
    ///
    /// # Errors
    /// Returns validation or configuration write errors.
    pub fn enable_private_gui(
        &self,
        entry: &ProjectEntry,
        notify: impl Fn(&str),
    ) -> Result<(), CoreError> {
        let _lock = self.lock_project(entry)?;
        edit_config(entry, notify, |config, mapping| {
            if config.capabilities.virtual_gui && config.capabilities.ipc == IpcMode::Private {
                return Ok(());
            }
            config.capabilities.virtual_gui = true;
            config.capabilities.network = NetworkMode::Isolated;
            config.capabilities.ipc = IpcMode::Private;
            if mapping.get("capabilities").is_none() {
                mapping.set("capabilities", yaml_edit::YamlValue::mapping());
            }
            let capabilities = mapping
                .get_mapping("capabilities")
                .ok_or_else(|| invalid("capabilities must be an editable mapping"))?;
            capabilities.set("virtual_gui", true);
            capabilities.set("network", "isolated");
            capabilities.set("ipc", "private");
            Ok(())
        })
    }

    /// Start an opted-in project and install its guest GUI dependencies when needed.
    pub fn start_virtual_gui_container(
        &self,
        entry: &ProjectEntry,
        notify: impl Fn(&str),
    ) -> Result<String, CoreError> {
        let _lock = self.lock_project(entry)?;
        self.reconcile_apply_recovery(entry, true)?;
        let config = self.load_config(entry)?;
        if !config.capabilities.virtual_gui {
            return Err(invalid(
                "Enable capabilities.virtual_gui and set capabilities.network to isolated",
            ));
        }
        if let Some(container) = self.inspect(entry)? {
            container.require_virtual_gui()?;
        }
        let id = self.ensure_started(entry, &config, &mut self.host()?, notify)?;
        self.runner
            .run_progress(
                "podman",
                &root_setup_args(&id, include_str!("../virtual-gui-setup.sh")),
            )?
            .checked("Prepare virtual GUI dependencies")?;
        Ok(id)
    }

    /// Return the running container ID when the applied runtime has a private GUI mount.
    pub fn virtual_gui_container(&self, entry: &ProjectEntry) -> Result<String, CoreError> {
        let _lock = self.lock_project(entry)?;
        let container = self
            .inspect(entry)?
            .ok_or_else(|| invalid("Start the project GUI first"))?;
        container.require_virtual_gui()?;
        if container.state.status != "running" {
            return Err(invalid("Start the project GUI first"));
        }
        Ok(container.id)
    }

    pub(super) fn stop_runtime(&self, entry: &ProjectEntry) -> Result<(), CoreError> {
        let meta = self.meta(entry)?;
        let timeout = meta.as_ref().and_then(|meta| meta.task_stop_timeout);
        if meta.is_some_and(|meta| meta.pod)
            && let Some(pod) = self.pod_id(entry)?
        {
            self.capture(&stop_args(Some("pod"), &pod, timeout))?
                .checked("Stop project pod")?;
        } else if let Some(container) = self.inspect(entry)?
            && matches!(
                container.state.status.as_str(),
                "running" | "paused" | "stopping"
            )
        {
            self.capture(&stop_args(None, &container.id, timeout))?
                .checked("Stop container")?;
        }
        self.clear_virtual_gui_endpoints(entry)
    }

    /// Recreate the runtime from the YAML and Containerfile, retaining isolated files.
    ///
    /// # Errors
    /// Build and configuration failures detected before replacement leave the current runtime intact.
    /// A failed replacement restores the previous container and previously running pod members.
    /// Setup scripts can still modify shared workspace, home and service files.
    pub fn apply(&self, entry: &ProjectEntry, notify: impl Fn(&str)) -> Result<(), CoreError> {
        let _lock = self.lock_project(entry)?;
        self.reconcile_apply_recovery(entry, true)?;
        let config = self.load_config(entry)?;
        config.validate_runtime_architecture()?;
        tasks::check_timezones(&config.tasks)?;
        let mut host = self.host()?;
        check_devices(&config)?;
        let prepared = self.prepare_image(entry, &config, &notify)?;
        self.prepare_service_images(entry, &config, None, &notify)?;
        let previous = self.meta(entry)?;
        let alternate = previous.as_ref().is_some_and(|meta| meta.alternate);
        let mut recovery = match (previous, self.inspect(entry)?) {
            (Some(previous), Some(container)) => {
                let running = if previous.pod {
                    self.pod_running_members(entry)?.1
                } else {
                    match container.state.status.as_str() {
                        "running" => vec![container.id],
                        "created" | "configured" | "initialized" | "stopped" | "exited" => {
                            Vec::new()
                        }
                        _ => {
                            return Err(invalid(
                                "Stop the paused or transitioning project before applying",
                            ));
                        }
                    }
                };
                let recovery = ApplyRecovery {
                    previous,
                    running,
                    runtime_stopped: false,
                };
                write_json(&self.apply_recovery_path(entry), &recovery)?;
                Some(recovery)
            }
            _ => None,
        };
        let replacement = (|| {
            let target = if let Some(state) = recovery.as_mut() {
                self.stop_runtime(entry)?;
                state.runtime_stopped = true;
                let _ = write_json(&self.apply_recovery_path(entry), state);
                !alternate
            } else {
                self.remove_runtime(entry)?;
                alternate
            };
            let (id, meta) =
                self.create_runtime(entry, &config, &mut host, prepared, (None, target))?;
            self.start_runtime(entry, &config, &host, (&id, false, false), meta, &notify)
        })();
        if let Some(recovery) = recovery {
            let restored = self.finish_apply(entry, recovery, true);
            if replacement.is_err() && restored.is_ok() {
                notify(
                    "Restored the previous runtime. Restart any applications and shells that were open.",
                );
            }
            after_recovery(replacement, restored)?;
        } else if let Err(err) = replacement {
            return after_recovery(Err(err), self.stop_runtime(entry));
        }
        if let Err(err) = self.cleanup_builds(entry, &config) {
            notify(&format!("Could not prune superseded project builds: {err}"));
        }
        self.retire_seed(entry)
    }

    pub(super) fn apply_recovery_path(&self, entry: &ProjectEntry) -> PathBuf {
        self.env_dir(entry).join("apply-recovery.json")
    }

    pub(crate) fn reconcile_apply_recovery(
        &self,
        entry: &ProjectEntry,
        restart_previous: bool,
    ) -> Result<(), CoreError> {
        let Some(recovery) = read_json(&self.apply_recovery_path(entry))? else {
            return Ok(());
        };
        self.finish_apply(entry, recovery, restart_previous)
    }

    pub(super) fn finish_apply(
        &self,
        entry: &ProjectEntry,
        recovery: ApplyRecovery,
        restart_previous: bool,
    ) -> Result<(), CoreError> {
        let previous = recovery.previous.alternate;
        let path = self.apply_recovery_path(entry);
        let mut restart_result = Ok(());
        if self
            .meta(entry)?
            .is_some_and(|meta| meta.alternate != previous && meta.setup_completed)
        {
            self.remove_runtime_slot(entry, previous, recovery.previous.pod)?;
        } else {
            self.remove_runtime_slot(entry, !previous, true)?;
            if recovery.runtime_stopped {
                self.clear_virtual_gui_endpoints(entry)?;
            }
            write_json(&self.env_dir(entry).join("meta.json"), &recovery.previous)?;
            if restart_previous && recovery.runtime_stopped && !recovery.running.is_empty() {
                let mut args = vec!["start".to_owned()];
                args.extend(recovery.running);
                restart_result = self
                    .capture(&args)
                    .and_then(|out| out.checked("Restart the previous project runtime"))
                    .map(|_| ());
            }
        }
        // Once slots and meta.json are consistent, always clear apply-recovery.json so a
        // failed restart does not permanently lock clean/delete/stop/status/apply.
        let remove_result = match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(io_error("Remove apply recovery state", &path, err)),
        };
        after_recovery(restart_result, remove_result)
    }

    pub(super) fn clear_virtual_gui_endpoints(
        &self,
        entry: &ProjectEntry,
    ) -> Result<(), CoreError> {
        let path = self.env_dir(entry).join("gui");
        if !exists(&path)? {
            return Ok(());
        }
        let directory = super::open_directory(&path)?;
        for name in [
            "display",
            "ipc",
            "vnc",
            "control",
            "wayvncctl",
            "wayland-1",
            "wayland-1.lock",
        ] {
            match rustix::fs::unlinkat(&directory, name, rustix::fs::AtFlags::empty()) {
                Ok(()) | Err(rustix::io::Errno::NOENT) => {}
                Err(err) => {
                    return Err(io_error(
                        "Remove private GUI endpoint",
                        &path.join(name),
                        err.into(),
                    ));
                }
            }
        }
        Ok(())
    }

    pub(super) fn meta(&self, entry: &ProjectEntry) -> Result<Option<Meta>, CoreError> {
        let dir = self.env_dir(entry);
        if !exists(&dir)? {
            return Ok(None);
        }
        private_dir(&self.data.join("envs"))?;
        private_dir(&dir)?;
        read_json(&dir.join("meta.json"))
    }

    pub(super) fn ensure_image(
        &self,
        image: &str,
        notify: &impl Fn(&str),
    ) -> Result<(), CoreError> {
        let output = self.capture(&strings(["image", "exists", "--", image]))?;
        if output.exit_code == 1 {
            let started = std::time::Instant::now();
            notify(&format!("Pulling image {image}"));
            self.runner
                .run_progress("podman", &strings(["pull", "--retry=1", "--", image]))?
                .checked("Pull image")?;
            notify(&format!(
                "Image {image} ready in {:.1}s",
                started.elapsed().as_secs_f64()
            ));
        } else {
            output.checked("Check local image")?;
        }
        Ok(())
    }

    fn prepare_image(
        &self,
        entry: &ProjectEntry,
        config: &ProjectConfig,
        notify: &impl Fn(&str),
    ) -> Result<PreparedImage, CoreError> {
        let Some(build) = &config.build else {
            let image = config
                .image
                .as_deref()
                .ok_or_else(|| invalid("Project has no image or build recipe"))?;
            self.ensure_image(image, notify)?;
            return Ok(PreparedImage {
                catalog_image: self.prepare_catalog_image(config, image, notify)?,
                ..PreparedImage::default()
            });
        };
        let recipe = Recipe::read(&entry.workspace_path, build)?;
        let ignore = recipe.ignore_file(&self.data)?;
        let tag = image_tag(entry);
        self.owned_build_exists(entry, &tag)?;
        private_dir(&self.data.join("builds"))?;
        write_json(&self.data.join("builds").join(&entry.id), &tag)?;
        notify(&format!("Building {tag}"));
        // Podman tracks COPY/ADD inputs and ignore rules when reusing cached layers.
        self.runner
            .run_progress("podman", &recipe.args(entry, build, ignore.path())?)?
            .checked("Build project image")?;
        Ok(PreparedImage {
            build_hash: Some(recipe.hash),
            ..PreparedImage::default()
        })
    }

    fn prepare_catalog_image(
        &self,
        config: &ProjectConfig,
        base: &str,
        notify: &impl Fn(&str),
    ) -> Result<Option<String>, CoreError> {
        let Some(provision) = config
            .provision
            .as_ref()
            .filter(|p| p.base.image().is_some())
        else {
            return Ok(None);
        };
        let Some(command) = provision.image_command() else {
            return Ok(None);
        };
        let base_id = self
            .capture(&strings([
                "image", "inspect", "--format", "{{.Id}}", "--", base,
            ]))?
            .checked("Inspect catalog base image")?;
        let base_id = base_id.stdout.trim();
        let digest = base_id.strip_prefix("sha256:").unwrap_or(base_id);
        if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(invalid("Podman returned an invalid catalog base image ID"));
        }
        let run = serde_json::json!(["/bin/sh", "-c", command]);
        let containerfile = format!("FROM containers-storage:{base_id}\nUSER root\nRUN {run}\n");
        let key = format!("{:x}", Sha256::digest(&containerfile));
        let tag = format!("localhost/phub-catalog:{key}");
        let find = || self.capture(&strings(["image", "exists", "--", &tag]));
        // Use the application-wide lock directory so unrelated projects share one build.
        let locks = self.data.join("catalog-locks");
        private_dir(&locks)?;
        let lock_path = locks.join(&key);
        let lock = open_lock(&lock_path)?;
        lock.lock()
            .map_err(|err| io_error("Lock catalog image", &lock_path, err))?;
        let exists = find()?;
        if exists.exit_code == 1 {
            notify("Preparing reusable catalog image (downloading selected packages)");
            let stage = tempfile::tempdir_in(&self.data)
                .map_err(|err| io_error("Stage catalog build", &self.data, err))?;
            let recipe = stage.path().join("Containerfile");
            fs::write(&recipe, containerfile)
                .map_err(|err| io_error("Write catalog Containerfile", &recipe, err))?;
            let start = std::time::Instant::now();
            self.runner
                .run_progress(
                    "podman",
                    &strings([
                        "build",
                        "--pull=never",
                        "--tag",
                        &tag,
                        "--label",
                        &format!("projecthub.catalog.key={key}"),
                        "--file",
                        mount_path(&recipe)?,
                        "--",
                        mount_path(stage.path())?,
                    ]),
                )?
                .checked("Build catalog image")?;
            notify(&format!(
                "Catalog image prepared in {:.1}s",
                start.elapsed().as_secs_f64()
            ));
        } else {
            exists.checked("Check catalog image cache")?;
            notify("Using cached catalog image");
        }
        let label = self
            .capture(&strings([
                "image",
                "inspect",
                "--format",
                "{{index .Labels \"projecthub.catalog.key\"}}",
                "--",
                &tag,
            ]))?
            .checked("Inspect catalog image cache")?;
        if label.stdout.trim() != key {
            return Err(invalid(format!(
                "Catalog cache tag {tag} is occupied by a different image"
            )));
        }
        Ok(Some(tag))
    }

    pub(super) fn owned_build_exists(
        &self,
        entry: &ProjectEntry,
        tag: &str,
    ) -> Result<bool, CoreError> {
        let exists = self.capture(&strings(["image", "exists", "--", tag]))?;
        if exists.exit_code == 1 {
            return Ok(false);
        }
        exists.checked("Check project build image")?;
        let output = self
            .capture(&strings([
                "image",
                "inspect",
                "--format",
                "{{json .Labels}}",
                "--",
                tag,
            ]))?
            .checked("Inspect project build image")?;
        let labels: Option<std::collections::BTreeMap<String, String>> =
            parse_output(output.stdout.trim(), "podman image inspect labels")?;
        let labels = labels.unwrap_or_default();
        if labels.get("projecthub.build.owner") != Some(&entry.id) {
            return Err(invalid(format!("Image {tag} is not owned by this project")));
        }
        Ok(true)
    }

    pub(super) fn prune_builds(&self, entry: &ProjectEntry) -> Result<(), CoreError> {
        self.capture(&strings([
            "image",
            "prune",
            "--force",
            "--filter",
            &format!("label=projecthub.build.owner={}", entry.id),
        ]))?
        .checked("Prune superseded project builds")?;
        Ok(())
    }

    pub(super) fn cleanup_builds(
        &self,
        entry: &ProjectEntry,
        config: &ProjectConfig,
    ) -> Result<(), CoreError> {
        if config.build.is_some() {
            self.prune_builds(entry)
        } else if config.image.as_deref() != Some(&image_tag(entry)) {
            self.remove_build(entry)
        } else {
            Ok(())
        }
    }

    pub(super) fn ensure_started(
        &self,
        entry: &ProjectEntry,
        config: &ProjectConfig,
        host: &mut HostEnvironment,
        notify: impl Fn(&str),
    ) -> Result<String, CoreError> {
        self.ensure_runtime(entry, config, host, false, notify)
    }

    pub(super) fn ensure_runtime(
        &self,
        entry: &ProjectEntry,
        config: &ProjectConfig,
        host: &mut HostEnvironment,
        interactive: bool,
        notify: impl Fn(&str),
    ) -> Result<String, CoreError> {
        config.validate_runtime_architecture()?;
        tasks::check_timezones(&config.tasks)?;
        check_devices(config)?;
        let (id, running, meta) = if let Some(container) = self.inspect(entry)? {
            let meta = self
                .meta(entry)?
                .ok_or_else(|| invalid("Missing container state; run phub apply to recreate it"))?;
            if is_drifted(Some(&meta), config, entry, !meta.setup_completed)? {
                const DRIFT: &str = "Project configuration or build context changed. Run phub apply to recreate the container and keep the isolated HOME.";
                if !meta.setup_completed {
                    return Err(invalid(format!("Setup is incomplete. {DRIFT}")));
                }
                notify(DRIFT);
            }
            (container.id, container.state.status == "running", meta)
        } else {
            let seed = self.seed(entry, config)?;
            let prepared = if let Some(seed) = &seed {
                PreparedImage {
                    build_hash: seed.build_hash.clone(),
                    ..PreparedImage::default()
                }
            } else {
                self.prepare_image(entry, config, &notify)?
            };
            self.prepare_service_images(entry, config, seed.as_ref(), &notify)?;
            if interactive {
                notify("Creating project container");
            }
            let alternate = self.meta(entry)?.is_some_and(|meta| meta.alternate);
            let (id, meta) =
                self.create_runtime(entry, config, host, prepared, (seed.as_ref(), alternate))?;
            if seed.is_none()
                && let Err(err) = self.cleanup_builds(entry, config)
            {
                notify(&format!("Could not prune superseded project builds: {err}"));
            }
            (id, false, meta)
        };
        self.start_runtime(
            entry,
            config,
            host,
            (&id, running, interactive),
            meta,
            notify,
        )?;
        Ok(id)
    }

    fn refresh_xauth(
        &self,
        entry: &ProjectEntry,
        config: &ProjectConfig,
        host: &mut HostEnvironment,
    ) -> Result<(), CoreError> {
        if config.capabilities.gui
            && !config.capabilities.virtual_gui
            && host.x11_socket_dir_exists
            && let (Some(source), Some(display)) = (&host.xauthority, &host.display)
        {
            let xauth_dir = self.env_dir(entry).join("xauth");
            private_dir(&xauth_dir)?;
            host.xauthority = Some(prepare_xauthority(
                source,
                display,
                &format!("phub-{}", config.name),
                &xauth_dir.join("xauthority"),
            )?);
        }
        Ok(())
    }

    fn create_runtime(
        &self,
        entry: &ProjectEntry,
        config: &ProjectConfig,
        host: &mut HostEnvironment,
        prepared: PreparedImage,
        (seed, alternate): (Option<&Seed>, bool),
    ) -> Result<(String, Meta), CoreError> {
        let home = self.prepare_home(entry)?;
        if config.capabilities.virtual_gui {
            private_dir(&self.env_dir(entry).join("gui"))?;
            self.clear_virtual_gui_endpoints(entry)?;
        } else {
            self.refresh_xauth(entry, config, host)?;
        }
        let meta = Meta {
            digest: config.digest()?,
            setup_completed: seed.is_some(),
            setup_next: 0,
            provision_completed: prepared.catalog_image.is_some(),
            build_hash: prepared.build_hash,
            pod: !config.services.is_empty(),
            alternate,
            task_gate: tasks::new_gate(config),
            task_stop_timeout: tasks::stop_timeout(&config.tasks),
        };
        if self
            .meta(entry)?
            .is_some_and(|previous| previous.pod && previous.alternate == alternate)
        {
            self.remove_pod(entry)?;
        }
        write_json(&self.env_dir(entry).join("meta.json"), &meta)?;
        let pod = self.create_pod(entry, config, seed)?;
        let mut runtime = entry.clone();
        runtime.container_name = runtime_name(entry, alternate);
        let created = create_args(
            config,
            &runtime,
            host,
            &home,
            (
                pod.as_deref(),
                seed.map(|seed| seed.main_image.as_str())
                    .or(prepared.catalog_image.as_deref()),
            ),
            meta.task_gate.as_deref(),
        )
        .and_then(|args| self.capture(&args))
        .and_then(|out| out.checked("Create container"))
        .and_then(|out| {
            let id = out.stdout.trim().to_owned();
            if id.is_empty() {
                Err(invalid("Podman did not return a container ID"))
            } else {
                Ok(id)
            }
        });
        if pod.is_some() && created.is_err() {
            return after_recovery(created, self.remove_pod(entry)).map(|id| (id, meta));
        }
        Ok((created?, meta))
    }

    fn start_runtime(
        &self,
        entry: &ProjectEntry,
        config: &ProjectConfig,
        host: &HostEnvironment,
        (id, running, interactive): (&str, bool, bool),
        mut meta: Meta,
        notify: impl Fn(&str),
    ) -> Result<(), CoreError> {
        let path = self.env_dir(entry).join("meta.json");
        if !running {
            let xauth_dir = self.env_dir(entry).join("xauth");
            let xauth_target = xauth_dir.join("xauthority");
            if config.capabilities.gui
                && !config.capabilities.virtual_gui
                && host.x11_socket_dir_exists
                && exists(&xauth_dir)?
                && let (Some(source), Some(display)) = (&host.xauthority, &host.display)
                && source != &xauth_target
            {
                prepare_xauthority(
                    source,
                    display,
                    &format!("phub-{}", config.name),
                    &xauth_target,
                )?;
            }
            if interactive {
                notify("Starting project environment");
            }
            if meta.pod {
                let pod = self
                    .pod_id(entry)?
                    .ok_or_else(|| invalid("Project pod is missing; run phub apply"))?;
                self.capture(&strings(["pod", "start", &pod]))?
                    .checked("Start project pod")?;
            } else {
                self.capture(&strings(["start", id]))?
                    .checked("Start container")?;
            }
        }
        self.bootstrap_user(entry, host, id, interactive, &notify)?;
        if !meta.setup_completed {
            if !meta.provision_completed
                && let Some(command) = config
                    .provision
                    .as_ref()
                    .and_then(|provision| provision.command())
            {
                notify("Installing selected applications");
                self.runner
                    .run_progress("podman", &root_setup_args(id, &command))?
                    .checked("Install applications")?;
                meta.provision_completed = true;
                write_json(&path, &meta)?;
            }
            for (index, command) in config.setup.iter().enumerate().skip(meta.setup_next) {
                // The bundled Python template installs distribution packages.
                let root = config.template.as_deref() == Some("python") && command == PYTHON_SETUP;
                let setup = if root {
                    root_setup_args(id, &python_setup())
                } else {
                    let mut args = exec_args(id, &identity(host, false), None, host);
                    with_ros(&mut args);
                    args.extend(strings(["/bin/sh", "-c", command]));
                    args
                };
                notify(&format!(
                    "Running setup step {}/{}",
                    index + 1,
                    config.setup.len()
                ));
                self.runner
                    .run_progress("podman", &setup)?
                    .checked("Run setup step")?;
                meta.setup_next = index + 1;
                write_json(&path, &meta)?;
            }
        }
        if (!meta.setup_completed || !running)
            && let Some(gate) = &meta.task_gate
        {
            let mut args = root_setup_args(
                id,
                r#"
set -eu
if [ "$2" = yes ] && ! command -v timeout >/dev/null; then
    echo 'Install timeout in the container image to run shutdown tasks.' >&2
    exit 1
fi
umask 077
: > "$1"
"#,
            );
            args.extend(strings([
                "phub-tasks-ready",
                gate,
                if meta.task_stop_timeout.is_some() {
                    "yes"
                } else {
                    "no"
                },
            ]));
            self.capture(&args)?.checked("Enable project tasks")?;
        }
        if !meta.setup_completed {
            meta.setup_completed = true;
            write_json(&path, &meta)?;
        }
        Ok(())
    }

    pub(super) fn bootstrap_user(
        &self,
        entry: &ProjectEntry,
        host: &HostEnvironment,
        id: &str,
        interactive: bool,
        notify: impl Fn(&str),
    ) -> Result<(), CoreError> {
        // Bootstrap's marker also detects a replaced or manually reset container layer.
        let policy = self.root_policy_file(entry)?;
        let no_root = self.load_config(entry)?.capabilities.no_root;
        let mut bootstrap = root_setup_args(id, include_str!("../bootstrap.sh"));
        if policy.is_some() {
            bootstrap.insert(1, "-i".into());
        }
        bootstrap.extend(strings([
            "phub-bootstrap",
            &host.uid.to_string(),
            &host.gid.to_string(),
            &host.username,
            include_str!("../shellrc.sh"),
            include_str!("../shell-control.sh"),
            SHELL,
            include_str!("../shellrc.fish"),
            if policy.is_some() {
                "configured"
            } else {
                "default"
            },
            if interactive { "interactive" } else { "batch" },
            if no_root { "no-root" } else { "allow-root" },
        ]));
        let mut result =
            self.runner
                .run_capture_reporting("podman", &bootstrap, policy.as_ref(), &|line| {
                    if let Some(message) = line.strip_prefix("phub: ") {
                        notify(message);
                    }
                })?;
        // Stdout may hold the root hash inherited from a snapshot.
        let hash = std::mem::take(&mut result.stdout);
        result
            .checked("Bootstrap container user")
            .map_err(|err| self.bootstrap_error(entry, id, err))?;
        if !hash.trim().is_empty() {
            self.write_root_hash(entry, hash.trim())?;
        }
        self.record_applied_root_policy(entry)?;
        Ok(())
    }

    pub(super) fn bootstrap_error(
        &self,
        entry: &ProjectEntry,
        id: &str,
        error: CoreError,
    ) -> CoreError {
        let Ok(container) = self.inspect_owned(entry, id) else {
            return error;
        };
        if !matches!(
            container.state.status.as_str(),
            "exited" | "stopped" | "dead"
        ) {
            return error;
        }
        let log = self
            .capture(&strings(["logs", "--tail", "6", "--", id]))
            .ok()
            .filter(|output| output.exit_code == 0)
            .map(|output| format!("{}\n{}", output.stdout, output.stderr))
            .unwrap_or_default();
        let host_arch = match env::consts::ARCH {
            "x86_64" => "amd64",
            "aarch64" => "arm64",
            value => value,
        };
        let host_platform = format!("linux/{host_arch}");
        if log.to_ascii_lowercase().contains("exec format error")
            && let Some(image) = &container.image
            && let Ok(output) = self.capture(&strings([
                "image",
                "inspect",
                "--format",
                "{{.Os}}/{{.Architecture}}",
                "--",
                image,
            ]))
            && output.exit_code == 0
            && let Some((os, arch)) = output.stdout.trim().split_once('/')
            && os == "linux"
            && !arch.is_empty()
            && arch
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            && arch != host_arch
        {
            return invalid(format!(
                "Project container could not start: image platform linux/{arch} is incompatible with {host_platform} on this host (Exec format error). Select a {host_platform} image or update projecthub.yaml and run phub apply {}.",
                entry.name
            ));
        }
        let detail = log
            .trim()
            .chars()
            .filter(|ch| *ch == '\n' || !ch.is_control())
            .take(600)
            .collect::<String>();
        let message = if detail.is_empty() {
            error.to_string()
        } else {
            detail
        };
        let code = container
            .state
            .exit_code
            .map_or_else(String::new, |code| format!(" (exit {code})"));
        invalid(format!(
            "Project container exited before user setup{code}: {message}"
        ))
    }
}

pub(super) fn check_devices(config: &ProjectConfig) -> Result<(), CoreError> {
    for entry in &config.devices {
        let device = entry.path();
        let meta = match fs::metadata(device) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                if entry.is_optional() {
                    continue;
                }
                return Err(CoreError::MissingDevice(device.to_path_buf()));
            }
            Err(err) => {
                return Err(io_error("Inspect device", device, err));
            }
        };
        let kind = meta.file_type();
        if !kind.is_char_device() && !kind.is_block_device() {
            return Err(invalid(format!(
                "Device path {} must be a character or block device",
                device.display()
            )));
        }
        rustix::fs::access(
            device,
            rustix::fs::Access::READ_OK | rustix::fs::Access::WRITE_OK,
        )
        .map_err(|err| {
            io_error(
                "Access device (check permissions or group membership)",
                device,
                err.into(),
            )
        })?;
    }
    let bus = Path::new("/dev/bus/usb");
    if config.capabilities.usb_bus && !bus.is_dir() {
        return Err(CoreError::MissingDevice(bus.into()));
    }
    Ok(())
}

fn validate_control_token(token: &str) -> Result<(), CoreError> {
    if token.is_empty()
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(invalid("Invalid dashboard shell control token"));
    }
    Ok(())
}
