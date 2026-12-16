//! Best-effort provisioning of the interactive environment's Fastfetch command.

use std::{fs::File, io, path::Path};

use sha2::{Digest, Sha256};

use super::Hub;
use crate::{
    error::{CoreError, invalid, io_error},
    podman_spec::{mount_path, root_setup_args, strings},
    registry::private_dir,
    runner::CommandRunner,
    terminal::Shell,
};

const VERSION: &str = "2.72.0";
const TOOL_DIR: &str = "/usr/local/lib/projecthub";
const PROBE: &str = r#"
if command -v fastfetch >/dev/null || /usr/local/lib/projecthub/fastfetch --version >/dev/null 2>&1; then
    exit 0
fi
for loader in /lib/ld-musl-*.so.1; do
    [ -e "$loader" ] || continue
    if command -v apk >/dev/null; then
        echo apk
    else
        echo musl
    fi
    exit 0
done
uname -m
"#;

impl<R: CommandRunner> Hub<R> {
    pub(super) fn ensure_shell(
        &self,
        container: &str,
        shell: Shell,
        notify: impl Fn(&str),
    ) -> Result<(), CoreError> {
        if matches!(shell, Shell::Auto | Shell::Sh) {
            return Ok(());
        }
        let name = shell.command();
        let mut args = root_setup_args(
            container,
            r#"
            command -v "$1" >/dev/null && exit 0
            if command -v apk >/dev/null; then
                exec apk add --no-cache --timeout 10 "$1"
            fi
            if [ -f /etc/arch-release ] && command -v pacman >/dev/null; then
                exec pacman -Syu --needed --noconfirm "$1"
            fi
            if command -v apt-get >/dev/null; then
                export DEBIAN_FRONTEND=noninteractive
                apt-get -o APT::Status-Fd=2 -o Acquire::Retries=0 -o Acquire::http::Timeout=10 update &&
                    exec apt-get -o APT::Status-Fd=2 -o Acquire::http::Timeout=10 install -y --no-install-recommends "$1"
                exit 1
            fi
            printf 'Install %s in the container image, or select Auto or POSIX sh in terminal settings.\n' "$1" >&2
            exit 1
            "#,
        );
        args.extend(strings(["phub-install-shell", name]));
        let mut probe = root_setup_args(container, "command -v \"$1\"");
        probe.extend(strings(["phub-check-shell", name]));
        if self.capture(&probe)?.exit_code == 0 {
            return Ok(());
        }
        notify(&format!("Installing {name} inside the project"));
        self.runner
            .run_progress("podman", &args)?
            .checked("Install selected shell")?;
        Ok(())
    }

    pub(super) fn ensure_fastfetch(
        &self,
        container: &str,
        notify: impl Fn(&str),
    ) -> Result<(), CoreError> {
        let guest = |command: &[&str]| -> Result<_, CoreError> {
            let mut args = root_setup_args(container, "exec \"$@\"");
            args.push("phub-fastfetch".into());
            args.extend(command.iter().map(|arg| (*arg).into()));
            self.capture(&args)
        };
        let probe = self
            .capture(&root_setup_args(container, PROBE))?
            .checked("Find Fastfetch")?;
        let arch = probe.stdout.trim();
        if arch.is_empty() {
            return Ok(());
        }
        notify("Preparing Fastfetch for this project");
        if arch == "apk" {
            let script = "if command -v timeout >/dev/null; then exec timeout 6 apk add --no-cache --timeout 3 fastfetch; else exec apk add --no-cache --timeout 3 fastfetch; fi";
            self.capture(&root_setup_args(container, script))?
                .checked("Install Fastfetch with apk")?;
            return Ok(());
        }

        // The verified upstream builds cover the glibc images on ProjectHub's common hosts.
        let (asset, digest) = match arch {
            "x86_64" => (
                "amd64-polyfilled",
                "44bb19f0db710b85bfc321e901e650e1af90d2a40615fc593bda5b7bbcfceae5",
            ),
            "aarch64" => (
                "aarch64-polyfilled",
                "9123cb79981745b6c1a9b8e4e449bdc62c74124bc77b9f9ceef94aee7fe846c3",
            ),
            "musl" => {
                return Err(invalid(
                    "Install Fastfetch in this musl-based container image",
                ));
            }
            _ => {
                return Err(invalid(format!(
                    "Install fastfetch with the package manager for {arch}"
                )));
            }
        };
        let tools = self.data.join("tools");
        private_dir(&tools)?;
        let release = format!("fastfetch-linux-{asset}");
        let archive = tools.join(format!("{release}-{VERSION}.tar.gz"));
        let scratch = tempfile::tempdir_in(&tools)
            .map_err(|err| io_error("Create Fastfetch staging directory", &tools, err))?;
        if !verified(&archive, digest)? {
            let download = scratch.path().join("download");
            let url = format!(
                "https://github.com/fastfetch-cli/fastfetch/releases/download/{VERSION}/{release}.tar.gz"
            );
            self.runner
                .run_capture(
                    "curl",
                    &strings([
                        "--fail",
                        "--silent",
                        "--show-error",
                        "--location",
                        "--proto",
                        "=https",
                        "--proto-redir",
                        "=https",
                        "--connect-timeout",
                        "5",
                        "--max-time",
                        "15",
                        "--max-filesize",
                        "4000000",
                        "--output",
                        mount_path(&download)?,
                        &url,
                    ]),
                )?
                .checked("Download Fastfetch")?;
            if !verified(&download, digest)? {
                return Err(invalid("Fastfetch download failed its SHA-256 check"));
            }
            std::fs::rename(&download, &archive)
                .map_err(|err| io_error("Cache Fastfetch", &archive, err))?;
        }

        let member = format!("{release}/usr/bin/fastfetch");
        self.runner
            .run_capture(
                "tar",
                &strings([
                    "-xzf",
                    mount_path(&archive)?,
                    "-C",
                    mount_path(scratch.path())?,
                    "--",
                    &member,
                ]),
            )?
            .checked("Extract Fastfetch")?;
        guest(&["mkdir", "-p", TOOL_DIR])?.checked("Create container tools directory")?;
        let binary = scratch.path().join(&member);
        let target = format!("{TOOL_DIR}/fastfetch");
        self.capture(&strings([
            "cp",
            mount_path(&binary)?,
            &format!("{container}:{target}"),
        ]))?
        .checked("Copy Fastfetch into container")?;
        guest(&[&target, "--version"])?.checked("Verify Fastfetch in container")?;
        Ok(())
    }
}

fn verified(path: &Path, expected: &str) -> Result<bool, CoreError> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(io_error("Read Fastfetch archive", path, err)),
    };
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash).map_err(|err| io_error("Hash Fastfetch archive", path, err))?;
    Ok(format!("{:x}", hash.finalize()) == expected)
}
