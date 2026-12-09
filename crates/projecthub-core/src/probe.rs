//! Host capabilities and rootless Podman diagnostics.

use std::{
    env, fs,
    os::unix::fs::FileTypeExt,
    path::{Component, Path, PathBuf},
};

use crate::{
    error::{CoreError, invalid},
    runner::CommandRunner,
};

/// Host identity, device availability and desktop session sockets.
#[derive(Debug)]
pub struct HostEnvironment {
    /// Effective UID.
    pub uid: u32,
    /// Effective GID.
    pub gid: u32,
    /// Login name matching the effective UID.
    pub username: String,
    /// Host DRI directory is available.
    pub dri_available: bool,
    /// An NVIDIA CDI descriptor exists.
    pub nvidia_cdi_available: bool,
    /// An NVIDIA graphics device exists.
    pub nvidia_gpu_detected: bool,
    /// Current X11 display.
    pub display: Option<String>,
    /// The local display has an X11 socket.
    pub x11_socket_dir_exists: bool,
    /// Path to the active X11 credentials.
    pub xauthority: Option<PathBuf>,
    /// Wayland socket name within the runtime directory.
    pub wayland_display: Option<String>,
    /// Host session runtime directory.
    pub xdg_runtime_dir: Option<PathBuf>,
    /// PipeWire socket.
    pub pipewire_socket: Option<PathBuf>,
    /// PulseAudio native socket.
    pub pulse_socket: Option<PathBuf>,
    /// Terminal type.
    pub term: Option<String>,
    /// Terminal color capability.
    pub colorterm: Option<String>,
}

impl HostEnvironment {
    /// Probe the current Linux desktop session and the caller's identity.
    pub fn detect(runner: &impl CommandRunner) -> Result<Self, CoreError> {
        let uid = rustix::process::geteuid().as_raw();
        let gid = rustix::process::getegid().as_raw();
        let username = runner
            .run_capture("id", &["-un".into()])?
            .checked("Read host username")?
            .stdout
            .trim()
            .to_owned();
        validate_username(&username)?;
        let xdg_runtime_dir = env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute());
        let display = nonempty_env("DISPLAY");
        let x11_socket_dir_exists = display
            .as_deref()
            .and_then(|display| {
                display
                    .strip_prefix(':')
                    .map(|rest| rest.split('.').next().unwrap_or_default())
            })
            .is_some_and(|number| {
                number.bytes().all(|byte| byte.is_ascii_digit())
                    && is_socket(&Path::new("/tmp/.X11-unix").join(format!("X{number}")))
            });
        let xauthority = env::var_os("XAUTHORITY")
            .map(PathBuf::from)
            .filter(|p| p.is_file());
        let wayland_display = nonempty_env("WAYLAND_DISPLAY").filter(|name| {
            let mut parts = Path::new(name).components();
            matches!(parts.next(), Some(Component::Normal(component)) if component == name.as_str())
                && parts.next().is_none()
                && xdg_runtime_dir
                    .as_ref()
                    .is_some_and(|dir| is_socket(&dir.join(name)))
        });
        let socket = |name: &str| {
            xdg_runtime_dir
                .as_ref()
                .map(|dir| dir.join(name))
                .filter(|p| is_socket(p))
        };

        Ok(Self {
            uid,
            gid,
            username,
            dri_available: Path::new("/dev/dri").is_dir(),
            nvidia_cdi_available: ["/etc/cdi/nvidia.yaml", "/var/run/cdi/nvidia.yaml"]
                .iter()
                .any(|p| Path::new(p).is_file()),
            nvidia_gpu_detected: Path::new("/dev/nvidia0").exists(),
            display,
            x11_socket_dir_exists,
            xauthority,
            wayland_display,
            pipewire_socket: socket("pipewire-0"),
            pulse_socket: socket("pulse/native"),
            xdg_runtime_dir,
            term: nonempty_env("TERM"),
            colorterm: nonempty_env("COLORTERM"),
        })
    }
}

fn nonempty_env(key: &str) -> Option<String> {
    env::var(key).ok().filter(|value| !value.is_empty())
}

fn is_socket(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.file_type().is_socket())
}

pub(crate) fn validate_username(username: &str) -> Result<(), CoreError> {
    if username.is_empty()
        || username.starts_with('-')
        || !username
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        || matches!(username, "." | ".." | "root")
    {
        return Err(invalid(format!(
            "Unsupported rootless login name {username:?}"
        )));
    }
    Ok(())
}

/// Result of an individual host diagnostic.
#[derive(Debug)]
pub struct Diagnostic {
    /// Name of the check.
    pub name: &'static str,
    /// Whether the capability is ready.
    pub ready: bool,
    /// Finding or remediation.
    pub detail: String,
}

impl Diagnostic {
    fn new(name: &'static str, ready: bool, detail: impl Into<String>) -> Self {
        Self {
            name,
            ready,
            detail: detail.into(),
        }
    }
}

