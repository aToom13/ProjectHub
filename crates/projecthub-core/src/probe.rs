//! Host capabilities and rootless Podman diagnostics.

use std::{
    env, fs,
    io::Write,
    os::unix::fs::FileTypeExt,
    path::{Component, Path, PathBuf},
};

use crate::{
    error::{CoreError, invalid, io_error},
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
            .and_then(local_display_number)
            .is_some_and(|number| {
                is_socket(&Path::new("/tmp/.X11-unix").join(format!("X{number}")))
            });
        let xauthority = env::var_os("XAUTHORITY")
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".Xauthority")))
            .and_then(|path| fs::canonicalize(path).ok())
            .filter(|path| path.is_file());
        let wayland_display = nonempty_env("WAYLAND_DISPLAY").filter(|display| {
            wayland_socket(display, xdg_runtime_dir.as_deref())
                .is_some_and(|(source, _)| is_socket(&source))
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
            nvidia_gpu_detected: Path::new("/dev/nvidia0").exists()
                || Path::new("/dev/nvidiactl").exists(),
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

fn local_display_number(display: &str) -> Option<&str> {
    display
        .strip_prefix(':')
        .or_else(|| display.strip_prefix("unix:"))?
        .split('.')
        .next()
        .filter(|number| !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
}

pub(crate) fn prepare_xauthority(
    source: &Path,
    display: &str,
    hostname: &str,
    target: &Path,
) -> Result<PathBuf, CoreError> {
    let number = local_display_number(display)
        .ok_or_else(|| invalid("Xauthority requires a local X11 display"))?;
    let data =
        fs::read(source).map_err(|err| io_error("Read X11 credentials from", source, err))?;
    let host_path = Path::new("/proc/sys/kernel/hostname");
    let host =
        fs::read(host_path).map_err(|err| io_error("Read host name from", host_path, err))?;
    let mut input = data.as_slice();
    let mut output = Vec::new();
    let host_len =
        u16::try_from(hostname.len()).map_err(|_| invalid("X11 hostname is too long"))?;
    while !input.is_empty() {
        let record = xauth_record(&mut input)
            .ok_or_else(|| invalid(format!("Invalid Xauthority data in {}", source.display())))?;
        // Local X11 cookies are keyed by the client hostname.
        let local = record.family == 256 && record.host == host.trim_ascii_end();
        if (local || record.family == 65535)
            && (record.display.is_empty() || record.display == number.as_bytes())
        {
            output.extend(256_u16.to_be_bytes());
            output.extend(host_len.to_be_bytes());
            output.extend(hostname.as_bytes());
            output.extend(record.trailing);
        }
    }
    let parent = target
        .parent()
        .ok_or_else(|| invalid("Xauthority target has no parent"))?;
    let mut file = tempfile::NamedTempFile::new_in(parent)
        .map_err(|err| io_error("Create isolated Xauthority file at", target, err))?;
    file.write_all(&output)
        .map_err(|err| io_error("Write isolated Xauthority file at", target, err))?;
    file.persist(target)
        .map_err(|err| io_error("Install isolated Xauthority file at", target, err.error))?;
    Ok(target.to_owned())
}

struct XauthRecord<'a> {
    family: u16,
    host: &'a [u8],
    display: &'a [u8],
    trailing: &'a [u8],
}

fn xauth_record<'a>(input: &mut &'a [u8]) -> Option<XauthRecord<'a>> {
    let (family, rest) = input.split_first_chunk::<2>()?;
    *input = rest;
    let host = xauth_field(input)?;
    let fields = *input;
    let display = xauth_field(input)?;
    xauth_field(input)?; // Protocol name.
    xauth_field(input)?; // Credential bytes.
    Some(XauthRecord {
        family: u16::from_be_bytes(*family),
        host,
        display,
        trailing: &fields[..fields.len() - input.len()],
    })
}

fn xauth_field<'a>(input: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (length, rest) = input.split_first_chunk::<2>()?;
    let (field, rest) = rest.split_at_checked(usize::from(u16::from_be_bytes(*length)))?;
    *input = rest;
    Some(field)
}

