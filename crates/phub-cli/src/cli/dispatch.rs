//! Command execution dispatch and interactive prompts for `phub`.

use std::{
    env,
    io::{self, IsTerminal, Write},
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use projecthub_core::{
    config::{CONFIG_FILE, Capabilities, ProjectConfig, validate_name},
    desktop_export::{AppIcon, AppOptions},
    devices,
    import_config::{import_compose, import_devcontainer},
    lifecycle::{Hub, ProjectSummary},
    probe::doctor,
    provisioning::{Base, Package},
    runner::SystemRunner,
    tasks::Task,
    terminal::Emulator,
};

use super::{
    args::{AppCommand, Cli, Command, DeviceCommand, TaskCommand, Trigger},
    maintenance::maintenance,
};
use crate::{project_options::value_name, terminal_session::CONTROL_TOKEN_ENV};

pub(super) fn dispatch(
    standalone_mcp: bool,
    sep_word_index: Option<usize>,
    cli: Cli,
) -> Result<i32> {
    match cli.command {
        Command::Update { yes } => return maintenance(standalone_mcp, "--update", yes),
        Command::Remove { yes } => return maintenance(standalone_mcp, "--remove", yes),
        _ => {}
    }
    if let Command::Mcp {
        profile,
        tools,
        allow_security_escalation,
    } = cli.command
    {
        crate::mcp::run(profile, tools, allow_security_escalation)?;
        return Ok(0);
    }
    let stdout = io::stdout();
    let mut out = stdout.lock();
    if matches!(cli.command, Command::Doctor) {
        let host = projecthub_core::probe::HostEnvironment::detect(&SystemRunner)?;
        for check in doctor(&SystemRunner, &host) {
            let status = if check.ready { "OK" } else { "WARN" };
            writeln!(out, "{status:4}  {:11}  {}", check.name, check.detail)?;
        }
        return Ok(0);
    }
    if matches!(
        cli.command,
        Command::Devices {
            command: DeviceCommand::Scan
        }
    ) {
        let devices = devices::scan()?;
        if devices.is_empty() {
            writeln!(out, "No supported devices found.")?;
        }
        for device in devices {
            let status = if device.accessible {
                "read/write"
            } else {
                "permission required"
            };
            writeln!(
                out,
                "{}  {}  [{status}]",
                device.kind,
                device.path.display()
            )?;
            if device.path != device.target {
                writeln!(out, "  Kernel node  {}", device.target.display())?;
            }
            if !device.description.is_empty() {
                writeln!(out, "  {}", device.description)?;
            }
        }
        return Ok(0);
    }

    let hub = Hub::open()?;
    if let Command::Tui { project } = &cli.command {
        drop(out);
        return crate::tui::run(&hub, project.as_deref());
    }
    let output = |message: &str| eprintln!("{message}");
    let resolve = |name: Option<&str>| {
        let cwd = if name.is_some() {
            PathBuf::new()
        } else {
            cwd()?
        };
        Ok::<_, anyhow::Error>(hub.resolve(name, &cwd)?)
    };
    match cli.command {
        Command::Create {
            name,
            path,
            source,
            no_start,
            settings,
        } => {
            validate_name(&name)?;
            if hub.has_project(&name)? {
                bail!("Project {name:?} is already registered");
            }
            let path = path.as_deref().unwrap_or_else(|| Path::new(&name));
            if path.symlink_metadata().is_ok() {
                bail!("Project directory already exists: {}", path.display());
            }
            let password = settings.password()?;
            let entry = hub.create_provisioned(
                &name,
                path,
                &source.options(),
                &source.provisioning(),
                output,
            )?;
            settings.save(&hub, &entry, password.as_ref().map(|p| p.as_str()))?;
            if !no_start {
                hub.start(&entry, output)?;
            }
            writeln!(
                out,
                "Created {} at {}",
                entry.name,
                entry.workspace_path.display()
            )?;
        }
        Command::Init {
            name,
            source,
            from_compose,
            service,
            from_devcontainer,
            start,
            path,
            refresh_identity,
            yes,
            settings,
        } => {
            let path = path.map_or_else(cwd, Ok)?;
            if !path.is_dir() {
                bail!("Workspace directory does not exist: {}", path.display());
            }
            let mut options = source.options();
            let provisioning = source.provisioning();
            if from_compose.is_some() || from_devcontainer.is_some() {
                if refresh_identity {
                    bail!("--refresh-identity cannot be combined with external config import");
                }
                if path.join(CONFIG_FILE).exists() {
                    bail!(
                        "Cannot import external config because {} already exists; remove or move it first",
                        path.join(CONFIG_FILE).display()
                    );
                }
                if options.image.is_some()
                    || options.template.is_some()
                    || provisioning.base.is_some()
                    || !provisioning.packages.is_empty()
                    || !provisioning.excluded_defaults.is_empty()
                {
                    bail!(
                        "--template, --image, --os, --package, and --skip-package cannot be combined with --from-compose or --from-devcontainer"
                    );
                }
                let mut report = if let Some(file) = from_compose {
                    let file_path = (!file.is_empty()).then(|| PathBuf::from(&file));
                    import_compose(
                        &path,
                        file_path.as_deref(),
                        name.as_deref(),
                        service.as_deref(),
                    )?
                } else {
                    let file = from_devcontainer.unwrap_or_default();
                    let file_path = (!file.is_empty()).then(|| PathBuf::from(&file));
                    import_devcontainer(&path, file_path.as_deref(), name.as_deref())?
                };
                for warning in &report.warnings {
                    eprintln!("Warning: {warning}");
                }
                if !source.security.is_empty() {
                    report
                        .config
                        .capabilities
                        .apply_patch(&source.security.to_patch());
                    options.access = None;
                    options.capabilities = None;
                }
                options.start = start;
                let password = settings.password()?;
                let entry = hub.init_imported(&path, &report, &options, output)?;
                settings.save(&hub, &entry, password.as_ref().map(|p| p.as_str()))?;
                writeln!(
                    out,
                    "Imported and registered {} at {} (from {})",
                    entry.name,
                    entry.workspace_path.display(),
                    report.source_path.display()
                )?;
                return Ok(0);
            }
            if path.join(CONFIG_FILE).exists() {
                if options.image.is_some()
                    || options.template.is_some()
                    || options.access.is_some()
                    || options.capabilities.is_some()
                    || provisioning.base.is_some()
                    || !provisioning.packages.is_empty()
                    || !provisioning.excluded_defaults.is_empty()
                {
                    bail!(
                        "Edit the existing projecthub.yaml to change its template, image, access, security or applications"
                    );
                }
                let config = ProjectConfig::load(&path)?;
                if name.as_deref().is_some_and(|n| n != config.name) {
                    bail!("The requested name differs from the name in projecthub.yaml");
                }
            }
            if refresh_identity {
                if !yes
                    && !ask_yes(&format!(
                        "Refresh the stored workspace identity for {}? Only continue if the filesystem changed rather than the directory being replaced. [y/N] ",
                        path.display()
                    ))?
                {
                    eprintln!("Cancelled");
                    return Ok(1);
                }
                options.refresh_identity = true;
            }
            let password = settings.password()?;
            let entry =
                hub.init_provisioned(&path, name.as_deref(), &options, &provisioning, output)?;
            settings.save(&hub, &entry, password.as_ref().map(|p| p.as_str()))?;
            if start {
                hub.start(&entry, output)?;
            }
            writeln!(
                out,
                "Registered {} at {}",
                entry.name,
                entry.workspace_path.display()
            )?;
        }
        Command::Shell(args) => {
            let entry = resolve(args.target.name.as_deref())?;
            let emulator = match args.terminal {
                Some(emulator) => emulator,
                None if args.workspace => hub.terminal_preferences(&entry)?.emulator,
                None => Emulator::Integrated,
            };
            drop(out);
            if emulator != Emulator::Integrated {
                let mut command = vec!["shell", &entry.name, "--terminal", "integrated"];
                if args.workspace {
                    command.push("--workspace");
                }
                if args.root {
                    command.push("--root");
                }
                let (mut child, _) = crate::tui::spawn_terminal(&entry, emulator, &command)?;
                let status = child.wait()?;
                return Ok(status
                    .code()
                    .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)));
            }
            if args.workspace {
                return crate::tui::run(&hub, Some(&entry.name));
            }
            if !io::stdin().is_terminal() || !stdout.is_terminal() {
                bail!("phub shell needs a terminal; use phub run for pipelines");
            }
            return Ok(hub.shell(&entry, args.root, output)?);
        }
        Command::DashboardShell { name, id } => {
            let entry = resolve(Some(&name))?;
            if entry.id != id {
                bail!("Project {name} was replaced. Refresh the dashboard.");
            }
            let token = env::var(CONTROL_TOKEN_ENV)
                .ok()
                .filter(|t| !t.is_empty())
                .context("Missing dashboard shell control token")?;
            if io::stderr().is_terminal()
                && let Some(setup) = crate::setup_progress::SetupScreen::open(&entry.name)
            {
                return Ok(hub.with_command_runner(&setup).dashboard_shell_with_token(
                    &entry,
                    false,
                    &token,
                    |phase| setup.phase(phase),
                )?);
            }
            return Ok(hub.dashboard_shell_with_token(&entry, false, &token, output)?);
        }
        Command::DashboardApp { name, id, app } => {
            let entry = resolve(Some(&name))?;
            if entry.id != id {
                bail!("Project {name} was replaced. Refresh the dashboard.");
            }
            return Ok(hub.run_exported_app(&entry, &app, output)?);
        }
        Command::App { command } => match command {
            AppCommand::Launch { project, app } => {
                let entry = resolve(Some(&project))?;
                if !hub.exported_apps(&entry)?.contains_key(&app) {
                    bail!("No exported application named {app}");
                }
                let workspace = crate::workspace::Workspace::open(hub.data_path())?
                    .context("Install tmux to launch background applications")?;
                if workspace.open_app(&entry, hub.data_path(), &app)? {
                    writeln!(
                        out,
                        "Launch requested for {app} in {project}. Check `phub app list {project}` for status."
                    )?;
                } else {
                    writeln!(out, "{app} is already running for {project}")?;
                }
            }
            AppCommand::List(target) => {
                let entry = resolve(target.name.as_deref())?;
                let running = crate::workspace::Workspace::open(hub.data_path())?
                    .map(|workspace| workspace.list())
                    .transpose()?
                    .unwrap_or_default();
                for (name, app) in hub.exported_apps(&entry)? {
                    let state = crate::workspace::app_state(&running, &entry.id, &name);
                    writeln!(out, "{name}  {state}  {}", app.label)?;
                }
            }
            ref action @ (AppCommand::Logs {
                ref project,
                ref app,
            }
            | AppCommand::Stop {
                ref project,
                ref app,
            }) => {
                let entry = resolve(Some(project))?;
                if !hub.exported_apps(&entry)?.contains_key(app) {
                    bail!("No exported application named {app}");
                }
                let workspace = crate::workspace::Workspace::open(hub.data_path())?
                    .context("Install tmux to manage background applications")?;
                let listings = workspace.list()?;
                if crate::workspace::app_state(&listings, &entry.id, app) == "Ready" {
                    bail!("No background session for {app}; run phub app launch first");
                }
                if matches!(action, AppCommand::Logs { .. }) {
                    write!(out, "{}", workspace.app_logs(&entry.id, app)?)?;
                } else {
                    workspace.stop_app(&entry.id, app)?;
                    writeln!(out, "Stopped {app} for {project}")?;
                }
            }
        },
        Command::Gui { command } => command.run(&hub, &mut out)?,
        Command::Run { root, words } => {
            let (name, root, args) = run_target(sep_word_index, root, &words, |name| {
                Ok(hub.has_project(name)?)
            })?;
            let entry = resolve(name)?;
            return Ok(hub.execute(
                &entry,
                root,
                io::stdin().is_terminal() && stdout.is_terminal(),
                args,
                output,
            )?);
        }
        Command::List { json } => {
            let projects = hub.list()?;
            for project in &projects {
                if let Some(detail) = &project.config_error {
                    eprintln!("{}: {detail}", project.name);
                }
            }
            if json {
                serde_json::to_writer_pretty(&mut out, &projects)?;
                writeln!(out)?;
            } else {
                let columns = stdout
                    .is_terminal()
                    .then(|| crossterm::terminal::size().ok())
                    .flatten()
                    .map(|(width, _)| usize::from(width));
                print_list(&mut out, projects, columns)?;
            }
        }
        Command::Status(args) => {
            let entry = resolve(args.name.as_deref())?;
            let status = hub.status(&entry)?;
            writeln!(out, "Project      {}", entry.name)?;
            writeln!(out, "Workspace    {}", entry.workspace_path.display())?;
            writeln!(out, "Image        {}", status.image)?;
            writeln!(out, "Container    {}", status.container_name)?;
            writeln!(
                out,
                "ID           {}",
                status.container_id.as_deref().unwrap_or("—")
            )?;
            writeln!(out, "State        {}", status.state)?;
            if status.setup_pending {
                writeln!(
                    out,
                    "Setup        Incomplete. Fix any setup errors, then run phub shell {}.",
                    entry.name
                )?;
            }
            for (label, values) in [
                ("GPU", status.gpu),
                ("GUI", status.gui),
                ("Audio", status.audio),
                ("Devices", status.devices),
            ] {
                let value = if values.is_empty() {
                    "—".into()
                } else {
                    values.join(", ")
                };
                writeln!(out, "{label:11}  {value}")?;
            }
            let drift = if status.drift {
                "Configuration or build context changed; run phub apply"
            } else {
                "No"
            };
            writeln!(out, "Drift        {drift}")?;
        }
        Command::Stop(args) => {
            let entry = resolve(args.name.as_deref())?;
            hub.stop(&entry)?;
            crate::workspace::close_project(&hub, &entry)?;
            writeln!(out, "Stopped {}", entry.name)?;
        }
        Command::Start(args) => {
            let entry = resolve(args.name.as_deref())?;
            hub.start(&entry, output)?;
            writeln!(out, "Started {}", entry.name)?;
        }
        Command::Task { command } => match command {
            TaskCommand::List(target) => {
                let entry = resolve(target.name.as_deref())?;
                let tasks = hub.configured_tasks(&entry)?;
                if tasks.is_empty() {
                    writeln!(out, "No tasks configured.")?;
                }
                for (name, task) in tasks {
                    writeln!(out, "{name}  {}  {}", task.schedule(), task.command())?;
                }
            }
            TaskCommand::Set {
                project,
                name,
                trigger,
                command,
                time,
                timezone,
            } => {
                let entry = resolve(Some(&project))?;
                let task = build_task(trigger, command, time, timezone)?;
                hub.set_task(&entry, &name, task)?;
                writeln!(
                    out,
                    "Saved {name}. Run phub apply {} to update its runtime.",
                    entry.name
                )?;
            }
            TaskCommand::Remove { project, name } => {
                let entry = resolve(Some(&project))?;
                hub.remove_task(&entry, &name)?;
                writeln!(
                    out,
                    "Removed {name}. Run phub apply {} to update its runtime.",
                    entry.name
                )?;
            }
        },
        Command::Apply(args) => {
            let entry = resolve(args.target.name.as_deref())?;
            eprintln!(
                "Applying recreates the container and keeps the isolated HOME. Packages installed manually in the container layer are reset. Put them in setup or Containerfile to keep them."
            );
            if !args.yes && !ask_yes("Apply configuration? [y/N] ")? {
                eprintln!("Cancelled");
                return Ok(1);
            }
            hub.apply(&entry, output)?;
            crate::workspace::close_project(&hub, &entry)?;
            writeln!(out, "Applied configuration for {}", entry.name)?;
        }
        Command::Code {
            target,
            editor,
            terminal_profile,
            attach_podman,
        } => {
            let entry = resolve(target.name.as_deref())?;
            if attach_podman {
                return Ok(hub.attach_podman(&entry, editor.into(), output)?);
            }
            return Ok(hub.code(&entry, editor.into(), terminal_profile, output)?);
        }
        Command::LspShim {
            target,
            program,
            map_uris,
        } => {
            let entry = resolve(target.name.as_deref())?;
            let path = hub.lsp_shim(&entry, &program, map_uris, output)?;
            writeln!(out, "{}", path.display())?;
        }
        Command::LspStdio { project, argv } => {
            drop(out);
            return crate::lsp::run(&resolve(Some(&project))?, &argv);
        }
        Command::ExportApp {
            target,
            program,
            id,
            replace,
            label,
            icon,
            container_icon,
            args,
        } => {
            let entry = resolve(target.name.as_deref())?;
            let path = hub.export_app(
                &entry,
                &AppOptions {
                    program: &program,
                    id: id.as_deref(),
                    replace,
                    args: &args,
                    label: label.as_deref(),
                    icon: icon
                        .as_deref()
                        .map(AppIcon::Host)
                        .or_else(|| container_icon.as_deref().map(AppIcon::Container)),
                },
                output,
            )?;
            writeln!(out, "Exported launcher at {}", path.display())?;
        }
        Command::UnexportApp { first, app } => {
            let (name, app) = app
                .as_deref()
                .map_or((None, first.as_str()), |app| (Some(first.as_str()), app));
            let entry = resolve(name)?;
            if hub.unexport_app(&entry, app)? {
                writeln!(out, "Removed launcher {app}")?;
            } else {
                writeln!(out, "No launcher named {app}")?;
            }
        }
        Command::ExportedApps(target) => {
            let entry = resolve(target.name.as_deref())?;
            let apps = hub.exported_apps(&entry)?;
            if apps.is_empty() {
                writeln!(out, "No exported apps for {}.", entry.name)?;
            }
            for (name, app) in apps {
                writeln!(out, "{name}  {}\n  {}", app.label, app.desktop.display())?;
            }
        }
        Command::Snapshot { target, tag } => {
            let entry = resolve(target.name.as_deref())?;
            let image = hub.snapshot(&entry, tag.as_deref(), output)?;
            writeln!(out, "Saved snapshot {image}")?;
        }
        Command::Export {
            target,
            output: archive,
            snapshot,
        } => {
            let entry = resolve(target.name.as_deref())?;
            eprintln!(
                "ProjectHub temporarily stops running containers to archive files and service data."
            );
            hub.export_project(&entry, &archive, snapshot.as_deref(), output)?;
            writeln!(out, "Exported {} to {}", entry.name, archive.display())?;
        }
        Command::Import { archive, path } => {
            let entry = hub.import_project(&archive, &path)?;
            writeln!(
                out,
                "Imported {} at {}",
                entry.name,
                entry.workspace_path.display()
            )?;
        }
        Command::Devices { command } => match command {
            DeviceCommand::Attach(args) => {
                let (name, path) = args.target();
                let entry = resolve(name)?;
                let path = hub.attach_device(&entry, path, output)?;
                writeln!(
                    out,
                    "Configured {} for {}. Run 'phub apply {}'.",
                    path.display(),
                    entry.name,
                    entry.name
                )?;
            }
            DeviceCommand::Detach(args) => {
                let (name, path) = args.target();
                let entry = resolve(name)?;
                if hub.detach_device(&entry, path, output)? {
                    writeln!(
                        out,
                        "Removed {} from {}. Run 'phub apply {}'.",
                        path.display(),
                        entry.name,
                        entry.name
                    )?;
                } else {
                    writeln!(
                        out,
                        "{} is not configured for {}.",
                        path.display(),
                        entry.name
                    )?;
                }
            }
            DeviceCommand::Scan => {}
        },
        Command::Clean { ref args, .. } | Command::Delete(ref args) => {
            let delete = matches!(cli.command, Command::Delete(_));
            let prune_image = matches!(
                cli.command,
                Command::Clean {
                    prune_image: true,
                    ..
                }
            );
            let entry = resolve(args.target.name.as_deref())?;
            if !args.yes && !confirm(&entry.name, &entry.workspace_path, delete)? {
                eprintln!("Cancelled");
                return Ok(1);
            }
            if delete {
                crate::workspace::close_project(&hub, &entry)?;
                hub.delete(&entry)?;
                writeln!(out, "Deleted {}", entry.name)?;
            } else {
                hub.clean_with_image(&entry, prune_image)?;
                crate::workspace::close_project(&hub, &entry)?;
                writeln!(
                    out,
                    "Cleaned {}. Project files kept at {}",
                    entry.name,
                    entry.workspace_path.display()
                )?;
            }
        }
        Command::Templates => {
            for template in hub.templates()? {
                writeln!(out, "{}  {}", template.name, template.source)?;
                writeln!(out, "  {}", template.description)?;
                if let Some(error) = template.error {
                    eprintln!("{}: {error}", template.name);
                }
            }
        }
        Command::Catalog { os: Some(base) } => {
            writeln!(out, "{}", base.label())?;
            if let Some(reason) = base.unavailable_reason() {
                writeln!(out, "{reason}")?;
            }
            for &package in Package::ALL {
                if package.unavailable_reason(Some(base), &[]).is_none() {
                    writeln!(out, "{}  {}", value_name(package)?, package.description())?;
                }
            }
        }
        Command::Catalog { os: None } => {
            for &base in Base::ALL {
                writeln!(out, "{}  {}", value_name(base)?, base.description())?;
            }
            writeln!(out, "Use phub catalog --os PROFILE to list its packages.")?;
        }
        Command::Images => {
            for image in hub.local_images()? {
                writeln!(out, "{image}")?;
            }
        }
        Command::Settings { target, settings } => {
            let entry = resolve(target.name.as_deref())?;
            let password = settings.password()?;
            settings.save(&hub, &entry, password.as_ref().map(|p| p.as_str()))?;
            let preferences = hub.terminal_preferences(&entry)?;
            let protected = hub.has_root_password(&entry)?;
            writeln!(out, "Terminal       {}", value_name(preferences.emulator)?)?;
            writeln!(out, "Shell          {}", value_name(preferences.shell)?)?;
            writeln!(
                out,
                "Root password  {}",
                if protected { "Enabled" } else { "Disabled" }
            )?;
        }
        Command::Security {
            target,
            patch,
            json,
        } => {
            let entry = resolve(target.name.as_deref())?;
            let mutated = !patch.is_empty();
            if mutated {
                hub.update_security(&entry, &patch.to_patch(), output)?;
            }
            let config = ProjectConfig::load(&entry.workspace_path)?;
            let apply_needed = hub
                .status(&entry)
                .map(|status| status.drift)
                .unwrap_or(false);
            if json {
                writeln!(
                    out,
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "project": entry.name,
                        "preset": config.capabilities.preset_label(),
                        "capabilities": config.capabilities,
                        "apply_needed": apply_needed,
                    }))?
                )?;
            } else {
                write_security_summary(&mut out, &entry.name, &config.capabilities, apply_needed)?;
                if mutated && apply_needed {
                    eprintln!(
                        "Saved security settings. Run `phub apply {}` to recreate the runtime with updated capabilities.",
                        entry.name
                    );
                }
            }
        }
        Command::Doctor
        | Command::Tui { .. }
        | Command::Mcp { .. }
        | Command::Update { .. }
        | Command::Remove { .. } => {}
    }
    Ok(0)
}

