//! Freedesktop launchers for commands inside a project.

use std::{
    collections::BTreeMap,
    env, fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::{
    Hub,
    ide::{app_name, executable},
    identity,
};
use crate::{
    error::{CoreError, invalid, io_error},
    podman_spec::{exec_args, mount_path, strings},
    probe::HostEnvironment,
    registry::{ProjectEntry, private_dir, read_json, write_bytes, write_json},
    runner::CommandRunner,
};

const ICON_TYPES: &[&str] = &["png", "svg", "xpm", "webp", "ico"];

/// Parameters for creating a desktop launcher.
#[derive(Debug)]
pub struct AppOptions<'a> {
    /// Command name or absolute path inside the container.
    pub program: &'a str,
    /// Stable launcher ID, defaulting to the executable's basename.
    pub id: Option<&'a str>,
    /// Explicitly permit replacing a launcher with the same ID.
    pub replace: bool,
    /// Literal arguments to pass to the command.
    pub args: &'a [String],
    /// Display name in the host application menu.
    pub label: Option<&'a str>,
    /// Optional icon location.
    pub icon: Option<AppIcon<'a>>,
}

/// Explicit source of a desktop launcher icon.
#[derive(Debug, Clone, Copy)]
pub enum AppIcon<'a> {
    /// Icon file on the host.
    Host(&'a Path),
    /// Absolute icon path inside the container.
    Container(&'a Path),
}

/// A tracked launcher in the host desktop menu.
#[derive(Debug, Deserialize, Serialize)]
pub struct ExportedApp {
    /// Human-readable label before the project name.
    pub label: String,
    /// Absolute path of the generated desktop entry.
    pub desktop: PathBuf,
}

impl<R: CommandRunner> Hub<R> {
    /// Create or update a desktop launcher for a project command.
    ///
    /// # Errors
    /// Fails if the program is unavailable, the resources cannot be written or the target is owned by another application.
    pub fn export_app(
        &self,
        entry: &ProjectEntry,
        options: &AppOptions<'_>,
        notify: impl Fn(&str),
    ) -> Result<PathBuf, CoreError> {
        let program = app_name(options.program)?;
        let name = options.id.unwrap_or(program);
        if app_name(name)? != name {
            return Err(invalid("Application ID must be a simple name"));
        }
        let label = options.label.unwrap_or(name);
        if label.trim().is_empty()
            || label.chars().any(char::is_control)
            || options
                .args
                .iter()
                .any(|arg| arg.chars().any(char::is_control))
        {
            return Err(invalid(
                "Launcher labels and arguments must not contain control characters, and labels must not be empty",
            ));
        }
        let exe = executable()?;
        let _lock = self.lock_project(entry)?;
        let config = self.load_config(entry)?;
        let mut host = self.host()?;
        let id = self.ensure_started(entry, &config, &mut host, &notify)?;
        self.check_program(&id, &host, options.program)?;

        let state = self.env_dir(entry).join("exports.json");
        let mut exports = self.read_exports(entry)?;
        if exports.contains_key(name) && !options.replace {
            return Err(invalid(format!(
                "Application {name} already exists. Choose another --id or pass --replace."
            )));
        }
        let desktop = exports
            .get(name)
            .map(|app| app.desktop.clone())
            .unwrap_or_else(|| applications_directory(&self.home).join(filename(entry, name)));
        let directory = desktop
            .parent()
            .ok_or_else(|| invalid("Launcher requires an applications directory"))?;
        fs::create_dir_all(directory)
            .map_err(|err| io_error("Create applications directory", directory, err))?;
        if let Some(meta) = launcher_metadata(&desktop)? {
            if exports.contains_key(name) && meta.is_file() {
                verify_launcher(&desktop, entry)?;
            } else {
                return Err(invalid(format!(
                    "Launcher already exists at {}",
                    desktop.display()
                )));
            }
        }
        let icon = self.find_icon(entry, &id, &host, name, options.icon)?;
        let content = desktop_entry(entry, options, &exe, &self.data, label, icon.as_deref())?;
        exports.insert(
            name.into(),
            ExportedApp {
                label: label.into(),
                desktop: desktop.clone(),
            },
        );
        write_json(&state, &exports)?;
        write_bytes(&desktop, content.as_bytes(), 0o644)?;
        self.remove_icons(entry, name, icon.as_deref())?;
        self.refresh_desktop(directory);
        Ok(desktop)
    }

    /// List tracked desktop launchers for the project.
    ///
    /// # Errors
    /// Returns errors reading or validating project state.
    pub fn exported_apps(
        &self,
        entry: &ProjectEntry,
    ) -> Result<BTreeMap<String, ExportedApp>, CoreError> {
        let _lock = self.lock_project(entry)?;
        self.read_exports(entry)
    }

    /// Run a registered desktop application's command in the current project.
    ///
    /// # Errors
    /// Returns locator, invalid launcher, or runtime errors.
    pub fn run_exported_app(
        &self,
        entry: &ProjectEntry,
        name: &str,
        notify: impl Fn(&str),
    ) -> Result<i32, CoreError> {
        let command = {
            let _lock = self.lock_project(entry)?;
            let apps = self.read_exports(entry)?;
            let app = apps
                .get(name)
                .ok_or_else(|| invalid(format!("No exported application named {name}")))?;
            if !launcher_metadata(&app.desktop)?.is_some_and(|metadata| metadata.is_file()) {
                return Err(invalid(
                    "Application launcher is missing or is not a regular file",
                ));
            }
            verify_launcher(&app.desktop, entry)?;
            let text = fs::read_to_string(&app.desktop)
                .map_err(|err| io_error("Read application launcher", &app.desktop, err))?;
            launcher_args(&text, entry, name)?
        };
        self.execute(entry, false, false, &command, notify)
    }

    /// Delete one launcher and its managed icon.
    ///
    /// # Errors
    /// Returns project-state, ownership or filesystem errors.
    pub fn unexport_app(&self, entry: &ProjectEntry, name: &str) -> Result<bool, CoreError> {
        let name = app_name(name)?;
        let _lock = self.lock_project(entry)?;
        let mut exports = self.read_exports(entry)?;
        let Some(app) = exports.remove(name) else {
            return Ok(false);
        };
        self.remove_launcher(entry, name, &app)?;
        write_json(&self.env_dir(entry).join("exports.json"), &exports)?;
        Ok(true)
    }

    fn read_exports(
        &self,
        entry: &ProjectEntry,
    ) -> Result<BTreeMap<String, ExportedApp>, CoreError> {
        let dir = self.env_dir(entry);
        if launcher_metadata(&dir)?.is_none() {
            return Ok(BTreeMap::new());
        }
        private_dir(&self.data.join("envs"))?;
        private_dir(&dir)?;
        let exports: BTreeMap<String, ExportedApp> =
            read_json(&dir.join("exports.json"))?.unwrap_or_default();
        for (name, app) in &exports {
            if app_name(name)? != name
                || !app.desktop.is_absolute()
                || !app
                    .desktop
                    .file_name()
                    .is_some_and(|file| file == filename(entry, name).as_str())
            {
                return Err(invalid("Invalid tracked desktop launcher path"));
            }
        }
        Ok(exports)
    }

    pub(super) fn remove_exports(&self, entry: &ProjectEntry) -> Result<(), CoreError> {
        for (name, app) in self.read_exports(entry)? {
            self.remove_launcher(entry, &name, &app)?;
        }
        Ok(())
    }

    fn remove_launcher(
        &self,
        entry: &ProjectEntry,
        name: &str,
        app: &ExportedApp,
    ) -> Result<(), CoreError> {
        if let Some(meta) = launcher_metadata(&app.desktop)? {
            if !meta.is_file() {
                return Err(invalid(format!(
                    "Invalid launcher at {}",
                    app.desktop.display()
                )));
            }
            verify_launcher(&app.desktop, entry)?;
            remove_file(&app.desktop)?;
        }
        self.remove_icons(entry, name, None)?;
        if let Some(directory) = app.desktop.parent() {
            self.refresh_desktop(directory);
        }
        Ok(())
    }

    fn remove_icons(
        &self,
        entry: &ProjectEntry,
        name: &str,
        keep: Option<&Path>,
    ) -> Result<(), CoreError> {
        let directory = self.env_dir(entry).join("icons");
        if launcher_metadata(&directory)?.is_some() {
            private_dir(&directory)?;
            for extension in ICON_TYPES {
                let path = directory.join(format!("{name}.{extension}"));
                if Some(path.as_path()) != keep {
                    remove_file(&path)?;
                }
            }
        }
        Ok(())
    }

    fn find_icon(
        &self,
        entry: &ProjectEntry,
        id: &str,
        host: &HostEnvironment,
        name: &str,
        requested: Option<AppIcon<'_>>,
    ) -> Result<Option<PathBuf>, CoreError> {
        let explicit_host = matches!(requested, Some(AppIcon::Host(_)));
        let from_container;
        let path = if let Some(AppIcon::Host(path) | AppIcon::Container(path)) = requested {
            path
        } else {
            let mut args = exec_args(id, &identity(host, false), None, host);
            args.extend(strings([
                "/bin/sh", "-c",
                "for dir in /usr/share/icons /usr/share/pixmaps; do [ -d \"$dir\" ] || continue; found=$(find \"$dir\" -type f \\( -name \"$1.png\" -o -name \"$1.svg\" -o -name \"$1.xpm\" \\) -print 2>/dev/null | head -n 1); if [ -n \"$found\" ]; then printf '%s\\n' \"$found\"; break; fi; done",
                "phub-find-icon", name,
            ]));
            let output = self.capture(&args)?.checked("Find application icon")?;
            let Some(first) = output.stdout.lines().next() else {
                return Ok(None);
            };
            from_container = PathBuf::from(first);
            &from_container
        };
        let extension = path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase)
            .filter(|ext| ICON_TYPES.contains(&ext.as_str()))
            .ok_or_else(|| invalid("Icon must be PNG, SVG, XPM, WebP or ICO"))?;
        let directory = self.env_dir(entry).join("icons");
        private_dir(&directory)?;
        let temp;
        let copy;
        let source = if explicit_host {
            path
        } else {
            if !path.is_absolute()
                || path
                    .to_str()
                    .is_none_or(|path| path.chars().any(char::is_control))
            {
                return Err(invalid(
                    "Container icon path must be absolute and must not contain control characters",
                ));
            }
            let path_str = mount_path(path)?;
            let mut probe_args = exec_args(id, &identity(host, false), None, host);
            probe_args.extend(strings([
                "/bin/sh",
                "-c",
                "if [ ! -f \"$1\" ] || [ -L \"$1\" ]; then exit 2; fi; size=$(wc -c < \"$1\") || exit 1; if [ \"$size\" -gt 8388608 ]; then exit 3; fi",
                "phub-check-icon",
                path_str,
            ]));
            let probe = self.capture(&probe_args)?;
            if probe.exit_code == 2 || probe.exit_code == 3 {
                return Err(invalid("Icon must be a regular file up to 8 MiB"));
            }
            probe.checked("Check container icon size")?;
            temp = tempfile::tempdir_in(&directory)
                .map_err(|err| io_error("Create temporary icon directory", &directory, err))?;
            copy = temp.path().join("icon");
            self.capture(&strings([
                "cp",
                "--",
                &format!("{id}:{path_str}"),
                mount_path(&copy)?,
            ]))?
            .checked("Copy container icon")?;
            &copy
        };
        let metadata = if explicit_host {
            fs::metadata(source)
        } else {
            fs::symlink_metadata(source)
        }
        .map_err(|err| io_error("Read icon metadata", source, err))?;
        if !metadata.is_file() || metadata.len() > 8 * 1024 * 1024 {
            return Err(invalid("Icon must be a regular file up to 8 MiB"));
        }
        let bytes = fs::read(source).map_err(|err| io_error("Read icon", source, err))?;
        let destination = directory.join(format!("{name}.{extension}"));
        write_bytes(&destination, &bytes, 0o644)?;
        Ok(Some(destination))
    }

    fn refresh_desktop(&self, directory: &Path) {
        // Some menu providers watch the files directly. The cache is optional.
        if let Some(path) = directory.to_str() {
            let _ = self
                .runner
                .run_capture("update-desktop-database", &strings([path]));
        }
    }
}

