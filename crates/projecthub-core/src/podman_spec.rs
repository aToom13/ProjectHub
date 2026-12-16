//! Deterministic Podman create and exec argument construction.

use std::path::Path;

use crate::{
    build::image_for,
    config::{IpcMode, NetworkMode, ProjectConfig},
    error::{CoreError, invalid},
    probe::{HostEnvironment, validate_username, wayland_socket},
    registry::ProjectEntry,
    tasks::{self, STATE_DIR, SYSTEM_ZONEINFO, TIME_ZONE_DIR},
};

const KEEP_ALIVE: &str = "trap 'exit 0' TERM INT; while :; do sleep 3600 & wait $!; done";
pub(crate) const VIRTUAL_GUI_DIR: &str = "/run/phub-gui";
const ROS_EXEC: &str = r#"
if [ "${WAYLAND_DISPLAY:-}" = /run/phub-gui/wayland-1 ]; then
    if read -r display 2>/dev/null </run/phub-gui/display; then
        case "$display" in :[0-9]*) export DISPLAY="$display" ;; esac
    fi
fi
if [ -n "${ROS_DISTRO:-}" ] && [ -x /ros_entrypoint.sh ]; then
    exec /ros_entrypoint.sh "$@"
fi
case "${ROS_DISTRO:-}" in
    humble|jazzy|kilted)
        setup="/opt/ros/$ROS_DISTRO/setup.sh"
        if [ -r "$setup" ]; then . "$setup" || exit; fi
        ;;
esac
exec "$@"
"#;
pub(crate) const SHELL: &str = include_str!("shell.sh");

/// Build an isolated container's Podman create arguments.
pub fn build_create_args(
    config: &ProjectConfig,
    entry: &ProjectEntry,
    host: &HostEnvironment,
    isolated_home: &Path,
) -> Result<Vec<String>, CoreError> {
    create_args(
        config,
        entry,
        host,
        isolated_home,
        (None, None),
        tasks::new_gate(config).as_deref(),
    )
}