/// Diagnose Podman configuration and the active desktop session.
pub fn doctor(runner: &impl CommandRunner, host: &HostEnvironment) -> Vec<Diagnostic> {
    let version = runner
        .run_capture("podman", &["--version".into()])
        .and_then(|out| out.checked("Read Podman version"));
    let rootless = runner
        .run_capture(
            "podman",
            &[
                "info".into(),
                "--format".into(),
                "{{.Host.Security.Rootless}}".into(),
            ],
        )
        .and_then(|out| out.checked("Read Podman rootless status"));
    let runtime = runner
        .run_capture(
            "podman",
            &[
                "--runtime=crun".into(),
                "info".into(),
                "--format".into(),
                "{{.Host.OCIRuntime.Name}}".into(),
            ],
        )
        .and_then(|out| out.checked("Find crun runtime"));
    let x11_test = runner
        .run_capture("xdpyinfo", &[])
        .or_else(|err| match &err {
            CoreError::Execute { source, .. } if source.kind() == std::io::ErrorKind::NotFound => {
                runner.run_capture("xprop", &["-root".into()])
            }
            _ => Err(err),
        })
        .and_then(|out| out.checked("Query X11 display"));
    let x11 = host.display.is_some() && host.x11_socket_dir_exists;
    let x11_accessible = x11
        && (x11_test.is_ok()
            || matches!(&x11_test,
        Err(CoreError::Execute { source, .. }) if source.kind() == std::io::ErrorKind::NotFound));
    let nvidia = host.nvidia_cdi_available || !host.nvidia_gpu_detected;

    let mut checks = vec![
        match version {
            Ok(out) => Diagnostic::new("Podman", true, out.stdout.trim()),
            Err(err) => Diagnostic::new(
                "Podman",
                false,
                format!("{err}. Install Podman and add it to PATH."),
            ),
        },
        match rootless {
            Ok(out) if out.stdout.trim() == "true" && host.uid != 0 => {
                Diagnostic::new("Rootless", true, "Rootless Podman")
            }
            Ok(_) => Diagnostic::new("Rootless", false, "Run phub as your regular user"),
            Err(err) => Diagnostic::new("Rootless", false, err.to_string()),
        },
    ];
    checks.push(Diagnostic::new(
        "OCI runtime",
        runtime.is_ok(),
        if runtime.is_ok() {
            "crun supports supplementary device groups"
        } else {
            "Install crun so Podman can preserve supplementary device groups"
        },
    ));
    for (label, path) in [("subuid", "/etc/subuid"), ("subgid", "/etc/subgid")] {
        let uid = host.uid.to_string();
        let mapped = fs::read_to_string(path).is_ok_and(|contents| {
            contents.lines().any(|line| {
                let mut fields = line.split(':');
                matches!(fields.next(), Some(owner) if owner == host.username || owner == uid)
                    && fields
                        .next()
                        .is_some_and(|start| start.parse::<u32>().is_ok())
                    && fields
                        .next()
                        .and_then(|count| count.parse::<u32>().ok())
                        .is_some_and(|count| count > 0)
            })
        });
        checks.push(Diagnostic::new(
            label,
            mapped,
            if mapped {
                format!("Range assigned in {path}")
            } else {
                format!(
                    "Ask an administrator to assign {} a range in {path}",
                    host.username
                )
            },
        ));
    }
    checks.extend([
        Diagnostic::new("DRI", host.dri_available, if host.dri_available { "/dev/dri" } else { "No /dev/dri; check the graphics driver" }),
        Diagnostic::new("NVIDIA CDI", nvidia, if host.nvidia_cdi_available {
            "CDI descriptor found"
        } else if nvidia {
            "No NVIDIA GPU detected"
        } else {
            "Generate a CDI descriptor with sudo nvidia-ctk cdi generate --output=/etc/cdi/nvidia.yaml"
        }),
        Diagnostic::new("X11", x11_accessible, if x11_accessible {
            if x11_test.is_ok() { "X11 display responded".into() } else { "Local X11 socket found (install xdpyinfo or xprop to verify authorization)".into() }
        } else if x11 {
            format!("X11 authorization failed; check XAUTHORITY or try xhost +SI:localuser:{}", host.username)
        } else {
            "No local X11 display socket; start an X11 or XWayland session".into()
        }),
        Diagnostic::new("Wayland", host.wayland_display.is_some(), host.wayland_display.as_deref().unwrap_or("No Wayland socket in XDG_RUNTIME_DIR")),
        Diagnostic::new("PipeWire", host.pipewire_socket.is_some(), if host.pipewire_socket.is_some() { "pipewire-0" } else { "Start PipeWire in the desktop session" }),
        Diagnostic::new("PulseAudio", host.pulse_socket.is_some(), if host.pulse_socket.is_some() { "pulse/native" } else { "Start PulseAudio or pipewire-pulse in the desktop session" }),
    ]);
    checks
}