fn launcher_metadata(path: &Path) -> Result<Option<fs::Metadata>, CoreError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(io_error("Inspect", path, err)),
    }
}

fn remove_file(path: &Path) -> Result<(), CoreError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io_error("Remove", path, err)),
    }
}

fn verify_launcher(path: &Path, entry: &ProjectEntry) -> Result<(), CoreError> {
    let text = fs::read_to_string(path).map_err(|err| io_error("Read launcher", path, err))?;
    let marker = format!("X-ProjectHub-Id={}", entry.id);
    if !text.lines().any(|line| line == marker) {
        return Err(invalid(format!(
            "Launcher at {} is not owned by this project",
            path.display()
        )));
    }
    Ok(())
}

fn filename(entry: &ProjectEntry, name: &str) -> String {
    format!("phub-{}-{name}.desktop", entry.id)
}

fn applications_directory(home: &Path) -> PathBuf {
    env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"))
        .join("applications")
}

fn desktop_entry(
    entry: &ProjectEntry,
    options: &AppOptions<'_>,
    exe: &str,
    data: &Path,
    label: &str,
    icon: Option<&Path>,
) -> Result<String, CoreError> {
    let data = format!("PROJECTHUB_DATA_DIR={}", mount_path(data)?);
    let exec = [
        "/usr/bin/env",
        &data,
        exe,
        "run",
        &entry.name,
        "--",
        options.program,
    ]
    .into_iter()
    .chain(options.args.iter().map(String::as_str))
    .map(exec_word)
    .collect::<Result<Vec<_>, _>>()?
    .join(" ");
    let label = desktop_value(label);
    let mut text = format!(
        "[Desktop Entry]\nVersion=1.0\nType=Application\nName={label} ({})\nExec={exec}\nTerminal=false\nCategories=Development;Science;\nX-ProjectHub-Id={}\n",
        entry.name, entry.id
    );
    if let Some(id) = options.id {
        text.push_str(&format!("X-ProjectHub-App={id}\n"));
    }
    if let Some(icon) = icon {
        let icon = icon
            .to_str()
            .filter(|path| !path.chars().any(char::is_control))
            .ok_or_else(|| invalid("Icon path must be UTF-8 without control characters"))?;
        text.push_str(&format!("Icon={}\n", desktop_value(icon)));
    }
    Ok(text)
}