pub(crate) fn create_args(
    config: &ProjectConfig,
    entry: &ProjectEntry,
    host: &HostEnvironment,
    isolated_home: &Path,
    (pod, image_override): (Option<&str>, Option<&str>),
    task_gate: Option<&str>,
) -> Result<Vec<String>, CoreError> {
    config.validate()?;
    validate_username(&host.username)?;
    let home = format!("/home/{}", host.username);
    let runtime = format!("/run/user/{}", host.uid);
    let mut args = strings([
        "create",
        "--name",
        &entry.container_name,
        "--hostname",
        &format!("phub-{}", config.name),
        "--label",
        "managed-by=projecthub",
        "--label",
        &format!("projecthub.id={}", entry.id),
        "--label",
        &format!("projecthub.name={}", config.name),
    ])
    .to_vec();
    if config.capabilities.keep_groups
        || !config.devices.is_empty()
        || config.capabilities.gpu
        || config.capabilities.usb_bus
    {
        args.push("--group-add=keep-groups".into());
    }
    if !config.capabilities.selinux_confinement {
        args.extend(strings(["--security-opt", "label=disable"]));
    }
    if config.capabilities.drop_capabilities {
        args.push("--cap-drop=ALL".into());
        if !config.capabilities.no_root {
            for cap in ["SETUID", "SETGID", "CHOWN", "FOWNER", "DAC_OVERRIDE"] {
                args.push(format!("--cap-add={cap}"));
            }
        }
    }
    if config.capabilities.no_root {
        args.push("--security-opt=no-new-privileges".into());
    }
    args.extend(strings([
        "--image-volume=ignore",
        "--pull=never",
        "--stop-signal=TERM",
    ]));
    // An explicit hostname maps to the container's identity even with host networking.
    if let Some(pod) = pod {
        args.extend(strings(["--pod", pod]));
    } else {
        args.push("--userns=keep-id".into());
        args.push(
            if config.capabilities.network == NetworkMode::Host {
                "--network=host"
            } else {
                "--network=pasta"
            }
            .into(),
        );
        args.extend(published_ports(config));
    }
    if config.capabilities.ipc == IpcMode::Host {
        args.push("--ipc=host".into());
    } else {
        args.extend(strings(["--ipc=private", "--shm-size=2g"]));
    }
    let target = mount_path(&config.workspace.container_path)?;
    let (workspace_relabel, private_relabel) = if config.capabilities.selinux_confinement {
        (Relabel::Shared, Relabel::Private)
    } else {
        (Relabel::None, Relabel::None)
    };
    bind_with_relabel(
        &mut args,
        &entry.workspace_path,
        target,
        false,
        workspace_relabel,
    )?;
    bind_with_relabel(&mut args, isolated_home, &home, false, private_relabel)?;
    args.extend(strings(["-w", target]));

    if config.capabilities.gpu {
        if host.dri_available {
            args.extend(strings(["--device", "/dev/dri"]));
        }
        if host.nvidia_cdi_available {
            args.extend(strings(["--device", "nvidia.com/gpu=all"]));
            if !config.env.contains_key("NVIDIA_DRIVER_CAPABILITIES") {
                env_arg(&mut args, "NVIDIA_DRIVER_CAPABILITIES", "all");
            }
        }
    }
    for device in &config.devices {
        if device.is_optional() && !device.path().exists() {
            continue;
        }
        let path = mount_path(device.path())?;
        // Podman otherwise uses the resolved device node as the guest path.
        args.extend(["--device".into(), format!("{path}:{path}")]);
    }
    if config.capabilities.usb_bus {
        bind(&mut args, Path::new("/dev/bus/usb"), "/dev/bus/usb", false)?;
    }
    for (key, value) in &config.env {
        env_arg(&mut args, key, value);
    }
    if !config.env.contains_key("ROS_DISTRO")
        && let Some(release) = config
            .provision
            .as_ref()
            .and_then(|provision| provision.ros_release())
    {
        env_arg(&mut args, "ROS_DISTRO", release);
    }
    env_arg(&mut args, "HOME", &home);
    env_arg(&mut args, "USER", &host.username);
    env_arg(&mut args, "LOGNAME", &host.username);
    env_arg(&mut args, "PHUB_PROJECT", &config.name);

    if config.capabilities.virtual_gui {
        let state = isolated_home.with_file_name("gui");
        bind_with_relabel(&mut args, &state, VIRTUAL_GUI_DIR, false, private_relabel)?;
        env_arg(&mut args, "DISPLAY", "");
        env_arg(&mut args, "XAUTHORITY", "");
        env_arg(&mut args, "WAYLAND_DISPLAY", "/run/phub-gui/wayland-1");
        env_arg(&mut args, "XDG_RUNTIME_DIR", VIRTUAL_GUI_DIR);
    } else if config.capabilities.gui {
        if host.x11_socket_dir_exists
            && let Some(display) = &host.display
        {
            bind(
                &mut args,
                Path::new("/tmp/.X11-unix"),
                "/tmp/.X11-unix",
                false,
            )?;
            env_arg(&mut args, "DISPLAY", display);
            if let Some(auth) = &host.xauthority {
                if let Some(parent) = auth
                    .parent()
                    .filter(|dir| dir.file_name().is_some_and(|name| name == "xauth"))
                    && let Some(file_name) = auth.file_name().and_then(|name| name.to_str())
                {
                    let auth_dir = format!("{runtime}/xauth");
                    bind(&mut args, parent, &auth_dir, true)?;
                    env_arg(&mut args, "XAUTHORITY", &format!("{auth_dir}/{file_name}"));
                } else {
                    let auth_target = format!("{runtime}/xauthority");
                    bind(&mut args, auth, &auth_target, true)?;
                    env_arg(&mut args, "XAUTHORITY", &auth_target);
                }
            }
        }
        if let Some(display) = &host.wayland_display
            && let Some((source, display)) =
                wayland_socket(display, host.xdg_runtime_dir.as_deref())
        {
            let container_display =
                if matches!(display, "xauth" | "xauthority" | "pipewire-0" | "pulse") {
                    format!("wayland/{display}")
                } else {
                    display.to_owned()
                };
            bind(
                &mut args,
                &source,
                &format!("{runtime}/{container_display}"),
                false,
            )?;
            env_arg(&mut args, "WAYLAND_DISPLAY", &container_display);
            env_arg(&mut args, "XDG_RUNTIME_DIR", &runtime);
        }
    }
    let has_wayland = config.capabilities.gui
        && !config.capabilities.virtual_gui
        && host
            .wayland_display
            .as_deref()
            .and_then(|display| wayland_socket(display, host.xdg_runtime_dir.as_deref()))
            .is_some();
    if config.capabilities.audio {
        if let Some(pipewire) = &host.pipewire_socket {
            bind(&mut args, pipewire, &format!("{runtime}/pipewire-0"), false)?;
            if config.capabilities.virtual_gui {
                env_arg(
                    &mut args,
                    "PIPEWIRE_REMOTE",
                    &format!("{runtime}/pipewire-0"),
                );
            }
        }
        if let Some(pulse) = &host.pulse_socket {
            let target = format!("{runtime}/pulse/native");
            bind(&mut args, pulse, &target, false)?;
            env_arg(&mut args, "PULSE_SERVER", &format!("unix:{target}"));
        }
        if (host.pipewire_socket.is_some() || host.pulse_socket.is_some())
            && !config.capabilities.virtual_gui
            && !has_wayland
        {
            env_arg(&mut args, "XDG_RUNTIME_DIR", &runtime);
        }
    }
    if task_gate.is_some() {
        tasks::check_timezones(&config.tasks)?;
        args.extend(strings([
            "--user",
            &format!("{}:{}", host.uid, host.gid),
            "--tmpfs",
            &format!("{STATE_DIR}:rw,noexec,nodev,nosuid,mode=1777"),
        ]));
        if config.tasks.values().any(|task| task.timezone().is_some()) {
            bind(&mut args, Path::new(SYSTEM_ZONEINFO), TIME_ZONE_DIR, true)?;
        }
        if let Some(seconds) = tasks::stop_timeout(&config.tasks) {
            args.push(format!("--stop-timeout={seconds}"));
        }
    }
    args.extend(strings([
        "--entrypoint",
        "/bin/sh",
        image_override.unwrap_or(&image_for(config, entry)),
        "-c",
        if task_gate.is_some() {
            include_str!("task-supervisor.sh")
        } else {
            KEEP_ALIVE
        },
    ]));
    if let Some(gate) = task_gate {
        args.extend(strings(["phub-tasks", gate, ROS_EXEC]));
        args.push(tasks::shutdown_script(&config.tasks));
        for (name, task) in &config.tasks {
            args.extend(task.guest_args(name)?);
        }
    }
    Ok(args)
}

