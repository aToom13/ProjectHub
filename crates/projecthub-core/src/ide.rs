//! Host editor launch and container-backed language server shims.

use std::{
    env, fs, io,
    os::unix::{
        fs::{FileTypeExt, MetadataExt, PermissionsExt},
        net::UnixStream,
    },
    path::{Path, PathBuf},
};

use jsonc_parser::{ParseOptions, cst::CstRootNode};

use super::{Hub, identity};
use crate::{
    error::{CoreError, invalid, io_error},
    podman_spec::{exec_args, mount_path, strings, with_ros},
    probe::HostEnvironment,
    registry::{ProjectEntry, private_dir, write_bytes, write_bytes_if_unchanged},
    runner::CommandRunner,
};

/// Supported host editors.
#[derive(Debug, Clone, Copy)]
pub enum Editor {
    /// Visual Studio Code.
    Code,
    /// Cursor.
    Cursor,
    /// Zed.
    Zed,
    /// Neovim.
    Nvim,
}

impl Editor {
    fn executable(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Cursor => "cursor",
            Self::Zed => "zed",
            Self::Nvim => "nvim",
        }
    }
}

impl<R: CommandRunner> Hub<R> {
    /// Ensure the project is running, then open its files in a host editor.
    ///
    /// # Errors
    /// Returns startup, profile-write or editor-launch errors.
    pub fn code(
        &self,
        entry: &ProjectEntry,
        editor: Editor,
        profile: bool,
        notify: impl Fn(&str),
    ) -> Result<i32, CoreError> {
        if profile && !matches!(editor, Editor::Code | Editor::Cursor) {
            return Err(invalid(
                "The VS Code terminal profile is available for Code and Cursor",
            ));
        }
        {
            let _lock = self.lock_project(entry)?;
            let config = self.load_config(entry)?;
            self.ensure_started(entry, &config, &mut self.host()?, &notify)?;
            if profile && let Some(backup) = install_profile(entry, mount_path(&self.data)?)? {
                notify(&format!(
                    "Previous editor settings preserved at {}",
                    backup.display()
                ));
            }
        }
        let path = entry
            .workspace_path
            .to_str()
            .ok_or_else(|| invalid("Editor path must be UTF-8"))?;
        self.runner
            .run_streaming(editor.executable(), &strings([path]))
    }

    /// Open the project in VS Code using its Dev Containers extension and rootless Podman.
    ///
    /// # Errors
    /// Returns extension discovery, socket, startup or launch errors.
    pub fn attach_podman(
        &self,
        entry: &ProjectEntry,
        editor: Editor,
        notify: impl Fn(&str),
    ) -> Result<i32, CoreError> {
        if !matches!(editor, Editor::Code) {
            return Err(invalid("--attach-podman requires Visual Studio Code"));
        }
        let extensions = self
            .runner
            .run_capture("code", &strings(["--list-extensions"]))?
            .checked("List VS Code extensions")?;
        if !extensions.stdout.lines().any(|line| {
            line.trim()
                .eq_ignore_ascii_case("ms-vscode-remote.remote-containers")
        }) {
            return Err(invalid(
                "Install the Microsoft Dev Containers extension in Visual Studio Code first",
            ));
        }
        let runtime = env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or_else(|| {
                invalid("XDG_RUNTIME_DIR must name the rootless Podman runtime directory")
            })?;
        let socket = runtime.join("podman/podman.sock");
        if !socket.exists() {
            notify("Starting the rootless Podman user socket");
            self.runner
                .run_capture("systemctl", &strings(["--user", "start", "podman.socket"]))?
                .checked("Start rootless Podman socket")?;
        }
        let meta = fs::symlink_metadata(&socket)
            .map_err(|err| io_error("Inspect rootless Podman socket", &socket, err))?;
        if !meta.file_type().is_socket() || meta.uid() != rustix::process::getuid().as_raw() {
            return Err(invalid(
                "The Podman endpoint must be a socket owned by the current user",
            ));
        }
        UnixStream::connect(&socket)
            .map_err(|err| io_error("Connect to rootless Podman socket", &socket, err))?;
        let uri = {
            let _lock = self.lock_project(entry)?;
            let config = self.load_config(entry)?;
            self.ensure_started(entry, &config, &mut self.host()?, &notify)?;
            attached_container_uri(
                &super::runtime_name(entry, self.meta(entry)?.is_some_and(|meta| meta.alternate)),
                socket
                    .to_str()
                    .ok_or_else(|| invalid("The Podman socket path must be UTF-8"))?,
                mount_path(&config.workspace.container_path)?,
            )
        };
        self.runner
            .run_streaming("code", &strings(["--new-window", "--folder-uri", &uri]))
    }

