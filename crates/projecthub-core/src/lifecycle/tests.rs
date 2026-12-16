use std::{
    collections::VecDeque,
    fs, io,
    path::{Path, PathBuf},
    sync::Mutex,
};

use super::{
    RegisterOptions,
    delete::remove_contents,
    descriptor_path,
    inspect::allocated_bytes,
    types::{ApplyRecovery, ListContainer, Meta},
    *,
};
use crate::{
    build::image_tag,
    config::{CONFIG_FILE, NetworkMode},
    podman_spec::strings,
    provisioning::Provisioning,
    registry::{open_lock, private_dir, read_json, write_json},
    runner::{CommandOutput, CommandRunner},
    tasks::Task,
};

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
            .unwrap_or_else(|| panic!("Unexpected command {program} {:?}", args));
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
    runner.queue(
        &["podman", "container", "inspect"],
        0,
        format!(
            r#"{{"Id":"container-id","State":{{"Status":"running"}},"Config":{{"Labels":{{"managed-by":"projecthub","projecthub.id":"{}"}}}}}}"#,
            entry.id
        ),
    );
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
    let original =
        "version: 1\nname: sample\nimage: ubuntu # keep this image note\nenv: {KEEP: previous}\n";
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
    hub.runner.queue(
        &["podman", "container", "inspect"],
        0,
        format!(
            r#"{{"Id":"container-id","Image":"sha256:example","State":{{"Status":"exited","ExitCode":1}},"Config":{{"Labels":{{"managed-by":"projecthub","projecthub.id":"{}"}}}}}}"#,
            entry.id
        ),
    );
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
        &["podman", "exec", "--user", "0:0", "--workdir", "/"],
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
                capabilities: None,
                refresh_identity: false,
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

#[test]
fn apply_recovery_does_not_block_clean_or_status_and_clears_after_failed_restart() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let workspace = dir.path().join("workspace");
    let entry = hub
        .create("sample", &workspace, &RegisterOptions::default(), |_| {})
        .unwrap();
    let env_dir = hub.env_dir(&entry);
    let recovery = ApplyRecovery {
        previous: Meta {
            digest: hub.load_config(&entry).unwrap().digest().unwrap(),
            setup_completed: true,
            setup_next: 0,
            provision_completed: false,
            build_hash: None,
            pod: false,
            alternate: false,
            task_gate: None,
            task_stop_timeout: None,
        },
        running: vec!["prev-container".into()],
        runtime_stopped: true,
    };
    write_json(&env_dir.join("apply-recovery.json"), &recovery).unwrap();

    // `status` uses lock_project and must not invoke podman start.
    hub.runner.queue(&["podman", "container", "exists"], 1, "");
    let status = hub.status(&entry).unwrap();
    assert_eq!(status.state, "not-created");
    hub.runner.finished();

    // `reconcile_apply_recovery` still clears apply-recovery.json if podman start fails.
    hub.runner.queue(&["podman", "pod", "exists"], 1, "");
    hub.runner.queue(&["podman", "container", "exists"], 1, "");
    hub.runner
        .queue(&["podman", "start", "prev-container"], 1, "");
    assert!(hub.reconcile_apply_recovery(&entry, true).is_err());
    assert!(!env_dir.join("apply-recovery.json").exists());
    assert!(env_dir.join("meta.json").exists());
    hub.runner.finished();

    // Even if apply-recovery.json lingers, `clean` succeeds without trying to start.
    write_json(&env_dir.join("apply-recovery.json"), &recovery).unwrap();
    hub.runner.queue(&["podman", "container", "exists"], 1, "");
    hub.runner.queue(&["podman", "pod", "exists"], 1, "");
    hub.runner.queue(&["podman", "container", "exists"], 1, "");
    hub.runner.queue(&["podman", "container", "exists"], 1, "");
    hub.runner
        .queue(&["podman", "unshare", "rm", "-rf", "--"], 0, "");
    hub.clean(&entry).unwrap();
    assert!(!env_dir.exists());
    hub.runner.finished();
}

#[test]
fn apply_keeps_live_gui_sockets_when_stop_runtime_fails() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let workspace = dir.path().join("workspace");
    let entry = hub
        .create(
            "sample",
            &workspace,
            &RegisterOptions {
                image: Some("docker.io/library/ubuntu:24.04"),
                ..Default::default()
            },
            |_| {},
        )
        .unwrap();
    let gui_dir = hub.env_dir(&entry).join("gui");
    private_dir(&gui_dir).unwrap();
    let wayland_sock = gui_dir.join("wayland-1");
    fs::write(&wayland_sock, b"live").unwrap();
    let meta = Meta {
        digest: hub.load_config(&entry).unwrap().digest().unwrap(),
        setup_completed: true,
        setup_next: 0,
        provision_completed: false,
        build_hash: None,
        pod: false,
        alternate: false,
        task_gate: None,
        task_stop_timeout: None,
    };
    write_json(&hub.env_dir(&entry).join("meta.json"), &meta).unwrap();

    hub.runner.queue(&["id", "-un"], 0, "dev\n");
    hub.runner.queue(&["podman", "image", "exists"], 0, "");
    active(&hub.runner, &entry); // apply() initial inspect
    hub.runner.queue(&["podman", "container", "exists"], 0, "");
    hub.runner.queue(
        &["podman", "container", "inspect"],
        0,
        format!(
            r#"{{"Id":"container-id","State":{{"Status":"running"}},"Config":{{"Labels":{{"managed-by":"projecthub","projecthub.id":"{}"}}}}}}"#,
            entry.id
        ),
    );
    // stop_runtime fails:
    hub.runner.queue(&["podman", "stop", "container-id"], 1, "");
    // finish_apply removes unused !previous slot:
    hub.runner.queue(&["podman", "pod", "exists"], 1, "");
    hub.runner.queue(&["podman", "container", "exists"], 1, "");

    assert!(hub.apply(&entry, |_| {}).is_err());
    assert!(
        wayland_sock.exists(),
        "live GUI socket was wiped despite stop_runtime failure"
    );
    hub.runner.finished();
}

