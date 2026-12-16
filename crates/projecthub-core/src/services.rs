//! Podman sidecars and project-owned service data.

use std::{collections::BTreeMap, path::Path};

use serde::Deserialize;

use super::{Hub, Seed, parse_output};
use crate::{
    build::{Recipe, service_image_tag},
    config::{Capabilities, NetworkMode, ProjectConfig, Service, valid_data_path},
    error::{CoreError, after_recovery, invalid},
    podman_spec::{mount_path, strings},
    registry::{ProjectEntry, private_dir},
    runner::CommandRunner,
};

impl<R: CommandRunner> Hub<R> {
    pub(super) fn prepare_service_images(
        &self,
        entry: &ProjectEntry,
        config: &ProjectConfig,
        seed: Option<&Seed>,
        notify: &impl Fn(&str),
    ) -> Result<(), CoreError> {
        for (name, service) in &config.services {
            let image = service_image(entry, name, service, seed);
            if seed.and_then(|s| s.services.get(name)).is_none()
                && let Some(build) = &service.build
            {
                let recipe = Recipe::read(&entry.workspace_path, build)?;
                let ignore = recipe.ignore_file(&self.data)?;
                self.owned_build_exists(entry, &image)?;
                notify(&format!("Building sidecar {name} ({image})"));
                self.runner
                    .run_progress(
                        "podman",
                        &recipe.args_for_tag(entry, &image, build, ignore.path())?,
                    )?
                    .checked("Build sidecar image")?;
            } else {
                self.ensure_image(&image, notify)?;
            }
            if service.data_volume {
                self.service_data_path(service, &image)?;
            }
        }
        Ok(())
    }

    pub(super) fn create_pod(
        &self,
        entry: &ProjectEntry,
        config: &ProjectConfig,
        seed: Option<&Seed>,
    ) -> Result<Option<String>, CoreError> {
        if config.services.is_empty() {
            return Ok(None);
        }
        let alternate = self.meta(entry)?.is_some_and(|meta| meta.alternate);
        let name = pod_name(entry, alternate);
        let owner = format!("projecthub.id={}", entry.id);
        let network = match config.capabilities.network {
            NetworkMode::Host => "--network=host",
            NetworkMode::Isolated => "--network=pasta",
        };
        let mut args = strings([
            "pod",
            "create",
            "--name",
            &name,
            "--share=net",
            "--userns=keep-id",
            network,
            "--label",
            "managed-by=projecthub",
            "--label",
            &owner,
        ])
        .to_vec();
        args.extend(crate::podman_spec::published_ports(config));
        let output = self.capture(&args)?.checked("Create project pod")?;
        let pod = output.stdout.trim();
        if pod.is_empty() {
            return Err(invalid("Podman did not return a project pod ID"));
        }
        for (service_name, service) in &config.services {
            let image = service_image(entry, service_name, service, seed);
            let created = self
                .service_args(
                    entry,
                    &config.capabilities,
                    pod,
                    &format!("{}{service_name}", service_prefix(entry, alternate)),
                    service_name,
                    service,
                    &image,
                )
                .and_then(|args| self.capture(&args))
                .and_then(|out| out.checked("Create project sidecar"));
            if let Err(err) = created {
                return after_recovery(Err(err), self.remove_pod(entry));
            }
        }
        Ok(Some(pod.to_owned()))
    }