fn launcher_args(text: &str, entry: &ProjectEntry, name: &str) -> Result<Vec<String>, CoreError> {
    let error = || invalid("Application launcher has changed. Run phub export-app again.");
    let exec = text
        .lines()
        .find_map(|line| line.strip_prefix("Exec="))
        .ok_or_else(error)?;
    // Reverse the desktop string escaping and the literal percent encoding used by exec_word.
    let exec = exec.replace("\\\\", "\\");
    let words = shell_words::split(&exec).map_err(|_| error())?;
    if let [env, data, _, run, project, separator, program, args @ ..] = words.as_slice()
        && env == "/usr/bin/env"
        && data.starts_with("PROJECTHUB_DATA_DIR=")
        && run == "run"
        && project == &entry.name
        && separator == "--"
        && text
            .lines()
            .find_map(|line| line.strip_prefix("X-ProjectHub-App="))
            .unwrap_or(app_name(program)?)
            == name
    {
        let mut command = vec![program.replace("%%", "%")];
        command.extend(args.iter().map(|arg| arg.replace("%%", "%")));
        return Ok(command);
    }
    Err(error())
}

fn exec_word(word: &str) -> Result<String, CoreError> {
    if word.chars().any(char::is_control) {
        return Err(invalid(
            "Launcher command must not contain control characters",
        ));
    }
    let mut escaped = String::new();
    for ch in word.chars() {
        match ch {
            '%' => escaped.push('%'),
            '"' | '`' | '$' | '\\' => escaped.push('\\'),
            _ => {}
        }
        escaped.push(ch);
    }
    Ok(format!("\"{}\"", desktop_value(&escaped)))
}

