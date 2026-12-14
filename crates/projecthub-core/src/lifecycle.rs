//! Registration, startup, command execution and cleanup.

use std::{
    env, fs, io,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

use crate::{
    RuntimeActivity, TaskActivity,
    activity::PortMapping,
    build::{Recipe, image_for, image_tag},
    config::{
        Access, CONFIG_FILE, IpcMode, NetworkMode, ProjectConfig, edit_config, validate_name,
    },
    error::{CoreError, after_recovery, invalid, io_error},
    podman_spec::{
        SHELL, VIRTUAL_GUI_DIR, create_args, exec_args, mount_path, root_setup_args, strings,
        with_ros,
    },
    probe::{HostEnvironment, prepare_xauthority},
    provisioning::{Provisioning, configure, python_setup},
    registry::{
        ProjectEntry, Registry, data_directory, find_workspace, lock_registry, open_lock,
        private_dir, read_json, write_json,
    },
    runner::{CommandOutput, CommandRunner, SystemRunner},
    tasks,
    templates::{PYTHON_SETUP, TemplateSummary, catalog},
};

#[path = "desktop_export.rs"]
pub mod desktop_export;
#[path = "snapshot.rs"]
mod snapshot;

use snapshot::Seed;
#[path = "devices.rs"]
pub mod devices;
#[path = "ide.rs"]
pub mod ide;
#[path = "root_password.rs"]
mod root_password;
#[path = "services.rs"]
mod services;
#[path = "shell_tools.rs"]
mod shell_tools;
#[path = "terminal.rs"]
pub mod terminal;

#[derive(Debug, Deserialize, Serialize)]
struct Meta {
    digest: String,
    setup_completed: bool,
    #[serde(default)]
    setup_next: usize,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    provision_completed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    build_hash: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pod: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    alternate: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    task_gate: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    task_stop_timeout: Option<u16>,
}

#[derive(Deserialize, Serialize)]
struct ApplyRecovery {
    previous: Meta,
    running: Vec<String>,
}

#[derive(Default)]
struct PreparedImage {
    build_hash: Option<String>,
    catalog_image: Option<String>,
}

/// Summary of one project for CLI tables and JSON.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct ProjectSummary {
    /// Registration identity used by interactive callers to reject stale selections.
    #[serde(skip)]
    pub id: String,
    /// Registered project name.
    pub name: String,
    /// Registered template.
    pub template: Option<String>,
    /// Desired image if the workspace configuration is available.
    pub image: Option<String>,
    /// Why the desired image could not be read, when applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_error: Option<String>,
    /// Podman state or `not-created`.
    pub state: String,
    /// Whether first-start provisioning or setup still needs to finish.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub setup_pending: bool,
    /// Configured sidecars and their current Podman states.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub services: std::collections::BTreeMap<String, String>,
    /// Live listeners and task state, when requested for this project.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity: Option<RuntimeActivity>,
    /// Allocated space for the isolated home if readable.
    pub home_bytes: Option<u64>,
}

/// Detailed status for one project.
#[derive(Debug, Serialize)]
pub struct ProjectStatus {
    /// Podman state or `not-created`.
    pub state: String,
    /// Whether first-start provisioning or setup still needs to finish.
    pub setup_pending: bool,
    /// Configured OCI image.
    pub image: String,
    /// Podman container ID, if created.
    pub container_id: Option<String>,
    /// Actual Podman name of the active runtime slot.
    pub container_name: String,
    /// GPU connections currently configured in Podman.
    pub gpu: Vec<String>,
    /// GUI connections currently configured in Podman.
    pub gui: Vec<String>,
    /// Audio connections currently configured in Podman.
    pub audio: Vec<String>,
    /// Additional devices currently configured in Podman.
    pub devices: Vec<String>,
    /// Whether the YAML differs from the applied configuration.
    pub drift: bool,
}

