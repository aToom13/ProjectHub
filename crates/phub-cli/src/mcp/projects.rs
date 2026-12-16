//! Project lifecycle, configuration, tasks, settings, devices and catalog MCP handlers.

use std::{fs, io::Read, os::unix::fs::MetadataExt, path::Path};

use anyhow::{Context, Result, bail, ensure};
use projecthub_core::{
    config::{ProjectConfig, SecurityPatch},
    devices,
    import_config::{
        ImportSource, detect_compose_file, detect_devcontainer_file, import_compose,
        import_devcontainer,
    },
    lifecycle::{Hub, RegisterOptions},
    probe::doctor as run_doctor,
    provisioning::{Base, Package},
    runner::SystemRunner,
};
use rmcp::{ErrorData, model::CallToolResult};
use rustix::{
    fs::{Mode, OFlags, open},
    process::geteuid,
};
use serde_json::json;
use zeroize::Zeroizing;

use super::{
    params::{
        CatalogParams, CleanParams, ConfigPatch, ConfirmParams, CreateParams, DeviceParams,
        ExportParams, ImportExternalParams, ImportExternalSource, ImportParams, NamedTask,
        PathParams, ProjectParams, SecurityUpdateParams, SetTaskParams, SettingsParams,
        SnapshotParams,
    },
    pending_config, project_query, query, runtime_summary, settings,
};
use crate::workspace;

pub(super) async fn create_project(args: CreateParams) -> Result<CallToolResult, ErrorData> {
    query(move || {
        ensure!(args.path.is_absolute(), "Use an absolute workspace path");
        let hub = Hub::open()?;
        let setup = args.options.unwrap_or_default();
        let entry = hub.create_provisioned(
            &args.project,
            &args.path,
            &setup.registration(args.template.as_deref(), args.image.as_deref()),
            &setup.provisioning(),
            |_| {},
        )?;
        setup.finish(&hub, &entry)
    })
    .await
}

pub(super) async fn register_project(args: PathParams) -> Result<CallToolResult, ErrorData> {
    query(move || {
        ensure!(args.path.is_absolute(), "Use an absolute workspace path");
        let hub = Hub::open()?;
        let setup = args.options.unwrap_or_default();
        let entry = hub.init_provisioned(
            &args.path,
            args.project.as_deref(),
            &setup.registration(args.template.as_deref(), args.image.as_deref()),
            &setup.provisioning(),
            |_| {},
        )?;
        setup.finish(&hub, &entry)
    })
    .await
}

pub(super) async fn start_project(args: ProjectParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, |hub, entry| {
        hub.start(&entry, |_| {})?;
        Ok(json!({"project": entry.name, "started": true}))
    })
    .await
}

pub(super) async fn stop_project(args: ProjectParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, |hub, entry| {
        hub.stop(&entry)?;
        workspace::close_project(&hub, &entry)?;
        Ok(json!({"project": entry.name, "stopped": true}))
    })
    .await
}

pub(super) async fn apply_project(args: ConfirmParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, move |hub, entry| {
        ensure!(
            args.confirm == entry.name,
            "Pass the exact project name in confirm"
        );
        hub.apply(&entry, |_| {})?;
        workspace::close_project(&hub, &entry)?;
        Ok(json!({"project": entry.name, "applied": true}))
    })
    .await
}

pub(super) async fn snapshot_project(args: SnapshotParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, move |hub, entry| {
        let image = hub.snapshot(&entry, args.tag.as_deref(), |_| {})?;
        Ok(json!({"project": entry.name, "image": image}))
    })
    .await
}

pub(super) async fn export_project(args: ExportParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, move |hub, entry| {
        ensure!(args.output.is_absolute(), "Use an absolute archive path");
        hub.export_project(&entry, &args.output, args.snapshot.as_deref(), |_| {})?;
        Ok(json!({"project": entry.name, "archive": args.output}))
    })
    .await
}

pub(super) async fn import_project(args: ImportParams) -> Result<CallToolResult, ErrorData> {
    query(move || {
        ensure!(
            args.path.is_absolute() && args.archive.is_absolute(),
            "Use absolute archive and workspace paths"
        );
        let entry = Hub::open()?.import_project(&args.archive, &args.path)?;
        Ok(json!({"project": entry.name, "workspace": entry.workspace_path}))
    })
    .await
}