    #[allow(clippy::too_many_arguments)]
    fn service_args(
        &self,
        entry: &ProjectEntry,
        capabilities: &Capabilities,
        pod: &str,
        container_name: &str,
        name: &str,
        service: &Service,
        image: &str,
    ) -> Result<Vec<String>, CoreError> {
        let mut args = strings([
            "create",
            "--pod",
            pod,
            "--name",
            container_name,
            "--label",
            "managed-by=projecthub",
            "--label",
            &format!("projecthub.id={}", entry.id),
            "--image-volume=ignore",
            "--pull=never",
        ])
        .to_vec();
        if !capabilities.selinux_confinement {
            args.extend(strings(["--security-opt", "label=disable"]));
        }
        if capabilities.drop_capabilities {
            args.push("--cap-drop=ALL".into());
        }
        if capabilities.no_root {
            args.push("--security-opt=no-new-privileges".into());
        }
        for (key, value) in &service.env {
            args.extend(strings(["--env", &format!("{key}={value}")]));
        }
        if service.data_volume {
            let target = self.service_data_path(service, image)?;
            let volumes = self.env_dir(entry).join("volumes");
            private_dir(&volumes)?;
            let source = volumes.join(name);
            // Keep the host-owned parent stable when a service changes the data owner.
            private_dir(&source)?;
            let source = source.join("data");
            match std::fs::create_dir(&source) {
                Ok(()) => {}
                Err(err)
                    if err.kind() == std::io::ErrorKind::AlreadyExists
                        && std::fs::symlink_metadata(&source).is_ok_and(|meta| meta.is_dir()) => {}
                Err(err) => {
                    return Err(crate::error::io_error(
                        "Create service volume",
                        &source,
                        err,
                    ));
                }
            }
            let suffix = if capabilities.selinux_confinement {
                ":Z"
            } else {
                ""
            };
            args.extend(strings([
                "--volume",
                &format!("{}:{target}{suffix}", mount_path(&source)?),
            ]));
        }
        if let Some(entrypoint) = &service.entrypoint {
            args.extend(strings([
                "--entrypoint",
                &serde_json::to_string(entrypoint)
                    .map_err(|err| invalid(format!("Encode service entrypoint: {err}")))?,
            ]));
        }
        args.extend(strings(["--", image]));
        args.extend(service.command.iter().cloned());
        Ok(args)
    }

    fn service_data_path(&self, service: &Service, image: &str) -> Result<String, CoreError> {
        if let Some(path) = &service.data_path {
            return Ok(mount_path(path)?.to_owned());
        }
        let output = self
            .capture(&strings([
                "image",
                "inspect",
                "--format",
                "{{json .Config.Volumes}}",
                "--",
                image,
            ]))?
            .checked("Inspect sidecar data directories")?;
        let volumes: Option<BTreeMap<String, serde_json::Value>> =
            parse_output(output.stdout.trim(), "podman image inspect volumes")?;
        if let Some(volumes) = volumes
            && volumes.len() == 1
            && let Some((path, _)) = volumes.into_iter().next()
            && valid_data_path(Path::new(&path))
        {
            return Ok(path);
        }
        Err(invalid(format!(
            "Set data_path for service image {} with no single declared data volume",
            image
        )))
    }

    pub(super) fn pod_id(&self, entry: &ProjectEntry) -> Result<Option<String>, CoreError> {
        Ok(self.inspect_pod(entry)?.map(|pod| pod.id))
    }

    pub(super) fn pod_running_members(
        &self,
        entry: &ProjectEntry,
    ) -> Result<(String, Vec<String>), CoreError> {
        let pod = self
            .inspect_pod(entry)?
            .ok_or_else(|| invalid("Project pod is missing; run phub apply"))?;
        let mut running = Vec::new();
        for member in pod.containers {
            match member.state.as_str() {
                "running" => running.push(member.id),
                "created" | "initialized" | "configured" | "exited" | "stopped" => {}
                _ => {
                    return Err(invalid(
                        "Project pod has a paused or transitional container. Stop it first.",
                    ));
                }
            }
        }
        // Start the network namespace owner before its dependent containers.
        running.sort_by_key(|id| id != &pod.infra_container_id);
        Ok((pod.id, running))
    }

    fn inspect_pod(&self, entry: &ProjectEntry) -> Result<Option<Pod>, CoreError> {
        let alternate = self.meta(entry)?.is_some_and(|meta| meta.alternate);
        self.inspect_pod_slot(entry, alternate)
    }

    fn inspect_pod_slot(
        &self,
        entry: &ProjectEntry,
        alternate: bool,
    ) -> Result<Option<Pod>, CoreError> {
        let name = pod_name(entry, alternate);
        let output = self.capture(&strings(["pod", "exists", &name]))?;
        if output.exit_code == 1 {
            return Ok(None);
        }
        output.checked("Check project pod")?;
        let output = self
            .capture(&strings([
                "pod",
                "inspect",
                "--format",
                "{{json .}}",
                &name,
            ]))?
            .checked("Inspect project pod")?;
        let pod: Pod = parse_output(output.stdout.trim(), "podman pod inspect")?;
        if pod.labels.get("managed-by").map(String::as_str) != Some("projecthub")
            || pod.labels.get("projecthub.id") != Some(&entry.id)
            || pod.id.is_empty()
        {
            return Err(invalid(format!("Pod {name} is not owned by this project")));
        }
        for member in &pod.containers {
            if member.id != pod.infra_container_id {
                self.inspect_owned(entry, &member.id)?;
            }
        }
        Ok(Some(pod))
    }