/// Options shared by project creation and registration.
#[derive(Debug, Default)]
pub struct RegisterOptions<'a> {
    /// Optional built-in template.
    pub template: Option<&'a str>,
    /// Optional image override.
    pub image: Option<&'a str>,
    /// Whether to create and start the container immediately.
    pub start: bool,
    /// Optionally override the template's network and desktop access on creation.
    pub access: Option<Access>,
}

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

    /// Create a fresh workspace and register it, optionally starting it.
    ///
    /// # Errors
    /// If provisioning fails after registration, the workspace stays available for retry.
    pub fn create(
        &self,
        name: &str,
        path: &Path,
        options: &RegisterOptions<'_>,
        notify: impl Fn(&str),
    ) -> Result<ProjectEntry, CoreError> {
        self.create_provisioned(name, path, options, &Provisioning::default(), notify)
    }

    /// Create a project with selected applications installed on first startup.
    pub fn create_provisioned(
        &self,
        name: &str,
        path: &Path,
        options: &RegisterOptions<'_>,
        provisioning: &Provisioning<'_>,
        notify: impl Fn(&str),
    ) -> Result<ProjectEntry, CoreError> {
        let mut config = configure(
            &self.home,
            name,
            options.template,
            options.image,
            provisioning,
        )?;
        if let Some(access) = options.access {
            config.capabilities = access.capabilities();
        }
        let lock = lock_registry(&self.data)?;
        let registry = Registry::load(&self.data)?;
        let leaf = path
            .file_name()
            .ok_or_else(|| invalid("Specify a new project directory"))?;
        let parent = path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let workspace = canonical(parent)?.join(leaf);
        self.check_registration(&registry, name, &workspace)?;
        fs::create_dir(&workspace).map_err(|err| io_error("Create workspace", &workspace, err))?;
        if let Err(err) = config.write_new(&workspace) {
            // A concurrent writer may have populated the directory; never remove its files.
            let _ = fs::remove_dir(&workspace);
            return Err(err);
        }
        let entry = self.register(registry, workspace, &config)?;
        drop(lock);
        self.start_if_requested(&entry, options.start, notify)?;
        Ok(entry)
    }

    /// Register an existing workspace, creating a configuration if needed.
    pub fn init(
        &self,
        workspace: &Path,
        name: Option<&str>,
        options: &RegisterOptions<'_>,
        notify: impl Fn(&str),
    ) -> Result<ProjectEntry, CoreError> {
        self.init_provisioned(workspace, name, options, &Provisioning::default(), notify)
    }

    /// Register an existing directory and provision applications for a new configuration.
    pub fn init_provisioned(
        &self,
        workspace: &Path,
        name: Option<&str>,
        options: &RegisterOptions<'_>,
        provisioning: &Provisioning<'_>,
        notify: impl Fn(&str),
    ) -> Result<ProjectEntry, CoreError> {
        let lock = lock_registry(&self.data)?;
        let mut registry = Registry::load(&self.data)?;
        let workspace = canonical(workspace)?;
        self.check_workspace_path(&workspace)?;
        let config_path = workspace.join(CONFIG_FILE);
        let config = if exists(&config_path)? {
            if options.image.is_some()
                || options.template.is_some()
                || options.access.is_some()
                || !provisioning.is_empty()
            {
                return Err(invalid(
                    "Edit the existing projecthub.yaml to change its template, image, access or applications",
                ));
            }
            let config = ProjectConfig::load(&workspace)?;
            if name.is_some_and(|name| name != config.name) {
                return Err(invalid(
                    "The requested name differs from the name in projecthub.yaml",
                ));
            }
            if let Some(index) = registry
                .projects
                .iter()
                .position(|entry| entry.workspace_path == workspace && entry.name == config.name)
            {
                let changed = registry.projects[index].record_identity()?;
                if changed {
                    registry.save(&self.data)?;
                }
                let entry = registry.projects.swap_remove(index);
                drop(lock);
                self.start_if_requested(&entry, options.start, notify)?;
                return Ok(entry);
            }
            self.check_registration(&registry, &config.name, &workspace)?;
            config
        } else {
            let name = name
                .or_else(|| workspace.file_name().and_then(|name| name.to_str()))
                .ok_or_else(|| invalid("Pass --name to register this workspace"))?;
            let mut config = configure(
                &self.home,
                name,
                options.template,
                options.image,
                provisioning,
            )?;
            if let Some(access) = options.access {
                config.capabilities = access.capabilities();
            }
            self.check_registration(&registry, name, &workspace)?;
            config.write_new(&workspace)?;
            config
        };
        let entry = self.register(registry, workspace, &config)?;
        drop(lock);
        self.start_if_requested(&entry, options.start, notify)?;
        Ok(entry)
    }

    fn register(
        &self,
        mut registry: Registry,
        workspace: PathBuf,
        config: &ProjectConfig,
    ) -> Result<ProjectEntry, CoreError> {
        let entry = ProjectEntry::new(config, workspace, &registry.projects)?;
        self.prepare_home(&entry)?;
        registry.projects.push(entry);
        registry.save(&self.data)?;
        registry
            .projects
            .pop()
            .ok_or_else(|| invalid("Registration entry is missing"))
    }

    fn start_if_requested(
        &self,
        entry: &ProjectEntry,
        start: bool,
        notify: impl Fn(&str),
    ) -> Result<(), CoreError> {
        if start {
            self.start(entry, notify)?;
        }
        Ok(())
    }

    /// Start a registered project and run its first-start setup, if pending.
    pub fn start(&self, entry: &ProjectEntry, notify: impl Fn(&str)) -> Result<(), CoreError> {
        let _lock = self.lock_project(entry)?;
        self.ensure_started(entry, &self.load_config(entry)?, &mut self.host()?, notify)?;
        Ok(())
    }

    /// Check if a positional name is registered.
    pub fn has_project(&self, name: &str) -> Result<bool, CoreError> {
        Ok(Registry::load(&self.data)?
            .projects
            .iter()
            .any(|entry| entry.name == name))
    }

    /// Resolve a project by name or by searching upward for its configuration.
    pub fn resolve(&self, name: Option<&str>, cwd: &Path) -> Result<ProjectEntry, CoreError> {
        let registry = Registry::load(&self.data)?;
        if let Some(name) = name {
            validate_name(name)?;
            return registry
                .projects
                .into_iter()
                .find(|entry| entry.name == name)
                .ok_or_else(|| {
                    CoreError::ProjectNotFound(format!(
                        "Project {name:?} is not registered; see phub list"
                    ))
                });
        }
        let cwd = canonical(cwd)?;
        let workspace = find_workspace(&cwd)?.ok_or_else(|| {
            CoreError::ProjectNotFound(
                "No projecthub.yaml found here; specify a project name or run phub init".into(),
            )
        })?;
        registry
            .projects
            .into_iter()
            .find(|entry| entry.workspace_path == workspace)
            .ok_or_else(|| {
                CoreError::ProjectNotFound(format!(
                    "{} is not registered; run phub init in that directory",
                    workspace.display()
                ))
            })
    }

    /// Run an interactive Bash or POSIX shell.
    pub fn shell(
        &self,
        entry: &ProjectEntry,
        root: bool,
        notify: impl Fn(&str),
    ) -> Result<i32, CoreError> {
        self.interactive_shell(entry, root, false, notify)
    }

    /// Run the interactive shell inside the dashboard's managed terminal.
    pub fn dashboard_shell(
        &self,
        entry: &ProjectEntry,
        root: bool,
        notify: impl Fn(&str),
    ) -> Result<i32, CoreError> {
        self.interactive_shell(entry, root, true, notify)
    }

    fn interactive_shell(
        &self,
        entry: &ProjectEntry,
        root: bool,
        dashboard: bool,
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
        self.stream_command(entry, root, tty, command, notify, false)
    }

    fn stream_command(
        &self,
        entry: &ProjectEntry,
        root: bool,
        tty: bool,
        command: &[String],
        notify: impl Fn(&str),
        shell_tools: bool,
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
            let config = self.load_config(entry)?;
            let id = self.ensure_runtime(entry, &config, &mut host, shell_tools, &notify)?;
            let shell = if shell_tools {
                let shell = if root {
                    terminal::Shell::Auto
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

    /// Return the current registry, Podman states and isolated home usage.
    pub fn list(&self) -> Result<Vec<ProjectSummary>, CoreError> {
        self.project_summaries(true, None)
    }

    /// List project states without traversing the isolated home directories.
    pub fn overview(&self) -> Result<Vec<ProjectSummary>, CoreError> {
        self.project_summaries(false, None)
    }

    /// Include live sockets and task state for the selected registration ID.
    pub fn overview_with_activity(
        &self,
        project_id: &str,
    ) -> Result<Vec<ProjectSummary>, CoreError> {
        self.project_summaries(false, Some(project_id))
    }

    /// Read the validated, desired configuration of a registered workspace.
    pub fn project_config(&self, entry: &ProjectEntry) -> Result<ProjectConfig, CoreError> {
        let _lock = self.lock_project(entry)?;
        self.load_config(entry)
    }

    /// Replace the supplied top-level settings in the workspace YAML.
    ///
    /// Null values remove settings. The project name and schema version are immutable.
    pub fn update_project_config(
        &self,
        entry: &ProjectEntry,
        patch: serde_json::Map<String, serde_json::Value>,
    ) -> Result<(), CoreError> {
        let _lock = self.lock_project(entry)?;
        edit_config(
            entry,
            |_| {},
            |config, mapping| {
                let json_error = |err| invalid(format!("Invalid project settings: {err}"));
                let mut desired: serde_json::Map<_, _> = serde_json::to_value(&*config)
                    .and_then(serde_json::from_value)
                    .map_err(json_error)?;
                for (key, value) in &patch {
                    if matches!(key.as_str(), "name" | "version") {
                        return Err(invalid(format!(
                            "The project setting {key} cannot be changed"
                        )));
                    }
                    if value.is_null() {
                        desired.remove(key);
                    } else {
                        desired.insert(key.clone(), value.clone());
                    }
                }
                *config = serde_json::from_value(serde_json::Value::Object(desired))
                    .map_err(json_error)?;
                config.validate()?;
                let yaml = serde_yaml_ng::to_string(config)
                    .map_err(|err| invalid(format!("Encode project settings: {err}")))?;
                let document: yaml_edit::Document = yaml
                    .parse()
                    .map_err(|err| invalid(format!("Write project settings: {err}")))?;
                for (key, value) in patch {
                    if !value.is_null()
                        && let Some(node) = document.get(key.as_str())
                    {
                        mapping.set(key.as_str(), node);
                    } else {
                        mapping.remove(key.as_str());
                    }
                }
                Ok(())
            },
        )
    }

    /// Read the desired task definitions from the workspace.
    pub fn configured_tasks(
        &self,
        entry: &ProjectEntry,
    ) -> Result<std::collections::BTreeMap<String, tasks::Task>, CoreError> {
        Ok(self.load_config(entry)?.tasks)
    }

    /// Save a task without changing the running container.
    pub fn set_task(
        &self,
        entry: &ProjectEntry,
        name: &str,
        task: tasks::Task,
    ) -> Result<(), CoreError> {
        self.edit_task(entry, name, Some(task))
    }

    /// Remove a task from the desired workspace configuration.
    pub fn remove_task(&self, entry: &ProjectEntry, name: &str) -> Result<(), CoreError> {
        self.edit_task(entry, name, None)
    }

    fn edit_task(
        &self,
        entry: &ProjectEntry,
        name: &str,
        task: Option<tasks::Task>,
    ) -> Result<(), CoreError> {
        validate_name(name)?;
        let _lock = self.lock_project(entry)?;
        edit_config(
            entry,
            |_| {},
            |config, mapping| {
                if let Some(task) = task {
                    let text = serde_yaml_ng::to_string(&task)
                        .map_err(|err| invalid(format!("Encode task: {err}")))?;
                    let doc: yaml_edit::Document = text
                        .parse()
                        .map_err(|err| invalid(format!("Write task: {err}")))?;
                    let value = doc
                        .as_mapping()
                        .ok_or_else(|| invalid("Invalid task settings"))?;
                    if mapping.get("tasks").is_none() {
                        mapping.set("tasks", yaml_edit::YamlValue::mapping());
                    }
                    let tasks = mapping
                        .get_mapping("tasks")
                        .ok_or_else(|| invalid("tasks must be a mapping"))?;
                    tasks.set(name, value);
                    config.tasks.insert(name.into(), task);
                } else {
                    if config.tasks.remove(name).is_none() {
                        return Err(invalid(format!("No task named {name}")));
                    }
                    if config.tasks.is_empty() {
                        mapping.remove("tasks");
                    } else {
                        let tasks = mapping
                            .get_mapping("tasks")
                            .ok_or_else(|| invalid("tasks must be a mapping"))?;
                        tasks.remove(name);
                    }
                }
                Ok(())
            },
        )
    }

    fn project_summaries(
        &self,
        measure_home: bool,
        selected: Option<&str>,
    ) -> Result<Vec<ProjectSummary>, CoreError> {
        let registry = Registry::load(&self.data)?;
        if registry.projects.is_empty() {
            return Ok(Vec::new());
        }
        let output = self.capture(&strings([
            "ps",
            "--all",
            "--filter",
            "label=managed-by=projecthub",
            "--format=json",
        ]))?;
        let containers: Vec<ListContainer> = parse_output(
            output.checked("List Podman containers")?.stdout.trim(),
            "podman ps",
        )?;
        registry
            .projects
            .into_iter()
            .map(|entry| {
                let (config, config_error) = match self.load_config(&entry) {
                    Ok(config) => (Some(config), None),
                    Err(err) => (None, Some(err.to_string())),
                };
                let image = config.as_ref().map(|config| image_for(config, &entry));
                let mut services = config
                    .iter()
                    .flat_map(|config| config.services.keys())
                    .map(|name| (name.clone(), "not-created".into()))
                    .collect::<std::collections::BTreeMap<_, _>>();
                let meta = self.meta(&entry).ok().flatten();
                let alternate = meta.as_ref().is_some_and(|meta| meta.alternate);
                let prefix = services::service_prefix(&entry, alternate);
                let runtime_name = runtime_name(&entry, alternate);
                let owned = || {
                    containers.iter().filter(|container| {
                        container.labels.get("projecthub.id") == Some(&entry.id)
                    })
                };
                let mut sidecars = Vec::new();
                for container in owned() {
                    for name in container
                        .names
                        .iter()
                        .filter_map(|name| name.strip_prefix(&prefix))
                    {
                        services.insert(name.to_owned(), container.state.clone());
                        sidecars.push((name, container));
                    }
                }
                let main = owned().find(|container| container.names.contains(&runtime_name));
                let activity = (selected == Some(entry.id.as_str()))
                    .then(|| self.collect_activity(main, sidecars, config.as_ref(), meta.as_ref()));
                let state = main
                    .map_or("not-created", |container| &container.state)
                    .to_owned();
                let setup_pending = meta.is_some_and(|meta| !meta.setup_completed);
                let home_bytes = measure_home
                    .then(|| self.home_usage(&self.env_dir(&entry).join("home")))
                    .flatten();
                Ok(ProjectSummary {
                    id: entry.id,
                    name: entry.name,
                    template: entry.template,
                    image,
                    config_error,
                    state,
                    setup_pending,
                    services,
                    activity,
                    home_bytes,
                })
            })
            .collect()
    }

    fn collect_activity(
        &self,
        main: Option<&ListContainer>,
        sidecars: Vec<(&str, &ListContainer)>,
        config: Option<&ProjectConfig>,
        meta: Option<&Meta>,
    ) -> RuntimeActivity {
        let mut activity = RuntimeActivity::default();
        for (name, container) in main
            .into_iter()
            .map(|container| ("main", container))
            .chain(sidecars)
        {
            if container.state == "running" && !container.id.is_empty() {
                match self.listeners(&container.id, name) {
                    Ok(listeners) => activity.listeners.extend(listeners),
                    Err(err) => activity
                        .notes
                        .push(format!("{name}: could not read listeners: {err}")),
                }
            }
        }
        if let Some(main) = main.filter(|container| container.state == "running") {
            activity.published = main
                .ports
                .iter()
                .flatten()
                .flat_map(|mapping| mapping.published(&activity.listeners))
                .collect();
            if activity.published.is_empty()
                && !activity.listeners.is_empty()
                && !main.id.is_empty()
            {
                activity.host_network = self
                    .capture(&strings([
                        "container",
                        "inspect",
                        &main.id,
                        "--format",
                        "{{.HostConfig.NetworkMode}}",
                    ]))
                    .is_ok_and(|output| output.stdout.trim() == "host");
            }
        }
        if let Some(config) = config {
            let running = main.filter(|container| container.state == "running");
            let applied = meta.is_some_and(|meta| {
                meta.task_gate.is_some()
                    && config.digest().is_ok_and(|digest| digest == meta.digest)
            });
            activity.tasks_need_apply = !applied
                && meta.is_some_and(|meta| meta.task_gate.is_some() || !config.tasks.is_empty());
            if !config.tasks.is_empty() {
                let mut states = std::collections::BTreeMap::new();
                if applied && let Some(container) = running {
                    let mut args = root_setup_args(
                        &container.id,
                        r#"for name do
                            file="/run/phub-tasks/status/$name"
                            if [ -f "$file" ] && [ ! -L "$file" ]; then
                                printf '%s\t' "$name"
                                head -c 100 "$file"
                            fi
                        done"#,
                    );
                    args.push("phub-task-status".into());
                    args.extend(config.tasks.keys().cloned());
                    match self
                        .capture(&args)
                        .and_then(|output| output.checked("Read task status"))
                    {
                        Ok(output) => {
                            for (name, state) in output
                                .stdout
                                .lines()
                                .filter_map(|line| line.split_once('\t'))
                            {
                                if config.tasks.contains_key(name) {
                                    states.insert(
                                        name.to_owned(),
                                        state.chars().filter(|ch| !ch.is_control()).collect(),
                                    );
                                }
                            }
                        }
                        Err(err) => activity
                            .notes
                            .push(format!("Could not read task status: {err}")),
                    }
                }
                activity.tasks = config
                    .tasks
                    .iter()
                    .map(|(name, task)| TaskActivity {
                        name: name.clone(),
                        schedule: task.schedule(),
                        state: states.remove(name).unwrap_or_else(|| {
                            if activity.tasks_need_apply {
                                "apply needed".into()
                            } else if running.is_some() {
                                "pending".into()
                            } else {
                                "stopped".into()
                            }
                        }),
                    })
                    .collect();
            }
        }
        activity
    }

    /// Inspect the applied runtime state and compare it to the YAML.
    pub fn status(&self, entry: &ProjectEntry) -> Result<ProjectStatus, CoreError> {
        let _lock = self.lock_project(entry)?;
        let config = self.load_config(entry)?;
        let container = self.inspect(entry)?;
        let meta = self.meta(entry)?;
        let mut status = ProjectStatus {
            state: "not-created".into(),
            setup_pending: meta.as_ref().is_some_and(|meta| !meta.setup_completed),
            image: image_for(&config, entry),
            container_id: None,
            container_name: runtime_name(entry, meta.as_ref().is_some_and(|meta| meta.alternate)),
            gpu: Vec::new(),
            gui: Vec::new(),
            audio: Vec::new(),
            devices: Vec::new(),
            drift: false,
        };
        if let Some(container) = container {
            status.drift = is_drifted(meta.as_ref(), &config, entry, status.setup_pending)?;
            status.state = container.state.status;
            status.container_id = Some(container.id);
            for mount in container.mounts {
                let path = Path::new(&mount.destination);
                if path.starts_with("/run/user")
                    && (mount.destination.ends_with("/pipewire-0")
                        || mount.destination.ends_with("/pulse/native"))
                {
                    status.audio.push(mount.destination);
                } else if path == Path::new("/tmp/.X11-unix")
                    || path.starts_with("/run/user")
                    || mount.destination == VIRTUAL_GUI_DIR
                {
                    status.gui.push(mount.destination);
                } else if path == Path::new("/dev/bus/usb") {
                    status.devices.push(mount.destination);
                }
            }
            let mut args = container.config.create_command.iter();
            while let Some(arg) = args.next() {
                if arg == "--entrypoint" {
                    break;
                }
                if arg == "--device"
                    && let Some(device) = args.next()
                {
                    if matches!(device.as_str(), "/dev/dri" | "nvidia.com/gpu=all") {
                        status.gpu.push(device.clone());
                    } else {
                        status
                            .devices
                            .push(device.split(':').next().unwrap_or(device).to_owned());
                    }
                }
            }
        }
        Ok(status)
    }

    /// Stop a running container while preserving its writable layer and isolated home.
    pub fn stop(&self, entry: &ProjectEntry) -> Result<(), CoreError> {
        let _lock = self.lock_project(entry)?;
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
                &root_setup_args(&id, include_str!("virtual-gui-setup.sh")),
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

    fn stop_runtime(&self, entry: &ProjectEntry) -> Result<(), CoreError> {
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

    /// Recreate the runtime from the YAML and Containerfile, retaining isolated files.
    ///
    /// # Errors
    /// Build and configuration failures detected before replacement leave the current runtime intact.
    /// A failed replacement restores the previous container and previously running pod members.
    /// Setup scripts can still modify shared workspace, home and service files.
    pub fn apply(&self, entry: &ProjectEntry, notify: impl Fn(&str)) -> Result<(), CoreError> {
        let _lock = self.lock_project(entry)?;
        let config = self.load_config(entry)?;
        config.validate_runtime_architecture()?;
        tasks::check_timezones(&config.tasks)?;
        let mut host = self.host()?;
        check_devices(&config)?;
        let prepared = self.prepare_image(entry, &config, &notify)?;
        self.prepare_service_images(&config, None, &notify)?;
        let previous = self.meta(entry)?;
        let alternate = previous.as_ref().is_some_and(|meta| meta.alternate);
        let recovery = match (previous, self.inspect(entry)?) {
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
                let recovery = ApplyRecovery { previous, running };
                write_json(&self.apply_recovery_path(entry), &recovery)?;
                Some(recovery)
            }
            _ => None,
        };
        let replacement = (|| {
            let target = if recovery.is_some() {
                self.stop_runtime(entry)?;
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
            let restored = self.finish_apply(entry, recovery);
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

    fn apply_recovery_path(&self, entry: &ProjectEntry) -> PathBuf {
        self.env_dir(entry).join("apply-recovery.json")
    }

    fn finish_apply(&self, entry: &ProjectEntry, recovery: ApplyRecovery) -> Result<(), CoreError> {
        let previous = recovery.previous.alternate;
        if self
            .meta(entry)?
            .is_some_and(|meta| meta.alternate != previous && meta.setup_completed)
        {
            self.remove_runtime_slot(entry, previous, recovery.previous.pod)?;
        } else {
            self.remove_runtime_slot(entry, !previous, true)?;
            self.clear_virtual_gui_endpoints(entry)?;
            write_json(&self.env_dir(entry).join("meta.json"), &recovery.previous)?;
            if !recovery.running.is_empty() {
                let mut args = vec!["start".to_owned()];
                args.extend(recovery.running);
                self.capture(&args)?
                    .checked("Restart the previous project runtime")?;
            }
        }
        let path = self.apply_recovery_path(entry);
        fs::remove_file(&path).map_err(|err| io_error("Remove apply recovery state", &path, err))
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
        let pending_exists = exists(&pending)?;
        let workspace_exists = exists(workspace)?;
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
        if pending_exists || workspace_exists || exists(&staging)? {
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
                        if moved {
                            rename_no_replace(&anchored_pending, workspace)?;
                            remove_empty_directory(&staging, &directory)?;
                        }
                        return Err(err);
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

    fn project_lock_path(&self, entry: &ProjectEntry) -> PathBuf {
        self.data.join("locks").join(&entry.id)
    }

    fn lock_project(&self, entry: &ProjectEntry) -> Result<fs::File, CoreError> {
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
        if let Some(recovery) = read_json(&self.apply_recovery_path(entry))? {
            self.finish_apply(entry, recovery)?;
        }
        Ok(lock)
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
            .capture(&strings(["images", "--format", "{{.Repository}}:{{.Tag}}"]))?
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

    fn check_registration(
        &self,
        registry: &Registry,
        name: &str,
        workspace: &Path,
    ) -> Result<(), CoreError> {
        self.check_workspace_path(workspace)?;
        if registry.projects.iter().any(|entry| entry.name == name) {
            return Err(invalid(format!("Project {name:?} is already registered")));
        }
        if let Some(entry) = registry.projects.iter().find(|entry| {
            workspace.starts_with(&entry.workspace_path)
                || entry.workspace_path.starts_with(workspace)
        }) {
            return Err(invalid(format!(
                "Workspace overlaps registered project {} at {}",
                entry.name,
                entry.workspace_path.display()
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

    fn prepare_home(&self, entry: &ProjectEntry) -> Result<PathBuf, CoreError> {
        let dir = self.env_dir(entry);
        private_dir(&self.data.join("envs"))?;
        private_dir(&dir)?;
        let home = dir.join("home");
        private_dir(&home)?;
        Ok(home)
    }

    fn clear_virtual_gui_endpoints(&self, entry: &ProjectEntry) -> Result<(), CoreError> {
        let path = self.env_dir(entry).join("gui");
        if !exists(&path)? {
            return Ok(());
        }
        let directory = open_directory(&path)?;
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

    fn meta(&self, entry: &ProjectEntry) -> Result<Option<Meta>, CoreError> {
        let dir = self.env_dir(entry);
        if !exists(&dir)? {
            return Ok(None);
        }
        private_dir(&self.data.join("envs"))?;
        private_dir(&dir)?;
        read_json(&dir.join("meta.json"))
    }

    fn ensure_image(&self, image: &str, notify: &impl Fn(&str)) -> Result<(), CoreError> {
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

    fn owned_build_exists(&self, entry: &ProjectEntry, tag: &str) -> Result<bool, CoreError> {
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

    fn remove_build(&self, entry: &ProjectEntry) -> Result<(), CoreError> {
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

    fn prune_builds(&self, entry: &ProjectEntry) -> Result<(), CoreError> {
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

    fn cleanup_builds(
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

    fn ensure_started(
        &self,
        entry: &ProjectEntry,
        config: &ProjectConfig,
        host: &mut HostEnvironment,
        notify: impl Fn(&str),
    ) -> Result<String, CoreError> {
        self.ensure_runtime(entry, config, host, false, notify)
    }

    fn ensure_runtime(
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
            self.prepare_service_images(config, seed.as_ref(), &notify)?;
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
        } else if config.capabilities.gui
            && host.x11_socket_dir_exists
            && let (Some(source), Some(display)) = (&host.xauthority, &host.display)
        {
            host.xauthority = Some(prepare_xauthority(
                source,
                display,
                &format!("phub-{}", config.name),
                &self.env_dir(entry).join("xauthority"),
            )?);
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

    fn bootstrap_user(
        &self,
        entry: &ProjectEntry,
        host: &HostEnvironment,
        id: &str,
        interactive: bool,
        notify: impl Fn(&str),
    ) -> Result<(), CoreError> {
        // Bootstrap's marker also detects a replaced or manually reset container layer.
        let policy = self.root_policy_file(entry)?;
        let mut bootstrap = root_setup_args(id, include_str!("bootstrap.sh"));
        if policy.is_some() {
            bootstrap.insert(1, "-i".into());
        }
        bootstrap.extend(strings([
            "phub-bootstrap",
            &host.uid.to_string(),
            &host.gid.to_string(),
            &host.username,
            include_str!("shellrc.sh"),
            include_str!("shell-control.sh"),
            SHELL,
            include_str!("shellrc.fish"),
            if policy.is_some() {
                "configured"
            } else {
                "default"
            },
            if interactive { "interactive" } else { "batch" },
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

    fn bootstrap_error(&self, entry: &ProjectEntry, id: &str, error: CoreError) -> CoreError {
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

    fn inspect(&self, entry: &ProjectEntry) -> Result<Option<Container>, CoreError> {
        let alternate = self.meta(entry)?.is_some_and(|meta| meta.alternate);
        self.inspect_slot(entry, alternate)
    }

    fn inspect_slot(
        &self,
        entry: &ProjectEntry,
        alternate: bool,
    ) -> Result<Option<Container>, CoreError> {
        let name = runtime_name(entry, alternate);
        let exists = self.capture(&strings(["container", "exists", &name]))?;
        if exists.exit_code == 1 {
            return Ok(None);
        }
        exists.checked("Check container existence")?;
        self.inspect_owned(entry, &name).map(Some)
    }

    fn inspect_owned(&self, entry: &ProjectEntry, name: &str) -> Result<Container, CoreError> {
        let output = self
            .capture(&strings([
                "container",
                "inspect",
                "--format",
                "{{json .}}",
                name,
            ]))?
            .checked("Inspect container")?;
        let container: Container = parse_output(output.stdout.trim(), "podman container inspect")?;
        let labels = &container.config.labels;
        if labels.get("managed-by").map(String::as_str) != Some("projecthub")
            || labels.get("projecthub.id") != Some(&entry.id)
        {
            return Err(invalid(format!(
                "Container {} is not owned by this project",
                name
            )));
        }
        Ok(container)
    }

    fn remove_runtime(&self, entry: &ProjectEntry) -> Result<(), CoreError> {
        let meta = self.meta(entry)?;
        self.remove_runtime_slot(
            entry,
            meta.as_ref().is_some_and(|meta| meta.alternate),
            meta.is_some_and(|meta| meta.pod),
        )
    }

    fn remove_runtime_slot(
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

    fn remove_environment(&self, entry: &ProjectEntry) -> Result<(), CoreError> {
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

    fn remove_tree(&self, path: &Path) -> Result<(), CoreError> {
        match fs::remove_dir_all(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound && !path.exists() => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                self.capture(&strings(["unshare", "rm", "-rf", "--", mount_path(path)?]))?
                    .checked("Remove files in Podman's user namespace")?;
                Ok(())
            }
            Err(err) => Err(io_error("Remove directory", path, err)),
        }
    }

    fn home_usage(&self, path: &Path) -> Option<u64> {
        match fs::symlink_metadata(path) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Some(0),
            Ok(metadata) if metadata.is_dir() => {
                allocated_bytes(path, &metadata, &mut std::collections::HashSet::new())
                    .ok()
                    .or_else(|| {
                        let out = self
                            .capture(&strings([
                                "unshare",
                                "du",
                                "-s",
                                "-B1",
                                "--",
                                mount_path(path).ok()?,
                            ]))
                            .ok()?;
                        (out.exit_code == 0)
                            .then(|| out.stdout.split_whitespace().next()?.parse().ok())
                            .flatten()
                    })
            }
            _ => None,
        }
    }

    pub(crate) fn capture(&self, args: &[String]) -> Result<CommandOutput, CoreError> {
        self.runner.run_capture("podman", args)
    }
}

fn open_directory(path: &Path) -> Result<fs::File, CoreError> {
    use rustix::fs::{Mode, OFlags, open};

    open(
        path,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map(fs::File::from)
    .map_err(|err| io_error("Open directory", path, err.into()))
}

fn descriptor_path(directory: &fs::File) -> PathBuf {
    Path::new("/proc/self/fd").join(directory.as_raw_fd().to_string())
}

fn remove_contents(path: &Path) -> io::Result<()> {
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

fn rename_no_replace(from: &Path, to: &Path) -> Result<(), CoreError> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};

    renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)
        .map_err(|err| io_error("Move workspace to or from", to, err.into()))
}

fn allocated_bytes(
    path: &Path,
    metadata: &fs::Metadata,
    seen: &mut std::collections::HashSet<(u64, u64)>,
) -> io::Result<u64> {
    if metadata.nlink() > 1 && !seen.insert((metadata.dev(), metadata.ino())) {
        return Ok(0);
    }
    let mut total = metadata.blocks().saturating_mul(512);
    if metadata.is_dir() {
        for item in fs::read_dir(path)? {
            let child = item?.path();
            total = total.saturating_add(allocated_bytes(
                &child,
                &fs::symlink_metadata(&child)?,
                seen,
            )?);
        }
    }
    Ok(total)
}

fn is_drifted(
    meta: Option<&Meta>,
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

fn check_devices(config: &ProjectConfig) -> Result<(), CoreError> {
    for device in &config.devices {
        if !exists(device)? {
            return Err(CoreError::MissingDevice(device.clone()));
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

fn runtime_name(entry: &ProjectEntry, alternate: bool) -> String {
    if alternate {
        format!("{}.alt", entry.container_name)
    } else {
        entry.container_name.clone()
    }
}

fn exists(path: &Path) -> Result<bool, CoreError> {
    path.try_exists()
        .map_err(|err| io_error("Check", path, err))
}

fn canonical(path: &Path) -> Result<PathBuf, CoreError> {
    fs::canonicalize(path).map_err(|err| io_error("Resolve", path, err))
}

fn identity(host: &HostEnvironment, root: bool) -> String {
    if root {
        "0:0".into()
    } else {
        format!("{}:{}", host.uid, host.gid)
    }
}

fn stop_args(kind: Option<&str>, id: &str, timeout: Option<u16>) -> Vec<String> {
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

fn parse_output<T: DeserializeOwned>(output: &str, program: &str) -> Result<T, CoreError> {
    serde_json::from_str(output).map_err(|source| CoreError::Json {
        path: program.into(),
        source,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ListContainer {
    #[serde(default)]
    id: String,
    names: Vec<String>,
    state: String,
    ports: Option<Vec<PortMapping>>,
    #[serde(default)]
    labels: std::collections::BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Container {
    id: String,
    image: Option<String>,
    state: ContainerState,
    config: ContainerConfig,
    #[serde(default)]
    mounts: Vec<Mount>,
}

impl Container {
    fn require_virtual_gui(&self) -> Result<(), CoreError> {
        if self
            .mounts
            .iter()
            .any(|mount| mount.destination == VIRTUAL_GUI_DIR)
        {
            Ok(())
        } else {
            Err(invalid(
                "Enable capabilities.virtual_gui and run phub apply",
            ))
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ContainerState {
    status: String,
    exit_code: Option<i32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ContainerConfig {
    labels: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    create_command: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Mount {
    destination: String,
}

#[cfg(test)]
mod tests {
    use std::{collections::VecDeque, sync::Mutex};

    use super::*;

    #[derive(Default)]
    struct MockRunner(Mutex<VecDeque<Call>>, Mutex<Vec<String>>);

    struct Call {
        prefix: &'static [&'static str],
        exit: i32,
        stdout: String,
    }

    impl MockRunner {
        fn queue(&self, prefix: &'static [&'static str], exit: i32, stdout: impl Into<String>) {
            self.0.lock().unwrap().push_back(Call {
                prefix,
                exit,
                stdout: stdout.into(),
            });
        }

        fn finished(&self) {
            let calls = self.0.lock().unwrap();
            assert!(
                calls.is_empty(),
                "Pending mock command: {:?}",
                calls.front().map(|call| call.prefix)
            );
        }
    }

    impl CommandRunner for MockRunner {
        fn run_capture_with_directory(
            &self,
            program: &str,
            args: &[String],
            _directory: &fs::File,
        ) -> Result<CommandOutput, CoreError> {
            self.run_capture(program, args)
        }

        fn run_capture_with_file(
            &self,
            program: &str,
            args: &[String],
            file: &fs::File,
        ) -> Result<CommandOutput, CoreError> {
            use io::Read;

            let mut input = String::new();
            file.try_clone()
                .unwrap()
                .read_to_string(&mut input)
                .unwrap();
            self.1.lock().unwrap().push(input);
            self.run_capture(program, args)
        }

        fn run_capture(&self, program: &str, args: &[String]) -> Result<CommandOutput, CoreError> {
            let call = self
                .0
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| panic!("Unexpected command {program} {:?}", args.first()));
            assert!(
                std::iter::once(program)
                    .chain(args.iter().map(String::as_str))
                    .zip(call.prefix)
                    .all(|(actual, expected)| actual == *expected)
                    && args.len() + 1 >= call.prefix.len(),
                "Expected {:?}, received {program} {:?}",
                call.prefix,
                args.first()
            );
            Ok(CommandOutput {
                exit_code: call.exit,
                stdout: call.stdout,
                stderr: String::new(),
            })
        }

        fn run_streaming(&self, program: &str, args: &[String]) -> Result<i32, CoreError> {
            Ok(self.run_capture(program, args)?.exit_code)
        }
    }

    fn hub(root: &Path) -> Hub<MockRunner> {
        Hub::with_runner(MockRunner::default(), root, &root.join("data")).unwrap()
    }

    fn active(runner: &MockRunner, entry: &ProjectEntry) {
        runner.queue(&["podman", "container", "exists"], 0, "");
        runner.queue(&["podman", "container", "inspect"], 0, format!(
            r#"{{"Id":"container-id","State":{{"Status":"running"}},"Config":{{"Labels":{{"managed-by":"projecthub","projecthub.id":"{}"}}}}}}"#, entry.id
        ));
    }

    #[test]
    fn configuration_patch_keeps_other_yaml_and_rejects_invalid_changes() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let workspace = dir.path().join("workspace");
        let entry = hub
            .create("sample", &workspace, &RegisterOptions::default(), |_| {})
            .unwrap();
        let config_path = workspace.join(CONFIG_FILE);
        let original = "version: 1\nname: sample\nimage: ubuntu # keep this image note\nenv: {KEEP: previous}\n";
        fs::write(&config_path, original).unwrap();

        let patch = serde_json::from_value(serde_json::json!({
            "capabilities": {"network": "isolated", "ports": {"8080": 3000}}
        }))
        .unwrap();
        hub.update_project_config(&entry, patch).unwrap();
        let updated = fs::read_to_string(&config_path).unwrap();
        let settings = hub.project_config(&entry).unwrap();
        assert!(updated.contains("image: ubuntu # keep this image note"));
        assert_eq!(settings.env["KEEP"], "previous");
        assert_eq!(settings.capabilities.ports[&8080], 3000);

        let invalid = serde_json::from_value(serde_json::json!({
            "env": {"HOME": "/invalid"}
        }))
        .unwrap();
        assert!(hub.update_project_config(&entry, invalid).is_err());
        assert_eq!(fs::read_to_string(config_path).unwrap(), updated);
    }

    #[test]
    fn bootstrap_delivers_the_private_root_policy_on_stdin() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let entry = hub
            .create(
                "sample",
                &dir.path().join("workspace"),
                &RegisterOptions::default(),
                |_| {},
            )
            .unwrap();
        hub.write_root_hash(&entry, "!").unwrap();
        hub.runner.queue(&["id", "-un"], 0, "dev\n");
        let host = hub.host().unwrap();
        hub.runner
            .queue(&["podman", "exec", "-i", "--user", "0:0"], 0, "");
        hub.bootstrap_user(&entry, &host, "container-id", false, |_| {})
            .unwrap();
        assert_eq!(hub.runner.1.lock().unwrap().as_slice(), ["!\n"]);
        hub.runner.finished();
    }

    #[test]
    fn bootstrap_reports_the_foreign_image_platform_when_the_container_exits() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let entry = hub
            .create(
                "sample",
                &dir.path().join("workspace"),
                &RegisterOptions::default(),
                |_| {},
            )
            .unwrap();
        let platform = if std::env::consts::ARCH == "aarch64" {
            "linux/amd64"
        } else {
            "linux/arm64"
        };
        hub.runner.queue(&["podman", "container", "inspect"], 0, format!(
            r#"{{"Id":"container-id","Image":"sha256:example","State":{{"Status":"exited","ExitCode":1}},"Config":{{"Labels":{{"managed-by":"projecthub","projecthub.id":"{}"}}}}}}"#,
            entry.id
        ));
        hub.runner.queue(
            &["podman", "logs", "--tail", "6", "--", "container-id"],
            0,
            "exec container process `/bin/sh`: Exec format error",
        );
        hub.runner
            .queue(&["podman", "image", "inspect"], 0, platform);
        let error = hub.bootstrap_error(
            &entry,
            "container-id",
            invalid("can only create exec sessions on running containers"),
        );
        let message = error.to_string();
        assert!(message.contains(&format!("image platform {platform}")));
        assert!(message.contains("phub apply sample"));
        hub.runner.finished();
    }

    #[test]
    fn foreign_architecture_fails_before_running_podman() {
        use crate::provisioning::Base;

        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let (base, image) = if std::env::consts::ARCH == "x86_64" {
            (Base::RaspberryPiOs, Some("localhost/raspios:trixie"))
        } else {
            (Base::Arch, None)
        };
        let entry = hub
            .create_provisioned(
                "sample",
                &dir.path().join("workspace"),
                &RegisterOptions {
                    image,
                    ..Default::default()
                },
                &Provisioning {
                    base: Some(base),
                    ..Provisioning::default()
                },
                |_| {},
            )
            .unwrap();
        let apply = hub.apply(&entry, |_| {}).unwrap_err().to_string();
        hub.runner.queue(&["id", "-un"], 0, "dev\n");
        let start = hub
            .execute(&entry, false, false, &strings(["true"]), |_| {})
            .unwrap_err()
            .to_string();
        assert_eq!(start, apply);
        assert!(start.contains("Host architecture") && start.contains("requires"));
        hub.runner.finished();
    }

    #[test]
    fn image_switch_removes_unused_build_but_keeps_the_selected_build_tag() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let project = hub
            .create(
                "sample",
                &dir.path().join("sample"),
                &RegisterOptions::default(),
                |_| {},
            )
            .unwrap();
        let builds = hub.data.join("builds");
        private_dir(&builds).unwrap();
        let marker = builds.join(&project.id);
        let tag = image_tag(&project);
        write_json(&marker, &tag).unwrap();
        let mut config = hub.load_config(&project).unwrap();
        config.image = Some(tag);
        hub.cleanup_builds(&project, &config).unwrap();
        assert!(marker.exists());
        hub.runner.queue(&["podman", "image", "exists"], 0, "");
        hub.runner.queue(
            &["podman", "image", "inspect"],
            0,
            format!(r#"{{"projecthub.build.owner":"{}"}}"#, project.id),
        );
        hub.runner.queue(&["podman", "rmi"], 0, "");
        hub.runner.queue(&["podman", "image", "prune"], 0, "");
        config.image = Some("docker.io/library/alpine:latest".into());
        hub.cleanup_builds(&project, &config).unwrap();
        assert!(!marker.exists());
        hub.runner.finished();
    }

    #[test]
    fn create_bootstraps_and_runs_setup_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        hub.runner.queue(&["id", "-un"], 0, "dev\n");
        hub.runner.queue(&["podman", "container", "exists"], 1, "");
        hub.runner.queue(&["podman", "image", "exists"], 0, "");
        hub.runner.queue(&["podman", "create"], 0, "container-id\n");
        hub.runner
            .queue(&["podman", "start", "container-id"], 0, "");
        hub.runner.queue(
            &[
                "podman",
                "exec",
                "--user",
                "0:0",
                "--workdir",
                "/",
                "--env",
                "LD_PRELOAD=",
                "--env",
                "LD_LIBRARY_PATH=",
                "--env",
                "LD_AUDIT=",
                "--env",
                "GLIBC_TUNABLES=",
                "--env",
                "LC_ALL=C",
                "container-id",
                "/usr/bin/env",
                "-i",
                "HOME=/",
                "PATH=/usr/sbin:/usr/bin:/sbin:/bin",
                "/bin/sh",
                "-c",
                include_str!("bootstrap.sh"),
            ],
            0,
            "",
        );
        hub.runner.queue(
            &["podman", "exec", "--user", "0:0", "--workdir", "/"],
            0,
            "",
        );
        let entry = hub
            .create(
                "sample",
                &dir.path().join("workspace"),
                &RegisterOptions {
                    template: Some("python"),
                    image: Some("docker.io/library/ubuntu:24.04"),
                    start: true,
                    access: None,
                },
                |_| {},
            )
            .unwrap();
        let meta = hub.meta(&entry).unwrap().unwrap();
        assert!(meta.setup_completed);
        assert_eq!(meta.setup_next, 1);
        hub.runner.finished();
    }

    #[test]
    fn setup_resumes_at_failed_step_and_missing_device_blocks_start() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let workspace = dir.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        fs::write(
            workspace.join(CONFIG_FILE),
            "version: 1\nname: sample\nimage: ubuntu\nsetup: [one, two]\n",
        )
        .unwrap();
        let entry = hub
            .init(&workspace, None, &RegisterOptions::default(), |_| {})
            .unwrap();
        let exec = &["podman", "exec"];
        hub.runner.queue(&["id"], 0, "dev");
        hub.runner.queue(&["podman", "container", "exists"], 1, "");
        hub.runner.queue(&["podman", "image", "exists"], 0, "");
        hub.runner.queue(&["podman", "create"], 0, "container-id");
        hub.runner.queue(&["podman", "start"], 0, "");
        for code in [0, 0, 23] {
            hub.runner.queue(exec, code, "");
        }
        let command = strings(["true"]);
        assert!(hub.execute(&entry, false, false, &command, |_| {}).is_err());
        assert_eq!(hub.meta(&entry).unwrap().unwrap().setup_next, 1);
        hub.runner.queue(&["id"], 0, "dev");
        active(&hub.runner, &entry);
        for code in [0, 0, 37] {
            hub.runner.queue(exec, code, "");
        }
        assert_eq!(
            hub.execute(&entry, false, false, &command, |_| {}).unwrap(),
            37
        );
        assert!(hub.meta(&entry).unwrap().unwrap().setup_completed);

        fs::write(
            workspace.join(CONFIG_FILE),
            "version: 1\nname: sample\nimage: ubuntu\ndevices: [/dev/ttyUSB_YOK]\n",
        )
        .unwrap();
        hub.runner.queue(&["id"], 0, "dev");
        assert!(matches!(
            hub.execute(&entry, false, false, &command, |_| {}),
            Err(CoreError::MissingDevice(_))
        ));
        hub.runner.finished();
    }

    #[test]
    fn clean_keeps_sources_and_delete_removes_the_workspace_and_entry() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let workspace = dir.path().join("workspace");
        let entry = hub
            .create("sample", &workspace, &RegisterOptions::default(), |_| {})
            .unwrap();
        let source = workspace.join("main.py");
        fs::write(&source, "print(42)").unwrap();
        active(&hub.runner, &entry);
        hub.runner
            .queue(&["podman", "rm", "-f", "--ignore", "container-id"], 0, "");
        hub.runner
            .queue(&["podman", "unshare", "rm", "-rf", "--"], 0, "");
        hub.clean(&entry).unwrap();
        assert_eq!(fs::read_to_string(source).unwrap(), "print(42)");
        assert!(workspace.join(CONFIG_FILE).is_file());
        assert!(!hub.env_dir(&entry).exists());
        hub.runner.queue(&["podman", "container", "exists"], 1, "");
        hub.delete(&entry).unwrap();
        assert!(!workspace.exists());
        assert!(!hub.has_project("sample").unwrap());
        hub.runner.finished();
    }

    #[test]
    fn refuses_to_delete_a_replacement_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let workspace = dir.path().join("workspace");
        let entry = hub
            .create("sample", &workspace, &RegisterOptions::default(), |_| {})
            .unwrap();
        fs::rename(&workspace, dir.path().join("original")).unwrap();
        fs::create_dir(&workspace).unwrap();
        assert!(hub.delete(&entry).is_err());
        assert!(workspace.is_dir() && hub.has_project("sample").unwrap());
        hub.runner.finished();
    }

    #[test]
    fn delete_restores_a_replacement_that_arrives_during_environment_cleanup() {
        struct SwapWorkspace {
            workspace: PathBuf,
            replacement: PathBuf,
            original: PathBuf,
        }

        impl CommandRunner for SwapWorkspace {
            fn run_capture(&self, _: &str, args: &[String]) -> Result<CommandOutput, CoreError> {
                let exit_code = if args.starts_with(&strings(["container", "exists"])) {
                    fs::rename(&self.workspace, &self.original).unwrap();
                    fs::rename(&self.replacement, &self.workspace).unwrap();
                    1
                } else {
                    assert!(args.starts_with(&strings(["unshare", "rm"])));
                    0
                };
                Ok(CommandOutput {
                    exit_code,
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }

            fn run_streaming(&self, _: &str, _: &[String]) -> Result<i32, CoreError> {
                panic!("Unexpected streaming command")
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        let replacement = dir.path().join("replacement");
        let original = dir.path().join("original");
        fs::create_dir(&replacement).unwrap();
        fs::write(replacement.join("keep.txt"), "unrelated").unwrap();
        let hub = Hub::with_runner(
            SwapWorkspace {
                workspace: workspace.clone(),
                replacement,
                original: original.clone(),
            },
            dir.path(),
            &dir.path().join("data"),
        )
        .unwrap();
        let entry = hub
            .create("sample", &workspace, &RegisterOptions::default(), |_| {})
            .unwrap();
        assert!(hub.delete(&entry).is_err());
        assert_eq!(
            fs::read_to_string(workspace.join("keep.txt")).unwrap(),
            "unrelated"
        );
        assert!(original.join(CONFIG_FILE).exists() && hub.has_project("sample").unwrap());
    }

    #[test]
    fn delete_requires_identity_and_init_can_record_it_for_legacy_entries() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let workspace = dir.path().join("workspace");
        let entry = hub
            .create("sample", &workspace, &RegisterOptions::default(), |_| {})
            .unwrap();

        let path = hub.data.join("registry.json");
        let mut record = read_json::<serde_json::Value>(&path).unwrap().unwrap();
        record["projects"][0]
            .as_object_mut()
            .unwrap()
            .remove("workspace_identity");
        write_json(&path, &record).unwrap();
        let legacy = hub.resolve(Some("sample"), dir.path()).unwrap();
        assert!(hub.delete(&legacy).is_err());
        assert!(workspace.exists());

        let verified = hub
            .init(&workspace, None, &RegisterOptions::default(), |_| {})
            .unwrap();
        assert_eq!(verified.id, entry.id);
        hub.runner.queue(&["podman", "container", "exists"], 1, "");
        hub.runner.queue(&["podman", "unshare", "rm", "-rf"], 0, "");
        hub.delete(&verified).unwrap();
        assert!(!workspace.exists());
        hub.runner.finished();
    }

    #[test]
    fn holding_a_project_lock_does_not_block_registry_updates() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let options = RegisterOptions::default();
        let first = hub
            .create("first", &dir.path().join("first"), &options, |_| {})
            .unwrap();
        let _project_lock = hub.lock_project(&first).unwrap();
        assert!(
            open_lock(&hub.data.join("registry.lock"))
                .unwrap()
                .try_lock()
                .is_ok()
        );
        let second = hub
            .create("second", &dir.path().join("second"), &options, |_| {})
            .unwrap();
        assert!(hub.lock_project(&second).is_ok());
    }

    #[test]
    fn fallback_keeps_the_workspace_open_when_its_staging_path_is_replaced()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;

        // A real permission error triggers the fallback. Root bypasses this fixture's mode bits.
        if rustix::process::geteuid().is_root() {
            return Ok(());
        }

        struct ReplacedStaging {
            root: PathBuf,
        }

        impl CommandRunner for ReplacedStaging {
            fn run_capture(&self, _: &str, args: &[String]) -> Result<CommandOutput, CoreError> {
                let exit_code = if args.starts_with(&strings(["container", "exists"])) {
                    1
                } else {
                    assert!(args.starts_with(&strings(["unshare", "rm", "-rf"])));
                    0
                };
                Ok(CommandOutput {
                    exit_code,
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }

            fn run_capture_with_directory(
                &self,
                program: &str,
                args: &[String],
                tree: &fs::File,
            ) -> Result<CommandOutput, CoreError> {
                assert_eq!(program, "podman");
                assert!(args.starts_with(&strings(["unshare", "find", "/proc/self/fd/0/."])));
                let descriptor = descriptor_path(tree);
                let pending = fs::read_link(&descriptor).unwrap();
                let staging = pending.parent().unwrap();
                fs::rename(staging, self.root.join("moved")).unwrap();
                fs::create_dir(staging).unwrap();
                fs::rename(self.root.join("replacement"), &pending).unwrap();

                fs::set_permissions(descriptor.join("locked"), fs::Permissions::from_mode(0o700))
                    .unwrap();
                remove_contents(&descriptor).unwrap();
                Ok(CommandOutput {
                    exit_code: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }

            fn run_streaming(&self, _: &str, _: &[String]) -> Result<i32, CoreError> {
                panic!("Unexpected streaming command")
            }
        }

        let dir = tempfile::tempdir()?;
        let hub = Hub::with_runner(
            ReplacedStaging {
                root: dir.path().to_owned(),
            },
            dir.path(),
            &dir.path().join("data"),
        )?;
        let replacement = dir.path().join("replacement");
        fs::create_dir(&replacement)?;
        fs::write(replacement.join("keep.txt"), "unrelated")?;
        let workspace = dir.path().join("workspace");
        let entry = hub.create("sample", &workspace, &RegisterOptions::default(), |_| {})?;
        let locked = workspace.join("locked");
        fs::create_dir(&locked)?;
        fs::write(locked.join("owned.txt"), "project")?;
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000))?;

        assert!(hub.delete(&entry).is_err());
        let survivor = dir
            .path()
            .join(format!(".phub-deleting-{}/workspace/keep.txt", entry.id));
        assert_eq!(fs::read_to_string(survivor)?, "unrelated");
        assert!(hub.has_project("sample")?);
        Ok(())
    }
}