    /// Install a language server wrapper in the project's isolated environment.
    ///
    /// # Errors
    /// Returns startup, command lookup or filesystem errors.
    pub fn lsp_shim(
        &self,
        entry: &ProjectEntry,
        program: &str,
        map_uris: bool,
        notify: impl Fn(&str),
    ) -> Result<PathBuf, CoreError> {
        let name = app_name(program)?;
        let _lock = self.lock_project(entry)?;
        let config = self.load_config(entry)?;
        let mut host = self.host()?;
        let id = self.ensure_started(entry, &config, &mut host, notify)?;
        self.check_program(&id, &host, program)?;
        let bin = self.env_dir(entry).join("bin");
        private_dir(&bin)?;
        let path = bin.join(name);
        let phub = executable()?;
        let command = if map_uris { "lsp-stdio" } else { "run" };
        let script = format!(
            "#!/bin/sh\nexport PROJECTHUB_DATA_DIR={}\nexec {} {command} {} -- {} \"$@\"\n",
            shell_quote(mount_path(&self.data)?),
            shell_quote(&phub),
            shell_quote(&entry.name),
            shell_quote(program),
        );
        write_bytes(&path, script.as_bytes(), 0o700)?;
        Ok(path)
    }

    pub(super) fn check_program(
        &self,
        container: &str,
        host: &HostEnvironment,
        program: &str,
    ) -> Result<(), CoreError> {
        let mut args = exec_args(container, &identity(host, false), None, host);
        with_ros(&mut args);
        args.extend(strings([
            "/bin/sh",
            "-c",
            "command -v \"$1\"",
            "phub-check",
            program,
        ]));
        let result = self.capture(&args)?;
        if matches!(result.exit_code, 1 | 127) {
            return Err(invalid(format!(
                "{program} is unavailable in the container. Install it and retry."
            )));
        }
        result.checked("Find container executable")?;
        Ok(())
    }
}

fn attached_container_uri(container: &str, socket: &str, workspace: &str) -> String {
    let authority = serde_json::json!({
        "containerName": container,
        "settings": { "host": format!("unix://{socket}") }
    })
    .to_string();
    let mut uri = String::from("vscode-remote://attached-container+");
    for byte in authority.bytes() {
        uri.push_str(&format!("{byte:02x}"));
    }
    for byte in workspace.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            uri.push(char::from(byte));
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

pub(super) fn app_name(program: &str) -> Result<&str, CoreError> {
    let path = Path::new(program);
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if (!path.is_absolute() && program != name)
        || program.ends_with('/')
        || program.chars().any(char::is_control)
        || name.is_empty()
        || name.len() > 100
        || name.starts_with(['-', '.'])
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'+'))
    {
        return Err(invalid(
            "Use a command name or absolute executable path with a simple file name",
        ));
    }
    Ok(name)
}