pub(super) fn build_task(
    trigger: Trigger,
    command: String,
    time: Option<String>,
    timezone: Option<String>,
) -> Result<Task> {
    Ok(match trigger {
        Trigger::Start => {
            if time.is_some() {
                bail!("--time is not used with --trigger start");
            }
            if timezone.is_some() {
                bail!("--timezone is not used with --trigger start");
            }
            Task::Start { command }
        }
        Trigger::Every => {
            if timezone.is_some() {
                bail!("--timezone is not used with --trigger every");
            }
            Task::Every {
                command,
                interval: time.context("Set --time to an interval such as 15m")?,
            }
        }
        Trigger::Daily => Task::Daily {
            command,
            at: time.context("Set --time to HH:MM")?,
            timezone: timezone.unwrap_or_else(|| "UTC".into()),
        },
        Trigger::Hourly => Task::Hourly {
            command,
            minute: time
                .as_deref()
                .unwrap_or("0")
                .parse()
                .context("Set --time to a minute from 0 to 59")?,
            timezone: timezone.unwrap_or_else(|| "UTC".into()),
        },
        Trigger::Stop => {
            if timezone.is_some() {
                bail!("--timezone is not used with --trigger stop");
            }
            Task::Stop {
                command,
                timeout_seconds: time
                    .as_deref()
                    .unwrap_or("15")
                    .parse()
                    .context("Set --time to a timeout in seconds")?,
            }
        }
    })
}

