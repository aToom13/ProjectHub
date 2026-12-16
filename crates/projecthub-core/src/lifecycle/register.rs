//! Project creation, registration, resolution and configuration edits.

use std::{
    fs,
    path::{Path, PathBuf},
};

use super::{Hub, RegisterOptions, canonical, exists};
use crate::{
    config::{CONFIG_FILE, Capabilities, ProjectConfig, SecurityPatch, edit_config, validate_name},
    error::{CoreError, after_recovery, invalid, io_error},
    import_config::{ImportReport, check_import_target},
    provisioning::{Provisioning, configure},
    registry::{ProjectEntry, Registry, find_workspace, lock_registry, private_dir},
    runner::CommandRunner,
    tasks,
};

impl<R: CommandRunner> Hub<R> {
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
        if let Some(capabilities) = &options.capabilities {
            config.capabilities = capabilities.clone();
            config.validate()?;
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
        let entry = match self.register(registry, workspace.clone(), &config) {
            Ok(entry) => entry,
            Err(err) => {
                if !matches!(err, CoreError::StateSync { .. }) {
                    let config_path = workspace.join(CONFIG_FILE);
                    let _ = fs::remove_file(config_path);
                    let _ = fs::remove_dir(&workspace);
                }
                return Err(err);
            }
        };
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
        let mut created_config = false;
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
                let changed = if options.refresh_identity {
                    registry.projects[index].refresh_identity()?
                } else {
                    registry.projects[index].record_identity()?
                };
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
            if let Some(capabilities) = &options.capabilities {
                config.capabilities = capabilities.clone();
                config.validate()?;
            }
            self.check_registration(&registry, name, &workspace)?;
            config.write_new(&workspace)?;
            created_config = true;
            config
        };
        let entry = match self.register(registry, workspace, &config) {
            Ok(entry) => entry,
            Err(err) => {
                if created_config && !matches!(err, CoreError::StateSync { .. }) {
                    let _ = fs::remove_file(&config_path);
                }
                return Err(err);
            }
        };
        drop(lock);
        self.start_if_requested(&entry, options.start, notify)?;
        let _ = (config_path, created_config);
        Ok(entry)
    }

    /// Register a workspace using an imported Compose or Dev Container configuration.
    pub fn init_imported(
        &self,
        workspace: &Path,
        report: &ImportReport,
        options: &RegisterOptions<'_>,
        notify: impl Fn(&str),
    ) -> Result<ProjectEntry, CoreError> {
        let lock = lock_registry(&self.data)?;
        let registry = Registry::load(&self.data)?;
        let workspace = canonical(workspace)?;
        self.check_workspace_path(&workspace)?;
        check_import_target(&workspace)?;

        let mut config = report.config.clone();
        if let Some(access) = options.access {
            let ports = std::mem::take(&mut config.capabilities.ports);
            config.capabilities = access.capabilities();
            config.capabilities.ports = ports;
        }
        if let Some(capabilities) = &options.capabilities {
            let mut next = capabilities.clone();
            if next.ports.is_empty() && !config.capabilities.ports.is_empty() {
                next.ports = config.capabilities.ports.clone();
            }
            config.capabilities = next;
        }
        config.validate()?;
        self.check_registration(&registry, &config.name, &workspace)?;
        config.write_new(&workspace)?;
        let config_path = workspace.join(CONFIG_FILE);
        let entry = match self.register(registry, workspace, &config) {
            Ok(entry) => entry,
            Err(err) => {
                if !matches!(err, CoreError::StateSync { .. }) {
                    let _ = fs::remove_file(&config_path);
                }
                return Err(err);
            }
        };
        drop(lock);
        self.start_if_requested(&entry, options.start, notify)?;
        Ok(entry)
    }

    /// Update a workspace's security and capability settings without overwriting other YAML fields.
    pub fn update_security(
        &self,
        entry: &ProjectEntry,
        patch: &SecurityPatch,
        notify: impl Fn(&str),
    ) -> Result<Capabilities, CoreError> {
        let _lock = self.lock_project(entry)?;
        let mut updated = Capabilities::default();
        edit_config(entry, notify, |config, mapping| {
            config.capabilities.apply_patch(patch);
            config.validate()?;
            config.capabilities.sync_to_yaml(mapping)?;
            updated = config.capabilities.clone();
            Ok(())
        })?;
        Ok(updated)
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
        let save_result = registry.save(&self.data);
        if let Err(err) = save_result {
            if matches!(err, CoreError::StateSync { .. }) {
                return Err(err);
            }
            let cleanup = registry
                .projects
                .pop()
                .map(|failed| self.remove_tree(&self.env_dir(&failed)))
                .transpose()
                .map(|_| ());
            return after_recovery(Err(err), cleanup);
        }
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

    pub(super) fn check_registration(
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

    pub(super) fn prepare_home(&self, entry: &ProjectEntry) -> Result<PathBuf, CoreError> {
        let dir = self.env_dir(entry);
        private_dir(&self.data.join("envs"))?;
        private_dir(&dir)?;
        let home = dir.join("home");
        private_dir(&home)?;
        Ok(home)
    }
}