pub(super) fn executable() -> Result<String, CoreError> {
    env::current_exe()
        .map_err(|err| io_error("Find ProjectHub executable", Path::new("phub"), err))?
        .into_os_string()
        .into_string()
        .map_err(|_| invalid("ProjectHub executable path must be UTF-8"))
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn install_profile(entry: &ProjectEntry, data: &str) -> Result<Option<PathBuf>, CoreError> {
    let dir = entry.workspace_path.join(".vscode");
    match fs::create_dir(&dir) {
        Ok(()) => {}
        Err(err)
            if err.kind() == io::ErrorKind::AlreadyExists
                && fs::symlink_metadata(&dir).is_ok_and(|meta| meta.is_dir()) => {}
        Err(err) => return Err(io_error("Create VS Code settings directory", &dir, err)),
    }
    let path = dir.join("settings.json");
    let (previous, mode) = match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => (
            Some(
                fs::read_to_string(&path)
                    .map_err(|err| io_error("Read VS Code settings", &path, err))?,
            ),
            meta.permissions().mode() & 0o777,
        ),
        Ok(_) => {
            return Err(invalid(format!(
                "Expected a regular settings file at {}",
                path.display()
            )));
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => (None, 0o644),
        Err(err) => return Err(io_error("Inspect VS Code settings", &path, err)),
    };
    let text = previous.as_deref().unwrap_or("{}\n");
    let merged = merge_profile(text, &path, &entry.name, &executable()?, data)?;
    if merged != text {
        return write_bytes_if_unchanged(&path, merged.as_bytes(), mode, previous.as_deref());
    }
    Ok(None)
}

fn merge_profile(
    text: &str,
    path: &Path,
    name: &str,
    exe: &str,
    data: &str,
) -> Result<String, CoreError> {
    const PROFILES: &str = "terminal.integrated.profiles.linux";
    const DEFAULT: &str = "terminal.integrated.defaultProfile.linux";
    let tree = CstRootNode::parse(text, &ParseOptions::default()).map_err(|err| {
        invalid(format!(
            "Invalid VS Code settings at {}: {err}",
            path.display()
        ))
    })?;
    let settings = tree
        .object_value_or_create()
        .ok_or_else(|| invalid("VS Code settings must be a JSON object"))?;
    let profiles = settings
        .object_value_or_create(PROFILES)
        .ok_or_else(|| invalid(format!("{PROFILES} must be a JSON object")))?;
    let label = format!("ProjectHub ({name})");
    let profile = profiles
        .object_value_or_create(&label)
        .ok_or_else(|| invalid(format!("Terminal profile {label:?} must be a JSON object")))?;
    for (key, value) in [("path", exe.into()), ("args", vec!["shell", name].into())] {
        if let Some(prop) = profile.get(key) {
            prop.set_value(value);
        } else {
            profile.append(key, value);
        }
    }
    let env = profile
        .object_value_or_create("env")
        .ok_or_else(|| invalid("ProjectHub terminal profile env must be a JSON object"))?;
    if let Some(prop) = env.get("PROJECTHUB_DATA_DIR") {
        prop.set_value(data.into());
    } else {
        env.append("PROJECTHUB_DATA_DIR", data.into());
    }
    if settings.get(DEFAULT).is_none() {
        settings.append(DEFAULT, label.into());
    }
    Ok(tree.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attached_container_uri_keeps_custom_workspace_path_and_rootless_endpoint() {
        let uri = attached_container_uri(
            "phub-example",
            "/run/user/1000/podman/podman.sock",
            "/src/my project",
        );
        let authority = uri
            .strip_prefix("vscode-remote://attached-container+")
            .unwrap()
            .strip_suffix("/src/my%20project")
            .unwrap();
        let decoded: Vec<u8> = (0..authority.len())
            .step_by(2)
            .map(|offset| u8::from_str_radix(&authority[offset..offset + 2], 16).unwrap())
            .collect();
        let data: serde_json::Value = serde_json::from_slice(&decoded).unwrap();
        assert_eq!(data["containerName"], "phub-example");
        assert_eq!(
            data["settings"]["host"],
            "unix:///run/user/1000/podman/podman.sock"
        );
    }

    #[test]
    fn profile_retains_jsonc_comments_external_settings_and_existing_default() {
        let base = "{\n  // Keep my font\n  \"editor.fontSize\": 17,\n  \"terminal.integrated.defaultProfile.linux\": \"fish\",\n  \"terminal.integrated.profiles.linux\": { \"fish\": {\"path\": \"fish\"} },\n}\n";
        let path = Path::new("settings.json");
        let first = merge_profile(base, path, "robot", "/test/phub", "/test/data").unwrap();
        assert!(first.contains("// Keep my font"));
        assert!(first.contains("\"terminal.integrated.defaultProfile.linux\": \"fish\""));
        assert!(first.contains("\"ProjectHub (robot)\""));
        let second = merge_profile(&first, path, "robot", "/test/phub", "/test/data").unwrap();
        assert_eq!(first, second);
    }
}