fn cwd() -> Result<PathBuf> {
    env::current_dir().context("Read current directory")
}

fn strip_separator(tail: &[String]) -> &[String] {
    match tail.split_first() {
        Some((sep, args)) if sep == "--" => args,
        _ => tail,
    }
}

pub(super) fn run_target(
    sep_word_index: Option<usize>,
    mut root: bool,
    words: &[String],
    registered: impl FnOnce(&str) -> Result<bool>,
) -> Result<(Option<&str>, bool, &[String])> {
    if sep_word_index == Some(0) {
        return Ok((None, root, words));
    }
    if sep_word_index == Some(1) {
        let (head, tail) = words.split_first().context("Specify a command")?;
        if registered(head)? {
            let args = strip_separator(tail);
            if args.is_empty() {
                bail!("Specify a command after --");
            }
            return Ok((Some(head), root, args));
        }
        return Ok((None, root, words));
    }
    if words.len() < 2 {
        return Ok((None, root, words));
    }
    let (head, rest) = words.split_first().context("Specify a command")?;
    let selector_flags = rest.first().is_some_and(|word| word == "--root");
    let tail = if selector_flags { &rest[1..] } else { rest };
    if sep_word_index == Some(2) && selector_flags {
        if registered(head)? {
            let args = strip_separator(tail);
            if args.is_empty() {
                bail!("Specify a command after --");
            }
            return Ok((Some(head), root || selector_flags, args));
        }
        return Ok((None, root, words));
    }
    if registered(head)? {
        root |= selector_flags;
        let args = strip_separator(tail);
        if args.is_empty() {
            bail!("Specify a command to run");
        }
        return Ok((Some(head), root, args));
    }
    Ok((None, root, words))
}