pub(crate) fn mount_path(path: &Path) -> Result<&str, CoreError> {
    path.to_str()
        .filter(|value| !value.contains([':', '\0']))
        .ok_or_else(|| {
            invalid(format!(
                "Podman mount paths must be UTF-8 and cannot contain a colon: {}",
                path.display()
            ))
        })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Relabel {
    None,
    Shared,
    Private,
}

fn bind(
    args: &mut Vec<String>,
    source: &Path,
    target: &str,
    read_only: bool,
) -> Result<(), CoreError> {
    bind_with_relabel(args, source, target, read_only, Relabel::None)
}

fn bind_with_relabel(
    args: &mut Vec<String>,
    source: &Path,
    target: &str,
    read_only: bool,
    relabel: Relabel,
) -> Result<(), CoreError> {
    let source = mount_path(source)?;
    let mut opts = Vec::new();
    if read_only {
        opts.push("ro");
    }
    match relabel {
        Relabel::None => {}
        Relabel::Shared => opts.push("z"),
        Relabel::Private => opts.push("Z"),
    }
    let spec = if opts.is_empty() {
        format!("{source}:{target}")
    } else {
        format!("{source}:{target}:{}", opts.join(","))
    };
    args.extend(strings(["-v", &spec]));
    Ok(())
}

pub(crate) fn strings<const N: usize>(words: [&str; N]) -> [String; N] {
    words.map(str::to_owned)
}

pub(super) fn published_ports(config: &ProjectConfig) -> impl Iterator<Item = String> + '_ {
    config
        .capabilities
        .ports
        .iter()
        .map(|(host, guest)| format!("--publish=127.0.0.1:{host}:{guest}/tcp"))
}

fn env_arg(args: &mut Vec<String>, key: &str, value: &str) {
    args.extend(strings(["-e", &format!("{key}={value}")]));
}