    pub(super) fn remove_pod(&self, entry: &ProjectEntry) -> Result<(), CoreError> {
        let alternate = self.meta(entry)?.is_some_and(|meta| meta.alternate);
        self.remove_pod_slot(entry, alternate)
    }

    pub(super) fn remove_pod_slot(
        &self,
        entry: &ProjectEntry,
        alternate: bool,
    ) -> Result<(), CoreError> {
        if let Some(pod) = self.inspect_pod_slot(entry, alternate)? {
            self.capture(&strings(["pod", "rm", "--force", "--ignore", &pod.id]))?
                .checked("Remove project pod and sidecars")?;
        }
        Ok(())
    }
}

fn service_image(
    entry: &ProjectEntry,
    name: &str,
    service: &Service,
    seed: Option<&Seed>,
) -> String {
    if let Some(seeded) = seed.and_then(|seed| seed.services.get(name)) {
        return seeded.clone();
    }
    service
        .image
        .clone()
        .unwrap_or_else(|| service_image_tag(entry, name))
}

fn pod_name(entry: &ProjectEntry, alternate: bool) -> String {
    let suffix = if alternate { ".alt" } else { "" };
    format!("phub-pod-{}{suffix}", entry.id)
}

pub(super) fn service_prefix(entry: &ProjectEntry, alternate: bool) -> String {
    let suffix = if alternate { ".alt" } else { "" };
    format!("phub-svc-{}{suffix}-", entry.id)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Pod {
    id: String,
    #[serde(rename = "InfraContainerID", default)]
    infra_container_id: String,
    #[serde(default)]
    containers: Vec<PodMember>,
    #[serde(default)]
    labels: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PodMember {
    id: String,
    state: String,
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        env, fs,
        os::unix::{fs::PermissionsExt, process::CommandExt},
        path::{Path, PathBuf},
        process::{Child, Command, Stdio},
        sync::Mutex,
        thread,
        time::{Duration, Instant},
    };

    use rustix::process::{Pid, Signal, kill_process, kill_process_group};

    use super::*;
    use crate::runner::CommandOutput;

    #[derive(Default)]
    struct RecordingRunner {
        queued: Mutex<VecDeque<CommandOutput>>,
        calls: Mutex<Vec<(String, Vec<String>)>>,
    }

    impl RecordingRunner {
        fn push(&self, exit_code: i32, stdout: impl Into<String>) {
            self.queued.lock().unwrap().push_back(CommandOutput {
                exit_code,
                stdout: stdout.into(),
                stderr: String::new(),
            });
        }

        fn calls(&self) -> Vec<(String, Vec<String>)> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl CommandRunner for RecordingRunner {
        fn run_capture(&self, program: &str, args: &[String]) -> Result<CommandOutput, CoreError> {
            self.calls
                .lock()
                .unwrap()
                .push((program.to_owned(), args.to_vec()));
            Ok(self
                .queued
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| panic!("Unexpected call: {program} {args:?}")))
        }

        fn run_streaming(&self, _program: &str, _args: &[String]) -> Result<i32, CoreError> {
            panic!("Unexpected streaming call");
        }
    }

    fn test_hub_and_entry(dir: &Path) -> (Hub<RecordingRunner>, ProjectEntry) {
        let home = dir.join("home");
        let data = dir.join("data");
        let workspace = dir.join("workspace");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&workspace).unwrap();
        let hub = Hub::with_runner(RecordingRunner::default(), &home, &data).unwrap();
        let mut config = crate::templates::configure("drone", None, None).unwrap();
        config.services.insert(
            "db".into(),
            Service {
                image: Some("docker.io/library/redis:7".into()),
                build: None,
                command: Vec::new(),
                entrypoint: None,
                env: BTreeMap::new(),
                data_volume: false,
                data_path: None,
            },
        );
        let entry = ProjectEntry::new(&config, workspace, &[]).unwrap();
        (hub, entry)
    }

    #[test]
    fn create_pod_uses_pasta_network_for_isolated_and_host_for_host() {
        for (mode, expected_flag, forbidden_flag, publish) in [
            (
                NetworkMode::Isolated,
                "--network=pasta",
                "--network=bridge",
                true,
            ),
            (
                NetworkMode::Host,
                "--network=host",
                "--network=pasta",
                false,
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (hub, entry) = test_hub_and_entry(dir.path());
            let mut config = crate::templates::configure("drone", None, None).unwrap();
            config.capabilities.network = mode;
            if publish {
                config.capabilities.ports.insert(18080, 80);
            }
            config.services.insert(
                "db".into(),
                Service {
                    image: Some("docker.io/library/redis:7".into()),
                    build: None,
                    command: Vec::new(),
                    entrypoint: None,
                    env: BTreeMap::new(),
                    data_volume: false,
                    data_path: None,
                },
            );

            hub.runner.push(0, "pod-123\n");
            hub.runner.push(0, "svc-123\n");

            let pod = hub.create_pod(&entry, &config, None).unwrap();
            assert_eq!(pod.as_deref(), Some("pod-123"));

            let calls = hub.runner.calls();
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[0].0, "podman");
            assert!(calls[0].1.starts_with(&strings(["pod", "create"])));
            assert!(
                calls[0].1.iter().any(|arg| arg == expected_flag),
                "expected {expected_flag} in {:?}",
                calls[0].1
            );
            assert!(
                !calls[0].1.iter().any(|arg| arg == forbidden_flag),
                "did not expect {forbidden_flag} in {:?}",
                calls[0].1
            );
            assert!(
                !calls[0].1.iter().any(|arg| arg == "--network=private"),
                "did not expect --network=private in {:?}",
                calls[0].1
            );
            if publish {
                assert!(
                    calls[0]
                        .1
                        .iter()
                        .any(|arg| arg == "--publish=127.0.0.1:18080:80/tcp"),
                    "expected --publish in {:?}",
                    calls[0].1
                );
            }
            assert!(
                calls[1]
                    .1
                    .windows(2)
                    .any(|pair| pair == ["--security-opt", "label=disable"])
            );
        }
    }

    #[test]
    fn sidecar_applies_selinux_cap_drop_and_no_root_consistently() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, entry) = test_hub_and_entry(dir.path());
        hub.prepare_home(&entry).unwrap();
        let caps = Capabilities {
            selinux_confinement: true,
            drop_capabilities: true,
            no_root: true,
            ..Capabilities::default()
        };
        let service = Service {
            image: Some("docker.io/library/redis:7".into()),
            build: None,
            command: Vec::new(),
            entrypoint: None,
            env: BTreeMap::new(),
            data_volume: true,
            data_path: Some("/data".into()),
        };
        let args = hub
            .service_args(
                &entry,
                &caps,
                "pod-1",
                "svc-db",
                "db",
                &service,
                "docker.io/library/redis:7",
            )
            .unwrap();
        assert!(!args.iter().any(|arg| arg == "label=disable"));
        assert!(args.contains(&"--cap-drop=ALL".into()));
        assert!(args.contains(&"--security-opt=no-new-privileges".into()));
        assert!(args.iter().any(|arg| arg.ends_with(":/data:Z")));
    }

    #[test]
    fn pod_running_members_rejects_paused_member_with_generic_stop_message() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, entry) = test_hub_and_entry(dir.path());

        hub.runner.push(0, "");
        hub.runner.push(
            0,
            format!(
                r#"{{"Id":"pod-1","InfraContainerID":"infra-1","Containers":[{{"Id":"main-1","State":"paused"}}],"Labels":{{"managed-by":"projecthub","projecthub.id":"{}"}}}}"#,
                entry.id
            ),
        );
        hub.runner.push(
            0,
            format!(
                r#"{{"Id":"main-1","Image":"sha256:x","State":{{"Status":"paused","ExitCode":0}},"Config":{{"Labels":{{"managed-by":"projecthub","projecthub.id":"{}"}}}}}}"#,
                entry.id
            ),
        );

        let err = hub.pod_running_members(&entry).unwrap_err().to_string();
        assert!(err.contains("Stop it first."), "unexpected error: {err}");
        assert!(!err.contains("before exporting"), "unexpected error: {err}");
    }

    fn available_posix_shells() -> Vec<PathBuf> {
        let mut shells = vec![PathBuf::from("/bin/sh")];
        if let Some(paths) = env::var_os("PATH") {
            for dir in env::split_paths(&paths) {
                let candidate = dir.join("dash");
                if candidate.is_file() {
                    shells.push(candidate);
                    break;
                }
            }
        }
        shells
    }

    fn write_executable_script(dir: &Path, name: &str, contents: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, contents).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn shell_control_requires_nonempty_valid_token_in_dashboard_mode() {
        let dir = tempfile::tempdir().unwrap();
        let script = write_executable_script(
            dir.path(),
            "shell-control.sh",
            include_str!("shell-control.sh"),
        );

        for shell in available_posix_shells() {
            let help = Command::new(&shell)
                .arg(&script)
                .arg("--help")
                .env_remove("PHUB_CONTROL_TOKEN")
                .env("PHUB_SHELL_MODE", "dashboard")
                .output()
                .unwrap();
            assert!(help.status.success(), "{shell:?}: {help:?}");

            let direct = Command::new(&shell)
                .arg(&script)
                .arg("tui")
                .env_remove("PHUB_CONTROL_TOKEN")
                .env("PHUB_SHELL_MODE", "direct")
                .output()
                .unwrap();
            assert_eq!(direct.status.code(), Some(2));
            assert!(direct.stdout.is_empty());

            for bad_token in [None, Some(""), Some("bad;tok"), Some("bad\ntok")] {
                let mut cmd = Command::new(&shell);
                cmd.arg(&script)
                    .arg("tui")
                    .env("PHUB_SHELL_MODE", "dashboard");
                match bad_token {
                    Some(token) => {
                        cmd.env("PHUB_CONTROL_TOKEN", token);
                    }
                    None => {
                        cmd.env_remove("PHUB_CONTROL_TOKEN");
                    }
                }
                let out = cmd.output().unwrap();
                assert_eq!(
                    out.status.code(),
                    Some(2),
                    "expected exit 2 for token {bad_token:?} on {shell:?}"
                );
                assert!(out.stdout.is_empty());
                assert!(!out.stderr.is_empty());
            }
        }
    }

    #[test]
    fn shell_control_emits_authenticated_osc777_frames() {
        let dir = tempfile::tempdir().unwrap();
        let script = write_executable_script(
            dir.path(),
            "shell-control.sh",
            include_str!("shell-control.sh"),
        );
        let token = "tok_01.AB-cd";

        for shell in available_posix_shells() {
            for (args, action) in [
                (&["tui"][..], "tui"),
                (&["list"][..], "list"),
                (&["close"][..], "close"),
                (&["stop"][..], "stop"),
                (&["switch", "robot-2"][..], "switch;robot-2"),
                (&["shell", "robot_2"][..], "switch;robot_2"),
            ] {
                let plain = Command::new(&shell)
                    .arg(&script)
                    .args(args)
                    .env("PHUB_SHELL_MODE", "dashboard")
                    .env("PHUB_CONTROL_TOKEN", token)
                    .env_remove("PHUB_TMUX")
                    .output()
                    .unwrap();
                assert!(plain.status.success(), "{shell:?} {args:?}: {plain:?}");
                assert_eq!(
                    plain.stdout,
                    format!("\x1b]777;projecthub;{token};{action}\x07").as_bytes()
                );

                let tmux = Command::new(&shell)
                    .arg(&script)
                    .args(args)
                    .env("PHUB_SHELL_MODE", "dashboard")
                    .env("PHUB_CONTROL_TOKEN", token)
                    .env("PHUB_TMUX", "1")
                    .output()
                    .unwrap();
                assert!(tmux.status.success(), "{shell:?} tmux {args:?}: {tmux:?}");
                assert_eq!(
                    tmux.stdout,
                    format!("\x1bPtmux;\x1b\x1b]777;projecthub;{token};{action}\x07\x1b\\")
                        .as_bytes()
                );
            }
        }
    }

    #[test]
    fn shell_control_rejects_invalid_actions_and_project_names() {
        let dir = tempfile::tempdir().unwrap();
        let script = write_executable_script(
            dir.path(),
            "shell-control.sh",
            include_str!("shell-control.sh"),
        );
        let too_long = "a".repeat(49);

        for shell in available_posix_shells() {
            for args in [
                vec!["unknown"],
                vec!["switch", "../bad"],
                vec!["switch", "Upper"],
                vec!["switch", too_long.as_str()],
                vec!["tui", "extra"],
            ] {
                let out = Command::new(&shell)
                    .arg(&script)
                    .args(&args)
                    .env("PHUB_SHELL_MODE", "dashboard")
                    .env("PHUB_CONTROL_TOKEN", "valid_token")
                    .output()
                    .unwrap();
                assert_eq!(out.status.code(), Some(2), "{shell:?} {args:?}");
                assert!(out.stdout.is_empty());
                assert!(!out.stderr.is_empty());
            }
        }
    }

    struct ChildGuard {
        child: Option<Child>,
        pgid: Option<Pid>,
    }

    impl ChildGuard {
        fn spawn(cmd: &mut Command) -> Self {
            cmd.process_group(0)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let child = cmd.spawn().unwrap();
            let pgid = i32::try_from(child.id()).ok().and_then(Pid::from_raw);
            Self {
                child: Some(child),
                pgid,
            }
        }

        fn pid(&self) -> u32 {
            self.child.as_ref().unwrap().id()
        }

        fn send_sigterm(&self) {
            let pid = Pid::from_raw(i32::try_from(self.pid()).unwrap()).unwrap();
            kill_process(pid, Signal::TERM).unwrap();
        }

        fn wait_exit_within(&mut self, timeout: Duration) -> std::process::ExitStatus {
            let deadline = Instant::now() + timeout;
            let child = self.child.as_mut().unwrap();
            loop {
                if let Some(status) = child.try_wait().unwrap() {
                    return status;
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for supervisor exit"
                );
                thread::sleep(Duration::from_millis(20));
            }
        }
    }

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            if let Some(pgid) = self.pgid {
                let _ = kill_process_group(pgid, Signal::KILL);
            }
            if let Some(child) = self.child.as_mut() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    #[derive(Clone)]
    struct ProcStat {
        pid: u32,
        comm: String,
        state: char,
        ppid: u32,
    }

    fn read_proc_stats() -> Vec<ProcStat> {
        let mut entries = Vec::new();
        let Ok(read_dir) = fs::read_dir("/proc") else {
            return entries;
        };
        for item in read_dir.flatten() {
            let Some(pid) = item
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            let Ok(stat) = fs::read_to_string(item.path().join("stat")) else {
                continue;
            };
            let Some((before, after)) = stat.rsplit_once(") ") else {
                continue;
            };
            let comm = before
                .split_once('(')
                .map(|(_, name)| name.to_owned())
                .unwrap_or_default();
            let mut fields = after.split_whitespace();
            let Some(state) = fields.next().and_then(|s| s.chars().next()) else {
                continue;
            };
            let Some(ppid) = fields.next().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            entries.push(ProcStat {
                pid,
                comm,
                state,
                ppid,
            });
        }
        entries
    }

    fn descendants_of(root_pid: u32) -> Vec<ProcStat> {
        let all = read_proc_stats();
        let mut queue = VecDeque::from([root_pid]);
        let mut result = Vec::new();
        while let Some(parent) = queue.pop_front() {
            for proc_entry in &all {
                if proc_entry.ppid == parent {
                    result.push(proc_entry.clone());
                    queue.push_back(proc_entry.pid);
                }
            }
        }
        result
    }

    fn wait_until(timeout: Duration, description: &str, mut cond: impl FnMut() -> bool) {
        let deadline = Instant::now() + timeout;
        while !cond() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {description}"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn task_supervisor_reaps_finished_start_tasks_during_pause_3600() {
        let script = include_str!("task-supervisor.sh");
        for shell in available_posix_shells() {
            let dir = tempfile::tempdir().unwrap();
            let gate = dir.path().join("gate");
            fs::write(&gate, "ready").unwrap();
            let state_root = dir.path().join("task-state");

            let mut cmd = Command::new(&shell);
            cmd.arg("-c")
                .arg(script)
                .args([
                    "phub-tasks",
                    gate.to_str().unwrap(),
                    "exec \"$@\"",
                    "",
                    "fast",
                    "start",
                    "0",
                    "UTC",
                    "true",
                    "fp-fast",
                    "slow",
                    "start",
                    "0",
                    "UTC",
                    "sleep 30",
                    "fp-slow",
                ])
                .env("HOME", dir.path())
                .env("PHUB_TASK_STATE_DIR", &state_root);

            let mut guard = ChildGuard::spawn(&mut cmd);
            let sup_pid = guard.pid();

            let fast_status = state_root.join("status/fast");
            let slow_status = state_root.join("status/slow");
            wait_until(Duration::from_secs(5), "start task statuses", || {
                fs::read_to_string(&fast_status).ok().as_deref() == Some("exited (0)\n")
                    && fs::read_to_string(&slow_status).ok().as_deref() == Some("running\n")
            });

            wait_until(
                Duration::from_secs(2),
                "finished start task zombie to be reaped",
                || {
                    !read_proc_stats().iter().any(|proc_entry| {
                        proc_entry.ppid == sup_pid && matches!(proc_entry.state, 'Z' | 'X' | 'x')
                    })
                },
            );

            guard.send_sigterm();
            let status = guard.wait_exit_within(Duration::from_secs(5));
            assert_eq!(status.code(), Some(0), "{shell:?} exited with {status:?}");
        }
    }

    #[test]
    fn task_supervisor_shutdown_kills_timer_subprocesses_on_sigterm() {
        let script = include_str!("task-supervisor.sh");
        for shell in available_posix_shells() {
            let dir = tempfile::tempdir().unwrap();
            let gate = dir.path().join("gate");
            fs::write(&gate, "ready").unwrap();
            let state_root = dir.path().join("task-state");
            let marker = dir.path().join("stop-marker");
            let stop_script = format!("printf stopped > '{}'", marker.display());

            let mut cmd = Command::new(&shell);
            cmd.arg("-c")
                .arg(script)
                .args([
                    "phub-tasks",
                    gate.to_str().unwrap(),
                    "exec \"$@\"",
                    stop_script.as_str(),
                    "periodic",
                    "every",
                    "3600",
                    "UTC",
                    "true",
                    "fp-periodic",
                ])
                .env("HOME", dir.path())
                .env("PHUB_TASK_STATE_DIR", &state_root);

            let mut guard = ChildGuard::spawn(&mut cmd);
            let sup_pid = guard.pid();
            let periodic_status = state_root.join("status/periodic");

            let mut recorded_pids = Vec::new();
            wait_until(
                Duration::from_secs(5),
                "scheduler and sleep descendants to spawn",
                || {
                    if fs::read_to_string(&periodic_status).ok().as_deref() != Some("waiting\n") {
                        return false;
                    }
                    let desc = descendants_of(sup_pid);
                    // Expect at least pause's sleep, schedule worker, and sched_pause's sleep.
                    if desc.len() >= 3 {
                        recorded_pids = desc.into_iter().map(|entry| entry.pid).collect();
                        true
                    } else {
                        false
                    }
                },
            );

            guard.send_sigterm();
            let status = guard.wait_exit_within(Duration::from_secs(5));
            assert_eq!(status.code(), Some(0), "{shell:?} exited with {status:?}");
            assert_eq!(fs::read_to_string(&marker).unwrap(), "stopped");

            wait_until(
                Duration::from_millis(500),
                "all timer descendants to terminate",
                || {
                    recorded_pids
                        .iter()
                        .all(|pid| !PathBuf::from(format!("/proc/{pid}")).exists())
                },
            );
        }
    }

    #[test]
    fn task_supervisor_shutdown_during_gate_wait_kills_pause_sleep() {
        let script = include_str!("task-supervisor.sh");
        for shell in available_posix_shells() {
            let dir = tempfile::tempdir().unwrap();
            let gate = dir.path().join("missing-gate");
            let state_root = dir.path().join("task-state");

            let mut cmd = Command::new(&shell);
            cmd.arg("-c")
                .arg(script)
                .args(["phub-tasks", gate.to_str().unwrap(), "exec \"$@\"", ""])
                .env("HOME", dir.path())
                .env("PHUB_TASK_STATE_DIR", &state_root);

            let mut guard = ChildGuard::spawn(&mut cmd);
            let sup_pid = guard.pid();

            let mut sleep_pids = Vec::new();
            wait_until(Duration::from_secs(5), "gate-wait pause sleep", || {
                if !state_root.join("done").is_dir() {
                    return false;
                }
                let sleeps: Vec<u32> = descendants_of(sup_pid)
                    .into_iter()
                    .filter(|entry| entry.comm == "sleep" && entry.state != 'Z')
                    .map(|entry| entry.pid)
                    .collect();
                if !sleeps.is_empty() {
                    sleep_pids = sleeps;
                    true
                } else {
                    false
                }
            });

            guard.send_sigterm();
            let status = guard.wait_exit_within(Duration::from_secs(5));
            assert_eq!(status.code(), Some(0), "{shell:?} exited with {status:?}");

            wait_until(
                Duration::from_millis(500),
                "gate-wait sleep to terminate",
                || {
                    sleep_pids
                        .iter()
                        .all(|pid| !PathBuf::from(format!("/proc/{pid}")).exists())
                },
            );
        }
    }
}