fn confirm(name: &str, path: &Path, delete: bool) -> Result<bool> {
    if delete {
        return Ok(prompt(&format!(
            "Permanently delete {} and its environment? Type {name} to confirm: ",
            path.display()
        ))?
        .trim_end_matches(['\r', '\n'])
            == name);
    }
    ask_yes(&format!(
        "Remove the environment for {name}? Project files will be kept. [y/N] "
    ))
}

fn ask_yes(message: &str) -> Result<bool> {
    let input = prompt(message)?;
    Ok(input.trim().eq_ignore_ascii_case("y") || input.trim().eq_ignore_ascii_case("yes"))
}

fn prompt(message: &str) -> Result<String> {
    if !io::stdin().is_terminal() {
        bail!("Confirmation requires a terminal or --yes");
    }
    let stderr = io::stderr();
    let mut prompt = stderr.lock();
    write!(prompt, "{message}")?;
    prompt.flush()?;
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    Ok(input)
}

fn display_width(text: &str) -> usize {
    text.chars().count()
}

fn write_padded(out: &mut impl Write, text: &str, width: usize) -> io::Result<()> {
    out.write_all(text.as_bytes())?;
    for _ in display_width(text)..width {
        out.write_all(b" ")?;
    }
    Ok(())
}

pub(super) fn print_list(
    out: &mut impl Write,
    projects: Vec<ProjectSummary>,
    columns: Option<usize>,
) -> io::Result<()> {
    if projects.is_empty() {
        return writeln!(out, "No registered projects. Run phub create or phub init.");
    }
    let name_width = projects
        .iter()
        .map(|project| display_width(&project.name))
        .max()
        .unwrap_or(0)
        .max(4);
    let template_width = projects
        .iter()
        .filter_map(|project| project.template.as_deref().map(display_width))
        .max()
        .unwrap_or(0)
        .max(8);
    let image_width = projects
        .iter()
        .filter_map(|project| project.image.as_deref().map(display_width))
        .max()
        .unwrap_or(0)
        .max(5);
    let state_width = projects
        .iter()
        .map(|project| display_width(&project.state))
        .max()
        .unwrap_or(0)
        .max(5);
    let home: Vec<_> = projects
        .iter()
        .map(|project| project.home_bytes.map_or_else(|| "—".into(), human_bytes))
        .collect();
    let home_width = home
        .iter()
        .map(|value| display_width(value))
        .max()
        .unwrap_or(0)
        .max(display_width("HOME"));
    if columns.is_some_and(|columns| {
        name_width + template_width + image_width + state_width + home_width + 2 * 4 > columns
    }) {
        for (project, usage) in projects.into_iter().zip(home) {
            writeln!(out, "{}", project.name)?;
            writeln!(out, "  State  {}", project.state)?;
            if let Some(image) = &project.image {
                writeln!(out, "  Image  {image}")?;
            }
            if let Some(template) = &project.template {
                writeln!(out, "  Template  {template}")?;
            }
            writeln!(out, "  HOME  {usage}")?;
        }
        return Ok(());
    }
    write_padded(out, "NAME", name_width)?;
    out.write_all(b"  ")?;
    write_padded(out, "TEMPLATE", template_width)?;
    out.write_all(b"  ")?;
    write_padded(out, "IMAGE", image_width)?;
    out.write_all(b"  ")?;
    write_padded(out, "STATE", state_width)?;
    writeln!(out, "  HOME")?;
    for (project, usage) in projects.into_iter().zip(home) {
        write_padded(out, &project.name, name_width)?;
        out.write_all(b"  ")?;
        write_padded(
            out,
            project.template.as_deref().unwrap_or("-"),
            template_width,
        )?;
        out.write_all(b"  ")?;
        write_padded(out, project.image.as_deref().unwrap_or("-"), image_width)?;
        out.write_all(b"  ")?;
        write_padded(out, &project.state, state_width)?;
        writeln!(out, "  {usage}")?;
    }
    Ok(())
}