pub(super) async fn delete_project(args: ConfirmParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, move |hub, entry| {
        ensure!(
            args.confirm == entry.name,
            "Pass the exact project name in confirm"
        );
        workspace::close_project(&hub, &entry)?;
        hub.delete(&entry)?;
        Ok(json!({"project": entry.name, "deleted": true}))
    })
    .await
}

pub(super) async fn clean_project(args: CleanParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, move |hub, entry| {
        ensure!(
            args.confirm == entry.name,
            "Pass the exact project name in confirm"
        );
        hub.clean_with_image(&entry, args.prune_image)?;
        workspace::close_project(&hub, &entry)?;
        Ok(json!({"project": entry.name, "cleaned": true, "workspace": entry.workspace_path}))
    })
    .await
}

pub(super) async fn get_project_config(args: ProjectParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, |hub, entry| {
        Ok(json!({"project": entry.name, "config": hub.project_config(&entry)?}))
    })
    .await
}

pub(super) async fn update_project_config(args: ConfigPatch) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, move |hub, entry| {
        hub.update_project_config(&entry, args.patch)?;
        pending_config(&hub, &entry)
    })
    .await
}

pub(super) async fn get_project_security(args: ProjectParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, |hub, entry| {
        let config = ProjectConfig::load(&entry.workspace_path)?;
        let apply_needed = hub
            .status(&entry)
            .map(|status| status.drift)
            .unwrap_or(false);
        Ok(json!({
            "project": entry.name,
            "preset": config.capabilities.preset_label(),
            "capabilities": config.capabilities,
            "apply_needed": apply_needed,
        }))
    })
    .await
}

pub(super) async fn update_project_security(
    args: SecurityUpdateParams,
    allow_security_escalation: bool,
) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, move |hub, entry| {
        let patch = SecurityPatch {
            access: args.access,
            network: args.network,
            ipc: args.ipc,
            gpu: args.gpu,
            gui: args.gui,
            virtual_gui: args.virtual_gui,
            audio: args.audio,
            usb_bus: args.usb_bus,
            keep_groups: args.keep_groups,
            selinux_confinement: args.selinux_confinement,
            drop_capabilities: args.drop_capabilities,
            no_root: args.no_root,
        };
        let current = ProjectConfig::load(&entry.workspace_path)?.capabilities;
        let mut candidate = current.clone();
        candidate.apply_patch(&patch);
        ensure!(
            allow_security_escalation || !candidate.is_escalation_from(&current),
            "Security escalation is blocked in MCP by default. Restart the MCP server with --allow-security-escalation or adjust capabilities in the TUI/CLI."
        );
        let caps = hub.update_security(&entry, &patch, |_| {})?;
        let apply_needed = hub
            .status(&entry)
            .map(|status| status.drift)
            .unwrap_or(false);
        Ok(json!({
            "project": entry.name,
            "saved": true,
            "preset": caps.preset_label(),
            "capabilities": caps,
            "apply_needed": apply_needed,
        }))
    })
    .await
}

pub(super) async fn import_external_config(
    args: ImportExternalParams,
) -> Result<CallToolResult, ErrorData> {
    query(move || {
        ensure!(args.path.is_absolute(), "Use an absolute workspace path");
        let hub = Hub::open()?;
        let source = match args.source {
            ImportExternalSource::Compose => ImportExternalSource::Compose,
            ImportExternalSource::Devcontainer => ImportExternalSource::Devcontainer,
            ImportExternalSource::Auto => {
                if let Some(file) = &args.file {
                    let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    if name.contains("devcontainer")
                        || matches!(
                            file.extension().and_then(|e| e.to_str()),
                            Some("json" | "jsonc")
                        )
                    {
                        ImportExternalSource::Devcontainer
                    } else {
                        ImportExternalSource::Compose
                    }
                } else if detect_compose_file(&args.path).is_some() {
                    ImportExternalSource::Compose
                } else if detect_devcontainer_file(&args.path).is_some() {
                    ImportExternalSource::Devcontainer
                } else {
                    bail!(
                        "No Compose or Dev Container configuration found in {}",
                        args.path.display()
                    );
                }
            }
        };
        let report = match source {
            ImportExternalSource::Compose => import_compose(
                &args.path,
                args.file.as_deref(),
                args.name.as_deref(),
                args.service.as_deref(),
            )?,
            ImportExternalSource::Devcontainer => {
                import_devcontainer(&args.path, args.file.as_deref(), args.name.as_deref())?
            }
            ImportExternalSource::Auto => unreachable!(),
        };
        let options = RegisterOptions {
            access: args.access,
            start: args.start,
            ..RegisterOptions::default()
        };
        let entry = hub.init_imported(&args.path, &report, &options, |_| {})?;
        let source_label = match report.source_kind {
            ImportSource::Compose => "compose",
            ImportSource::DevContainer => "devcontainer",
        };
        Ok(json!({
            "project": entry.name,
            "workspace": entry.workspace_path,
            "source": source_label,
            "source_path": report.source_path,
            "primary_service": report.primary_service,
            "warnings": report.warnings,
            "started": args.start,
        }))
    })
    .await
}