pub(crate) fn wayland_socket<'a>(
    display: &'a str,
    runtime: Option<&Path>,
) -> Option<(PathBuf, &'a str)> {
    let path = Path::new(display);
    let name = path.file_name()?.to_str()?;
    if path.is_absolute() {
        return Some((path.to_owned(), name));
    }
    if matches!(path.components().next(), Some(Component::Normal(part)) if part == display) {
        return Some((runtime?.join(path), name));
    }
    None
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
        || matches!(username, "." | "..")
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
    let x11 = host.display.is_some() && host.x11_socket_dir_exists;
    let x11_test = if x11 {
        Some(
            runner
                .run_capture("xdpyinfo", &[])
                .or_else(|err| match &err {
                    CoreError::Execute { source, .. }
                        if source.kind() == std::io::ErrorKind::NotFound =>
                    {
                        runner.run_capture("xprop", &["-root".into()])
                    }
                    _ => Err(err),
                })
                .and_then(|out| out.checked("Query X11 display")),
        )
    } else {
        None
    };
    let x11_accessible = x11_test.as_ref().is_some_and(Result::is_ok);
    let x11_detail = match &x11_test {
        None => "No local X11 display socket; start an X11 or XWayland session".into(),
        Some(Ok(_)) => "X11 display responded".into(),
        Some(Err(CoreError::Execute { source, .. }))
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            "Local socket found; install xdpyinfo or xprop to verify X11 access".into()
        }
        Some(Err(err)) => {
            let detail = err.to_string();
            if detail.contains("uthorization") || detail.contains("MIT-MAGIC-COOKIE") {
                format!(
                    "X11 authorization failed; check XAUTHORITY or try xhost +SI:localuser:{}",
                    host.username
                )
            } else {
                format!("X11 display did not respond ({detail})")
            }
        }
    };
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
        Diagnostic::new("X11", x11_accessible, x11_detail),
        Diagnostic::new("Wayland", host.wayland_display.is_some(), host.wayland_display.as_deref().unwrap_or("No Wayland socket in XDG_RUNTIME_DIR")),
        Diagnostic::new("PipeWire", host.pipewire_socket.is_some(), if host.pipewire_socket.is_some() { "pipewire-0" } else { "Start PipeWire in the desktop session" }),
        Diagnostic::new("PulseAudio", host.pulse_socket.is_some(), if host.pulse_socket.is_some() { "pulse/native" } else { "Start PulseAudio or pipewire-pulse in the desktop session" }),
    ]);
    checks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_only_credentials_for_the_selected_local_display() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let target = dir.path().join("target");
        let host = fs::read("/proc/sys/kernel/hostname").unwrap();
        let mut credentials = Vec::new();
        for display in [b"0", b"1"] {
            credentials.extend(256_u16.to_be_bytes());
            for value in [
                host.trim_ascii_end(),
                display,
                b"test-protocol",
                b"test-cookie",
            ] {
                credentials.extend(u16::try_from(value.len()).unwrap().to_be_bytes());
                credentials.extend(value);
            }
        }
        fs::write(&source, &credentials).unwrap();

        assert_eq!(
            prepare_xauthority(&source, ":1.0", "phub-sample", &target).unwrap(),
            target
        );
        let output = fs::read(target).unwrap();
        let mut rest = output.as_slice();
        let record = xauth_record(&mut rest).unwrap();
        assert_eq!(record.host, b"phub-sample");
        assert_eq!(record.display, b"1");
        assert!(rest.is_empty());
        let empty = dir.path().join("unmatched");
        assert_eq!(
            prepare_xauthority(&source, ":2", "phub-sample", &empty).unwrap(),
            empty
        );
        assert!(fs::read(&empty).unwrap().is_empty());
        assert_eq!(fs::read(source).unwrap(), credentials);
    }

    #[test]
    fn absolute_wayland_sockets_keep_a_container_local_name() {
        let (source, name) = wayland_socket("/other/session/display.sock", None).unwrap();
        assert_eq!(source, Path::new("/other/session/display.sock"));
        assert_eq!(name, "display.sock");
        assert!(wayland_socket("../outside", Some(Path::new("/run/user/1000"))).is_none());
    }
}
