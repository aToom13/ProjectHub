//! Project overview, live Podman/task activity inspection and container lookup.

use std::{fs, io, os::unix::fs::MetadataExt, path::Path};

use super::{
    Hub, is_drifted, parse_output, runtime_name,
    types::{Container, ListContainer, Meta, ProjectStatus, ProjectSummary},
};
use crate::{
    RuntimeActivity, TaskActivity,
    build::image_for,
    config::ProjectConfig,
    error::{CoreError, invalid},
    podman_spec::{VIRTUAL_GUI_DIR, exec_user_args, mount_path, strings},
    registry::{ProjectEntry, Registry},
    runner::CommandRunner,
};

const MAX_USAGE_DEPTH: usize = 64;

impl<R: CommandRunner> Hub<R> {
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
                let prefix = super::services::service_prefix(&entry, alternate);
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

    pub(super) fn collect_activity(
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
            let main_ports = main
                .ports
                .iter()
                .flatten()
                .flat_map(|mapping| mapping.published(&activity.listeners))
                .collect::<Vec<_>>();
            activity.published = main_ports;

            let inspect_ports_and_network = !main.id.is_empty()
                && (meta.is_some_and(|m| m.pod) || !activity.listeners.is_empty());
            if inspect_ports_and_network
                && let Ok(mode_out) = self.capture(&strings([
                    "container",
                    "inspect",
                    &main.id,
                    "--format",
                    "{{.HostConfig.NetworkMode}}",
                ]))
            {
                let mode = mode_out.stdout.trim();
                if mode == "host" {
                    activity.host_network = true;
                } else if let Some(infra_id) = mode.strip_prefix("container:")
                    && !infra_id.is_empty()
                {
                    if activity.published.is_empty()
                        && let Ok(infra_ps) = self.capture(&strings([
                            "ps",
                            "--all",
                            "--filter",
                            &format!("id={infra_id}"),
                            "--format=json",
                        ]))
                        && let Ok(infra_containers) =
                            parse_output::<Vec<ListContainer>>(infra_ps.stdout.trim(), "podman ps")
                    {
                        activity.published = infra_containers
                            .iter()
                            .flat_map(|container| container.ports.iter().flatten())
                            .flat_map(|mapping| mapping.published(&activity.listeners))
                            .collect();
                    }
                    if activity.published.is_empty()
                        && !activity.listeners.is_empty()
                        && let Ok(infra_mode) = self.capture(&strings([
                            "container",
                            "inspect",
                            infra_id,
                            "--format",
                            "{{.HostConfig.NetworkMode}}",
                        ]))
                    {
                        activity.host_network = infra_mode.stdout.trim() == "host";
                    }
                }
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
                    let uid = rustix::process::geteuid().as_raw();
                    let gid = rustix::process::getegid().as_raw();
                    let mut args = exec_user_args(
                        &container.id,
                        uid,
                        gid,
                        r#"for name do
                            file="/run/phub-tasks/status/$name"
                            if [ -f "$file" ] && [ ! -L "$file" ]; then
                                printf '%s\t' "$name"
                                head -c 100 "$file"
                                printf '\n'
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

    pub(super) fn inspect(&self, entry: &ProjectEntry) -> Result<Option<Container>, CoreError> {
        let alternate = self.meta(entry)?.is_some_and(|meta| meta.alternate);
        self.inspect_slot(entry, alternate)
    }

    pub(super) fn inspect_slot(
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

    pub(super) fn inspect_owned(
        &self,
        entry: &ProjectEntry,
        name: &str,
    ) -> Result<Container, CoreError> {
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

    pub(super) fn home_usage(&self, path: &Path) -> Option<u64> {
        match fs::symlink_metadata(path) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Some(0),
            Ok(metadata) if metadata.is_dir() => {
                allocated_bytes(path, &metadata, &mut std::collections::HashSet::new(), 0)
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
}

pub(super) fn allocated_bytes(
    path: &Path,
    metadata: &fs::Metadata,
    seen: &mut std::collections::HashSet<(u64, u64)>,
    depth: usize,
) -> io::Result<u64> {
    if depth >= MAX_USAGE_DEPTH {
        return Err(io::Error::other(
            "Maximum directory traversal depth exceeded",
        ));
    }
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
                depth + 1,
            )?);
        }
    }
    Ok(total)
}