pub(super) async fn list_tasks(args: ProjectParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, |hub, entry| {
        Ok(json!({"project": entry.name, "tasks": hub.configured_tasks(&entry)?}))
    })
    .await
}

pub(super) async fn set_task(args: SetTaskParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, move |hub, entry| {
        hub.set_task(&entry, &args.name, args.task)?;
        pending_config(&hub, &entry)
    })
    .await
}

pub(super) async fn remove_task(args: NamedTask) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, move |hub, entry| {
        hub.remove_task(&entry, &args.name)?;
        pending_config(&hub, &entry)
    })
    .await
}

pub(super) async fn runtime_activity(args: ProjectParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, |hub, entry| {
        let summary = runtime_summary(&hub, &entry)?;
        Ok(json!({
            "project": entry.name,
            "state": summary.state,
            "services": summary.services,
            "activity": summary.activity,
        }))
    })
    .await
}

pub(super) async fn list_templates() -> Result<CallToolResult, ErrorData> {
    query(|| {
        let templates: Vec<_> = Hub::open()?
            .templates()?
            .into_iter()
            .map(|template| {
                json!({
                    "name": template.name,
                    "source": template.source,
                    "description": template.description,
                    "error": template.error,
                })
            })
            .collect();
        Ok(json!({"templates": templates}))
    })
    .await
}

pub(super) async fn list_images() -> Result<CallToolResult, ErrorData> {
    query(|| Ok(json!({"images": Hub::open()?.local_images()?}))).await
}

pub(super) async fn environment_catalog(args: CatalogParams) -> Result<CallToolResult, ErrorData> {
    query(move || {
        let os: Vec<_> = Base::ALL
            .iter()
            .map(|&base| {
                json!({
                    "id": base,
                    "label": base.label(),
                    "description": base.description(),
                    "unavailable_reason": base.unavailable_reason(),
                })
            })
            .collect();
        let packages: Vec<_> = Package::ALL
            .iter()
            .filter_map(|&package| {
                let reason = package.unavailable_reason(args.os, &[]);
                if args.os.is_some() && reason.is_some() {
                    return None;
                }
                Some(json!({
                    "id": package,
                    "label": package.label(),
                    "description": package.description(),
                    "development_default": Package::DEVELOPMENT_DEFAULTS.contains(&package),
                    "unavailable_reason": reason,
                }))
            })
            .collect();
        Ok(json!({"os": os, "packages": packages, "selected_os": args.os}))
    })
    .await
}

pub(super) async fn get_project_settings(args: ProjectParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, |hub, entry| settings(&hub, &entry)).await
}

pub(super) async fn set_project_settings(
    args: SettingsParams,
) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, move |hub, entry| {
        ensure!(
            !(args.clear_root_password && args.root_password_file.is_some()),
            "Choose either a new password file or clear_root_password"
        );
        if let Some(path) = args.root_password_file {
            let password = read_password(&path)?;
            hub.set_root_password(&entry, Some(password.trim_end_matches(['\r', '\n'])))?;
        } else if args.clear_root_password {
            hub.set_root_password(&entry, None)?;
        }
        if args.emulator.is_some() || args.shell.is_some() {
            hub.set_terminal_preferences(&entry, args.emulator, args.shell)?;
        }
        settings(&hub, &entry)
    })
    .await
}