fn human_bytes(bytes: u64) -> String {
    let (scale, unit) = [
        (1 << 40, "TiB"),
        (1 << 30, "GiB"),
        (1 << 20, "MiB"),
        (1 << 10, "KiB"),
    ]
    .into_iter()
    .find(|(scale, _)| bytes >= *scale)
    .unwrap_or((1, "B"));
    if scale == 1 {
        format!("{bytes} {unit}")
    } else {
        let tenths = (bytes % scale) * 10 / scale;
        format!("{}.{tenths} {unit}", bytes / scale)
    }
}

fn write_security_summary(
    out: &mut impl Write,
    project: &str,
    caps: &Capabilities,
    apply_needed: bool,
) -> Result<()> {
    let on_off = |value: bool| if value { "Enabled" } else { "Disabled" };
    writeln!(out, "Project              {project}")?;
    writeln!(out, "Preset               {}", caps.preset_label())?;
    writeln!(out, "Network              {}", value_name(caps.network)?)?;
    writeln!(out, "IPC                  {}", value_name(caps.ipc)?)?;
    writeln!(out, "GPU passthrough      {}", on_off(caps.gpu))?;
    writeln!(out, "Host GUI (X11/Wayl.) {}", on_off(caps.gui))?;
    writeln!(out, "Virtual GUI (VNC)    {}", on_off(caps.virtual_gui))?;
    writeln!(out, "Host audio           {}", on_off(caps.audio))?;
    writeln!(out, "USB bus (/dev/bus)   {}", on_off(caps.usb_bus))?;
    writeln!(out, "Keep host groups     {}", on_off(caps.keep_groups))?;
    writeln!(
        out,
        "SELinux confinement  {}",
        on_off(caps.selinux_confinement)
    )?;
    writeln!(
        out,
        "Drop capabilities    {}",
        on_off(caps.drop_capabilities)
    )?;
    writeln!(out, "No-root privileges   {}", on_off(caps.no_root))?;
    if caps.ports.is_empty() {
        writeln!(out, "Published ports      None")?;
    } else {
        let list: Vec<String> = caps
            .ports
            .iter()
            .map(|(host, guest)| format!("127.0.0.1:{host}->{guest}"))
            .collect();
        writeln!(out, "Published ports      {}", list.join(", "))?;
    }
    writeln!(
        out,
        "Apply needed         {}",
        if apply_needed { "Yes" } else { "No" }
    )?;
    Ok(())
}