pub(crate) fn exec_args(
    container: &str,
    identity: &str,
    streams: Option<bool>,
    host: &HostEnvironment,
) -> Vec<String> {
    let mut args = strings(["exec", "--user", identity]).to_vec();
    if let Some(tty) = streams {
        args.push("-i".into());
        if tty {
            args.push("-t".into());
            if let Some(term) = &host.term {
                env_arg(&mut args, "TERM", term);
            }
            if let Some(colorterm) = &host.colorterm {
                env_arg(&mut args, "COLORTERM", colorterm);
            }
        }
    }
    args.push(container.into());
    args
}

pub(crate) fn with_ros(args: &mut Vec<String>) {
    args.extend(strings(["/bin/sh", "-c", ROS_EXEC, "phub"]));
}

pub(crate) fn exec_user_args(container: &str, uid: u32, gid: u32, command: &str) -> Vec<String> {
    strings([
        "exec",
        "--user",
        &format!("{uid}:{gid}"),
        "--workdir",
        "/",
        "--env",
        "LC_ALL=C",
        container,
        "/bin/sh",
        "-c",
        command,
    ])
    .to_vec()
}

pub(crate) fn root_setup_args(container: &str, command: &str) -> Vec<String> {
    // Catalog commands run with a fixed environment and outside the workspace.
    strings([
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
        "LD_DEBUG=",
        "--env",
        "LD_DEBUG_OUTPUT=",
        "--env",
        "LD_PROFILE=",
        "--env",
        "LD_PROFILE_OUTPUT=",
        "--env",
        "GCONV_PATH=",
        "--env",
        "LD_ORIGIN_PATH=",
        "--env",
        "LD_DYNAMIC_WEAK=",
        "--env",
        "LD_USE_LOAD_BIAS=",
        "--env",
        "MALLOC_TRACE=",
        "--env",
        "LOCPATH=",
        "--env",
        "NLSPATH=",
        "--env",
        "HOSTALIASES=",
        "--env",
        "RES_OPTIONS=",
        "--env",
        "RESOLV_HOST_CONF=",
        "--env",
        "TMPDIR=",
        "--env",
        "LC_ALL=C",
        container,
        "/usr/bin/env",
        "-i",
        "HOME=/",
        "PATH=/usr/sbin:/usr/bin:/sbin:/bin",
        "/bin/sh",
        "-c",
        command,
    ])
    .to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        provisioning::{Base, Package, ProvisionConfig},
        templates::configure,
    };

    fn host() -> HostEnvironment {
        HostEnvironment {
            uid: 1000,
            gid: 1000,
            username: "dev".into(),
            dri_available: true,
            nvidia_cdi_available: false,
            nvidia_gpu_detected: false,
            display: Some(":1".into()),
            x11_socket_dir_exists: true,
            xauthority: Some("/home/dev/.Xauthority".into()),
            wayland_display: Some("wayland-1".into()),
            xdg_runtime_dir: Some("/run/user/1000".into()),
            pipewire_socket: Some("/run/user/1000/pipewire-0".into()),
            pulse_socket: Some("/run/user/1000/pulse/native".into()),
            term: Some("xterm".into()),
            colorterm: None,
        }
    }

    #[test]
    fn provisions_ros_distro_unless_configuration_already_sets_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = configure("sample", None, None).unwrap();
        config.provision = Some(ProvisionConfig {
            base: Base::Ubuntu2404,
            packages: vec![Package::RosJazzyBase],
        });
        let entry = ProjectEntry::new(&config, dir.path().into(), &[]).unwrap();
        for (override_value, expected) in [
            (None, "ROS_DISTRO=jazzy"),
            (Some("custom"), "ROS_DISTRO=custom"),
        ] {
            if let Some(value) = override_value {
                config.env.insert("ROS_DISTRO".into(), value.into());
            }
            let args =
                build_create_args(&config, &entry, &host(), Path::new("/isolated/home")).unwrap();
            assert_eq!(
                args.windows(2)
                    .filter(|pair| pair[0] == "-e" && pair[1].starts_with("ROS_DISTRO="))
                    .map(|pair| pair[1].as_str())
                    .collect::<Vec<_>>(),
                [expected]
            );
        }
    }

    #[test]
    fn virtual_gui_uses_only_the_project_display_with_an_isolated_network() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = configure("sample", None, None).unwrap();
        config.capabilities.network = NetworkMode::Host;
        config.capabilities.virtual_gui = true;
        assert!(config.validate().is_err());
        config.capabilities.network = NetworkMode::Isolated;
        let entry = ProjectEntry::new(&config, dir.path().into(), &[]).unwrap();
        let args =
            build_create_args(&config, &entry, &host(), Path::new("/isolated/home")).unwrap();
        assert!(args.contains(&"--network=pasta".into()));
        assert!(!args.contains(&"--group-add=keep-groups".into()));
        assert!(args.contains(&"/isolated/gui:/run/phub-gui".into()));
        assert!(args.contains(&"WAYLAND_DISPLAY=/run/phub-gui/wayland-1".into()));
        assert!(!args.iter().any(|arg| arg.contains(".X11-unix")
            || arg.contains("wayland-1:/")
            || arg.starts_with("DISPLAY=:")));
    }

    #[test]
    fn isolated_default_and_selinux_confinement_relabel_only_managed_mounts() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = configure("sample", None, None).unwrap();
        config.capabilities.selinux_confinement = true;
        config.capabilities.gui = true;
        config.capabilities.audio = true;
        config.capabilities.usb_bus = true;
        let entry = ProjectEntry::new(&config, dir.path().into(), &[]).unwrap();
        let args =
            build_create_args(&config, &entry, &host(), Path::new("/isolated/home")).unwrap();
        assert!(args.contains(&"--network=pasta".into()));
        assert!(args.contains(&"--ipc=private".into()));
        assert!(!args.iter().any(|arg| arg == "label=disable"));
        assert!(args.contains(&format!("{}:/workspace:z", dir.path().display())));
        assert!(args.contains(&"/isolated/home:/home/dev:Z".into()));
        // Host sockets and /dev/bus/usb must NEVER be relabeled.
        assert!(args.contains(&"/tmp/.X11-unix:/tmp/.X11-unix".into()));
        assert!(args.contains(&"/dev/bus/usb:/dev/bus/usb".into()));
        assert!(args.contains(&"/run/user/1000/wayland-1:/run/user/1000/wayland-1".into()));
        assert!(args.contains(&"/run/user/1000/pipewire-0:/run/user/1000/pipewire-0".into()));
        assert!(args.contains(&"/home/dev/.Xauthority:/run/user/1000/xauthority:ro".into()));

        // Virtual GUI state dir gets :Z when selinux_confinement is enabled.
        config.capabilities.gui = false;
        config.capabilities.virtual_gui = true;
        let args =
            build_create_args(&config, &entry, &host(), Path::new("/isolated/home")).unwrap();
        assert!(args.contains(&"/isolated/gui:/run/phub-gui:Z".into()));
    }

    #[test]
    fn capability_dropping_and_no_root_emit_expected_security_flags() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = configure("sample", None, None).unwrap();
        config.capabilities.drop_capabilities = true;
        let entry = ProjectEntry::new(&config, dir.path().into(), &[]).unwrap();
        let args =
            build_create_args(&config, &entry, &host(), Path::new("/isolated/home")).unwrap();
        assert!(args.contains(&"--cap-drop=ALL".into()));
        assert!(args.contains(&"--cap-add=SETUID".into()));
        assert!(!args.contains(&"--security-opt=no-new-privileges".into()));

        config.capabilities.no_root = true;
        let args =
            build_create_args(&config, &entry, &host(), Path::new("/isolated/home")).unwrap();
        assert!(args.contains(&"--cap-drop=ALL".into()));
        assert!(!args.contains(&"--cap-add=SETUID".into()));
        assert!(args.contains(&"--security-opt=no-new-privileges".into()));
    }

    #[test]
    fn optional_missing_devices_are_skipped_while_present_devices_are_mounted() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = configure("sample", None, None).unwrap();
        let present = dir.path().join("present-dev");
        std::os::unix::fs::symlink("/dev/null", &present).unwrap();
        config.devices = vec![
            crate::config::DeviceConfig::Detailed {
                path: dir.path().join("unplugged-ttyUSB0"),
                optional: true,
            },
            crate::config::DeviceConfig::Detailed {
                path: present.clone(),
                optional: true,
            },
        ];
        let entry = ProjectEntry::new(&config, dir.path().into(), &[]).unwrap();
        let args =
            build_create_args(&config, &entry, &host(), Path::new("/isolated/home")).unwrap();
        assert!(!args.iter().any(|arg| arg.contains("unplugged-ttyUSB0")));
        assert!(args.contains(&format!("{}:{}", present.display(), present.display())));
    }

    #[test]
    fn mesa_and_desktop_args_mount_only_project_home_and_sockets() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = configure("sample", None, None).unwrap();
        config.capabilities = crate::config::Access::Host.capabilities();
        config.devices.push("/dev/ttyUSB0".into());
        let serial_alias = dir.path().join("serial-by-id");
        std::os::unix::fs::symlink("/dev/null", &serial_alias).unwrap();
        config.devices.push(serial_alias.clone().into());
        let entry = ProjectEntry::new(&config, dir.path().into(), &[]).unwrap();
        let args =
            build_create_args(&config, &entry, &host(), Path::new("/data/envs/id/home")).unwrap();

        assert_eq!(
            args,
            strings([
                "create",
                "--name",
                &entry.container_name,
                "--hostname",
                "phub-sample",
                "--label",
                "managed-by=projecthub",
                "--label",
                &format!("projecthub.id={}", entry.id),
                "--label",
                "projecthub.name=sample",
                "--group-add=keep-groups",
                "--security-opt",
                "label=disable",
                "--image-volume=ignore",
                "--pull=never",
                "--stop-signal=TERM",
                "--userns=keep-id",
                "--network=host",
                "--ipc=host",
                "-v",
                &format!("{}:/workspace", dir.path().display()),
                "-v",
                "/data/envs/id/home:/home/dev",
                "-w",
                "/workspace",
                "--device",
                "/dev/dri",
                "--device",
                "/dev/ttyUSB0:/dev/ttyUSB0",
                "--device",
                &format!("{}:{}", serial_alias.display(), serial_alias.display()),
                "-e",
                "HOME=/home/dev",
                "-e",
                "USER=dev",
                "-e",
                "LOGNAME=dev",
                "-e",
                "PHUB_PROJECT=sample",
                "-v",
                "/tmp/.X11-unix:/tmp/.X11-unix",
                "-e",
                "DISPLAY=:1",
                "-v",
                "/home/dev/.Xauthority:/run/user/1000/xauthority:ro",
                "-e",
                "XAUTHORITY=/run/user/1000/xauthority",
                "-v",
                "/run/user/1000/wayland-1:/run/user/1000/wayland-1",
                "-e",
                "WAYLAND_DISPLAY=wayland-1",
                "-e",
                "XDG_RUNTIME_DIR=/run/user/1000",
                "-v",
                "/run/user/1000/pipewire-0:/run/user/1000/pipewire-0",
                "-v",
                "/run/user/1000/pulse/native:/run/user/1000/pulse/native",
                "-e",
                "PULSE_SERVER=unix:/run/user/1000/pulse/native",
                "--entrypoint",
                "/bin/sh",
                "docker.io/library/ubuntu:24.04",
                "-c",
                KEEP_ALIVE,
            ])
        );
    }

    #[test]
    fn pod_inherits_namespaces_and_uses_archived_image_with_usb_bus() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = configure("sample", None, None).unwrap();
        config.capabilities.usb_bus = true;
        let entry = ProjectEntry::new(&config, dir.path().into(), &[]).unwrap();
        let args = create_args(
            &config,
            &entry,
            &host(),
            Path::new("/isolated/home"),
            (Some("phub-pod-test"), Some("localhost/archived:test")),
            None,
        )
        .unwrap();
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--pod", "phub-pod-test"])
        );
        assert!(
            args.windows(2)
                .any(|pair| pair == ["-v", "/dev/bus/usb:/dev/bus/usb"])
        );
        assert!(args.iter().any(|arg| arg == "localhost/archived:test"));
        assert!(!args.iter().any(|arg| arg.starts_with("--userns")
            || arg.starts_with("--network")
            || arg == "docker.io/library/ubuntu:24.04"));
    }

    #[test]
    fn nvidia_cdi_and_disabled_capabilities_change_only_requested_flags() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = configure("sample", None, None).unwrap();
        config.capabilities = crate::config::Access::Host.capabilities();
        let entry = ProjectEntry::new(&config, dir.path().into(), &[]).unwrap();
        let host = HostEnvironment {
            dri_available: false,
            nvidia_cdi_available: true,
            ..host()
        };
        let home = Path::new("/data/envs/id/home");
        let args = build_create_args(&config, &entry, &host, home).unwrap();
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--device", "nvidia.com/gpu=all"])
        );
        assert!(
            args.windows(2)
                .any(|pair| pair == ["-e", "NVIDIA_DRIVER_CAPABILITIES=all"])
        );
        assert!(!args.iter().any(|arg| arg == "/dev/dri"));

        config.capabilities.gpu = false;
        config.capabilities.gui = false;
        config.capabilities.audio = false;
        config.capabilities.network = NetworkMode::Isolated;
        config.capabilities.ipc = IpcMode::Private;
        let args = build_create_args(&config, &entry, &host, home).unwrap();
        for flag in [
            "--device",
            "--network=host",
            "--ipc=host",
            "DISPLAY=:1",
            "WAYLAND_DISPLAY=wayland-1",
        ] {
            assert!(!args.iter().any(|arg| arg == flag), "{flag}");
        }
        assert!(args.iter().any(|arg| arg == "--network=pasta"));
        assert!(args.iter().any(|arg| arg == "--shm-size=2g"));
    }

    #[test]
    fn root_setup_args_strips_loader_and_libc_env_variables() {
        let args = root_setup_args("ctr-1", "id");
        for key in [
            "LD_PRELOAD=",
            "LD_LIBRARY_PATH=",
            "LD_AUDIT=",
            "GLIBC_TUNABLES=",
            "LD_DEBUG=",
            "LD_DEBUG_OUTPUT=",
            "LD_PROFILE=",
            "LD_PROFILE_OUTPUT=",
            "GCONV_PATH=",
            "LD_ORIGIN_PATH=",
            "LD_DYNAMIC_WEAK=",
            "LD_USE_LOAD_BIAS=",
            "MALLOC_TRACE=",
            "LOCPATH=",
            "NLSPATH=",
            "HOSTALIASES=",
            "RES_OPTIONS=",
            "RESOLV_HOST_CONF=",
            "TMPDIR=",
        ] {
            assert!(
                args.windows(2)
                    .any(|pair| pair[0] == "--env" && pair[1] == key),
                "missing stripped env {key} in {args:?}"
            );
        }
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--user" && pair[1] == "0:0")
        );
        let user_args = exec_user_args("ctr-1", 1000, 1000, "cat /run/phub-tasks/status/demo");
        assert!(
            user_args
                .windows(2)
                .any(|pair| pair[0] == "--user" && pair[1] == "1000:1000")
        );
        assert!(!user_args.contains(&"0:0".to_owned()));
    }

    #[test]
    fn directory_xauth_and_wayland_collision_and_xdg_runtime_dir_are_handled() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = configure("sample", None, None).unwrap();
        config.capabilities.network = NetworkMode::Isolated;
        config.capabilities.gui = true;
        config.capabilities.audio = true;
        config.capabilities.ports.insert(18080, 80);
        let entry = ProjectEntry::new(&config, dir.path().into(), &[]).unwrap();
        let mut host_env = host();
        host_env.xauthority = Some("/data/envs/id/xauth/xauthority".into());
        host_env.wayland_display = Some("pipewire-0".into());
        let args =
            build_create_args(&config, &entry, &host_env, Path::new("/data/envs/id/home")).unwrap();

        assert!(args.contains(&"--network=pasta".into()));
        assert!(args.contains(&"--publish=127.0.0.1:18080:80/tcp".into()));
        assert!(args.contains(&"/data/envs/id/xauth:/run/user/1000/xauth:ro".into()));
        assert!(args.contains(&"XAUTHORITY=/run/user/1000/xauth/xauthority".into()));
        assert!(
            args.contains(&"/run/user/1000/pipewire-0:/run/user/1000/wayland/pipewire-0".into())
        );
        assert!(args.contains(&"WAYLAND_DISPLAY=wayland/pipewire-0".into()));

        // Invalid wayland display + pipewire audio still sets XDG_RUNTIME_DIR.
        let mut audio_only = host();
        audio_only.wayland_display = Some("../invalid".into());
        let args = build_create_args(
            &config,
            &entry,
            &audio_only,
            Path::new("/data/envs/id/home"),
        )
        .unwrap();
        assert!(args.contains(&"XDG_RUNTIME_DIR=/run/user/1000".into()));
    }
}