pub(super) async fn scan_devices() -> Result<CallToolResult, ErrorData> {
    query(|| {
        let devices: Vec<_> = devices::scan()?
            .into_iter()
            .map(|device| {
                json!({
                    "path": device.path,
                    "target": device.target,
                    "kind": device.kind,
                    "description": device.description,
                    "accessible": device.accessible,
                })
            })
            .collect();
        Ok(json!({"devices": devices}))
    })
    .await
}

pub(super) async fn attach_device(args: DeviceParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, move |hub, entry| {
        let path = hub.attach_device(&entry, &args.path, |_| {})?;
        let mut result = pending_config(&hub, &entry)?;
        result["path"] = json!(path);
        Ok(result)
    })
    .await
}

pub(super) async fn detach_device(args: DeviceParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, move |hub, entry| {
        let removed = hub.detach_device(&entry, &args.path, |_| {})?;
        let mut result = pending_config(&hub, &entry)?;
        result["removed"] = json!(removed);
        Ok(result)
    })
    .await
}

pub(super) async fn list_projects() -> Result<CallToolResult, ErrorData> {
    query(|| Ok(json!({"projects": Hub::open()?.overview()?}))).await
}

pub(super) async fn project_status(args: ProjectParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, |hub, entry| {
        let status = hub.status(&entry)?;
        let summary = runtime_summary(&hub, &entry)?;
        Ok(json!({
            "project": entry.name,
            "workspace": entry.workspace_path,
            "runtime": status,
            "services": summary.services,
            "activity": summary.activity,
        }))
    })
    .await
}

pub(super) async fn doctor() -> Result<CallToolResult, ErrorData> {
    query(|| {
        let host = Hub::open()?.host()?;
        let checks: Vec<_> = run_doctor(&SystemRunner, &host)
            .into_iter()
            .map(|check| {
                json!({
                    "name": check.name,
                    "ready": check.ready,
                    "detail": check.detail,
                })
            })
            .collect();
        Ok(json!({"checks": checks}))
    })
    .await
}

fn read_password(path: &Path) -> Result<Zeroizing<String>> {
    ensure!(path.is_absolute(), "Use an absolute password file path");
    let file = fs::File::from(
        open(
            path,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .context("Open the private password file")?,
    );
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.uid() == geteuid().as_raw() && metadata.mode() & 0o077 == 0,
        "Use a regular password file owned by this user with no group or other permissions"
    );
    let mut raw = Zeroizing::new(Vec::new());
    file.take(258).read_to_end(&mut raw)?;
    ensure!(raw.len() <= 257, "The password file is too long");
    let bytes = std::mem::take(&mut *raw);
    match String::from_utf8(bytes) {
        Ok(text) => Ok(Zeroizing::new(text)),
        Err(err) => {
            let _zero = Zeroizing::new(err.into_bytes());
            bail!("The password file must contain valid UTF-8");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::*;

    static SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "phub-mcp-pw-test-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn read_password_handles_multibyte_utf8_boundaries() {
        let dir = TempDir::new();

        // 1 + 129 * 2 = 259 bytes; taking 258 bytes splits the 129th 'é'.
        // Must report "too long" rather than an invalid UTF-8 boundary error.
        let split_path = dir.0.join("split.txt");
        let mut split_bytes = vec![b'a'];
        split_bytes.extend("é".repeat(129).as_bytes());
        fs::write(&split_path, split_bytes).expect("write split password");
        fs::set_permissions(&split_path, fs::Permissions::from_mode(0o600)).expect("chmod");
        let err = read_password(&split_path).expect_err("over-limit file must fail");
        assert!(format!("{err:#}").contains("too long"), "{err:#}");

        // 127 * 'é' + '\n' = 255 bytes total -> accepted.
        let ok_path = dir.0.join("ok.txt");
        let mut ok_bytes = "é".repeat(127).into_bytes();
        ok_bytes.push(b'\n');
        fs::write(&ok_path, ok_bytes).expect("write ok password");
        fs::set_permissions(&ok_path, fs::Permissions::from_mode(0o600)).expect("chmod");
        let password = read_password(&ok_path).expect("255-byte multibyte password must succeed");
        assert_eq!(password.trim_end_matches(['\r', '\n']).len(), 254);
    }
}