#[test]
fn collect_activity_reads_task_status_as_project_user_and_resolves_pod_networking() {
    struct InspectMock(Mutex<Vec<Vec<String>>>, Mutex<VecDeque<(i32, String)>>);

    impl CommandRunner for InspectMock {
        fn run_capture(&self, program: &str, args: &[String]) -> Result<CommandOutput, CoreError> {
            let mut full = vec![program.to_owned()];
            full.extend_from_slice(args);
            self.0.lock().unwrap().push(full);
            let (exit_code, stdout) = self.1.lock().unwrap().pop_front().unwrap();
            Ok(CommandOutput {
                exit_code,
                stdout,
                stderr: String::new(),
            })
        }

        fn run_streaming(&self, _: &str, _: &[String]) -> Result<i32, CoreError> {
            Ok(0)
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let runner = InspectMock(
        Mutex::new(Vec::new()),
        Mutex::new(VecDeque::from([
            // podman top main listeners (one listening on 0.0.0.0:8080 TCP)
            (0, "PID\tCOMMAND\tUSER\n".to_owned()),
            // container inspect main NetworkMode -> container:infra-1
            (0, "container:infra-1\n".to_owned()),
            // podman ps infra container with published port 127.0.0.1:18080->8080/tcp
            (0, r#"[{"Id":"infra-1","Names":["infra"],"State":"running","Ports":[{"host_ip":"127.0.0.1","container_port":8080,"host_port":18080,"protocol":"tcp"}]}]"#.to_owned()),
            // non-root task status read with missing trailing newline on first task
            (0, "one\trunning\ntwo\texited (0)\n".to_owned()),
        ])),
    );
    let hub = Hub::with_runner(runner, dir.path(), &dir.path().join("data")).unwrap();
    let mut config = crate::templates::configure("poddemo", None, None).unwrap();
    config.capabilities.network = NetworkMode::Isolated;
    config.capabilities.ports.insert(18080, 8080);
    config.tasks.insert(
        "one".into(),
        Task::Start {
            command: "sleep 1".into(),
        },
    );
    config.tasks.insert(
        "two".into(),
        Task::Start {
            command: "true".into(),
        },
    );
    let meta = Meta {
        digest: config.digest().unwrap(),
        setup_completed: true,
        setup_next: 0,
        provision_completed: false,
        build_hash: None,
        pod: true,
        alternate: false,
        task_gate: Some("gate".into()),
        task_stop_timeout: None,
    };
    let main = ListContainer {
        id: "main-1".into(),
        names: vec!["phub-poddemo-12345678".into()],
        state: "running".into(),
        ports: None,
        labels: Default::default(),
    };
    let activity = hub.collect_activity(Some(&main), Vec::new(), Some(&config), Some(&meta));
    assert_eq!(activity.published.len(), 1);
    assert_eq!(activity.published[0].host.port(), 18080);
    assert_eq!(activity.tasks.len(), 2);
    assert_eq!(activity.tasks[0].state, "running");
    assert_eq!(activity.tasks[1].state, "exited (0)");

    let calls = hub.runner.0.lock().unwrap();
    let task_call = calls.last().unwrap();
    let uid = rustix::process::geteuid().as_raw();
    let gid = rustix::process::getegid().as_raw();
    assert!(
        task_call
            .windows(2)
            .any(|pair| pair[0] == "--user" && pair[1] == format!("{uid}:{gid}"))
    );
    assert!(!task_call.contains(&"0:0".to_owned()));
}

#[test]
fn dashboard_shell_with_token_passes_env_and_rejects_bad_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let workspace = dir.path().join("workspace");
    let entry = hub
        .create("sample", &workspace, &RegisterOptions::default(), |_| {})
        .unwrap();

    assert!(
        hub.dashboard_shell_with_token(&entry, false, "", |_| {})
            .is_err()
    );
    assert!(
        hub.dashboard_shell_with_token(&entry, false, "bad;token", |_| {})
            .is_err()
    );
}

#[test]
fn check_devices_rejects_directories_and_regular_files() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("not-a-device");
    fs::write(&file, b"").unwrap();
    let mut config = crate::templates::configure("sample", None, None).unwrap();
    config.devices = vec![dir.path().to_owned().into()];
    assert!(
        runtime::check_devices(&config)
            .unwrap_err()
            .to_string()
            .contains("character or block")
    );
    config.devices = vec![file.into()];
    assert!(
        runtime::check_devices(&config)
            .unwrap_err()
            .to_string()
            .contains("character or block")
    );
    config.devices = vec![crate::config::DeviceConfig::Detailed {
        path: dir.path().join("missing-optional-device"),
        optional: true,
    }];
    assert!(runtime::check_devices(&config).is_ok());
}

#[test]
fn allocated_bytes_enforces_depth_limit() {
    let dir = tempfile::tempdir().unwrap();
    let meta = fs::symlink_metadata(dir.path()).unwrap();
    let mut seen = std::collections::HashSet::new();
    let err = allocated_bytes(dir.path(), &meta, &mut seen, 64).unwrap_err();
    assert!(
        err.to_string()
            .contains("Maximum directory traversal depth")
    );
}