fn desktop_value(value: &str) -> String {
    value.replace('\\', "\\\\")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::CommandOutput;

    struct AbsentRuntime;

    impl CommandRunner for AbsentRuntime {
        fn run_capture(&self, program: &str, _args: &[String]) -> Result<CommandOutput, CoreError> {
            if program == "id" {
                return Ok(CommandOutput {
                    exit_code: 0,
                    stdout: "audit\n".into(),
                    stderr: String::new(),
                });
            }
            Ok(CommandOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: String::new(),
            })
        }

        fn run_streaming(&self, _program: &str, _args: &[String]) -> Result<i32, CoreError> {
            Err(invalid("Unexpected streaming command in cleanup"))
        }
    }

    #[test]
    fn registered_command_preserves_literal_arguments() {
        let root = tempfile::tempdir().unwrap();
        let hub = Hub::with_runner(AbsentRuntime, root.path(), &root.path().join("data")).unwrap();
        let entry = hub
            .create(
                "robot",
                &root.path().join("work"),
                &Default::default(),
                |_| {},
            )
            .unwrap();
        let args = strings([r#"a b \ "$HOME" `echo` %f"#, ""]);
        let text = desktop_entry(
            &entry,
            &AppOptions {
                program: "/workspace/viewer",
                id: None,
                replace: false,
                args: &args,
                label: None,
                icon: None,
            },
            "/usr/bin/phub",
            hub.data_path(),
            "Viewer",
            None,
        )
        .unwrap();
        let mut expected = vec!["/workspace/viewer".to_owned()];
        expected.extend(args);
        assert_eq!(launcher_args(&text, &entry, "viewer").unwrap(), expected);
        assert!(launcher_args(&text, &entry, "other").is_err());
    }

    #[test]
    fn explicit_host_icons_use_host_bytes_and_check_missing_files() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let hub = Hub::with_runner(AbsentRuntime, root.path(), &data).unwrap();
        let workspace = root.path().join("work");
        let project = hub
            .create("robot", &workspace, &Default::default(), |_| {})
            .unwrap();
        let source = root.path().join("host.svg");
        fs::write(&source, b"<svg/>").unwrap();
        let host = crate::probe::HostEnvironment::detect(&AbsentRuntime).unwrap();
        let copied = hub
            .find_icon(
                &project,
                "unused",
                &host,
                "demo",
                Some(AppIcon::Host(&source)),
            )
            .unwrap()
            .unwrap();
        assert_eq!(fs::read(copied).unwrap(), b"<svg/>");
        assert!(
            hub.find_icon(
                &project,
                "unused",
                &host,
                "absent",
                Some(AppIcon::Host(&root.path().join("missing.svg")))
            )
            .is_err()
        );
    }

    #[test]
    fn clean_removes_tracked_launcher_and_icon_but_keeps_sources() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let hub = Hub::with_runner(AbsentRuntime, root.path(), &data).unwrap();
        let workspace = root.path().join("work");
        let project = hub
            .create("robot", &workspace, &Default::default(), |_| {})
            .unwrap();
        let environment = hub.env_dir(&project);
        let desktop = root.path().join(filename(&project, "demo"));
        let dir = environment.join("icons");
        private_dir(&dir).unwrap();
        let icon = dir.join("demo.svg");
        fs::write(&icon, b"<svg/>").unwrap();
        let options = AppOptions {
            program: "demo",
            id: None,
            replace: false,
            args: &["100% $safe".into()],
            label: None,
            icon: None,
        };
        let content = desktop_entry(
            &project,
            &options,
            "/usr/bin/phub",
            &data,
            "Demo",
            Some(&icon),
        )
        .unwrap();
        assert!(content.contains("100%%"));
        fs::write(&desktop, content).unwrap();
        write_json(
            &environment.join("exports.json"),
            &BTreeMap::from([(
                "demo",
                ExportedApp {
                    label: "Demo".into(),
                    desktop: desktop.clone(),
                },
            )]),
        )
        .unwrap();
        hub.clean(&project).unwrap();
        assert!(!desktop.exists());
        assert!(!icon.exists());
        assert!(!environment.exists());
        assert!(workspace.join(crate::config::CONFIG_FILE).is_file());
    }
}
