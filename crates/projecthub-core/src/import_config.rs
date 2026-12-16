//! Import `compose.yaml` and `devcontainer.json` workspaces into `projecthub.yaml`.

use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
};

use serde::Serialize;
use serde_json::Value as JsonValue;
use serde_yaml_ng::Value as YamlValue;

use crate::{
    config::{
        Build, CONFIG_FILE, Capabilities, DeviceConfig, ProjectConfig, Service, Workspace,
        is_valid_variable_name, valid_data_path, validate_name,
    },
    error::{CoreError, invalid, io_error},
    tasks::Task,
};

const COMPOSE_CANDIDATES: &[&str] = &[
    "compose.yaml",
    "compose.yml",
    "docker-compose.yaml",
    "docker-compose.yml",
];

const DEVCONTAINER_CANDIDATES: &[&str] = &[".devcontainer/devcontainer.json", ".devcontainer.json"];

/// Source format detected or selected for external configuration import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImportSource {
    /// Docker / Podman Compose file (`compose.yaml`, `docker-compose.yml`, etc.).
    Compose,
    /// VS Code Dev Container specification (`devcontainer.json`, JSONC).
    DevContainer,
}

/// Generated ProjectHub configuration together with diagnostic notes for unsupported fields.
#[derive(Debug)]
pub struct ImportReport {
    /// Validated `projecthub.yaml` model ready to write and register.
    pub config: ProjectConfig,
    /// Source format used during conversion.
    pub source_kind: ImportSource,
    /// Path to the imported source file.
    pub source_path: PathBuf,
    /// Primary service chosen when importing a Compose file.
    pub primary_service: Option<String>,
    /// Human-readable warnings for settings skipped or normalized during import.
    pub warnings: Vec<String>,
}

/// Return the first standard Compose file present at the workspace root.
pub fn detect_compose_file(workspace: &Path) -> Option<PathBuf> {
    COMPOSE_CANDIDATES
        .iter()
        .map(|name| workspace.join(name))
        .find(|path| path.is_file())
}

/// Return the first standard Dev Container specification present in the workspace.
pub fn detect_devcontainer_file(workspace: &Path) -> Option<PathBuf> {
    DEVCONTAINER_CANDIDATES
        .iter()
        .map(|rel| workspace.join(rel))
        .find(|path| path.is_file())
}

/// Convert a `compose.yaml` / `docker-compose.yml` file into an isolated `ProjectConfig`.
///
/// # Errors
/// Returns parse, path, or validation errors when no usable primary service can be constructed.
pub fn import_compose(
    workspace: &Path,
    file: Option<&Path>,
    project_name: Option<&str>,
    primary_service: Option<&str>,
) -> Result<ImportReport, CoreError> {
    let ws = canonical_dir(workspace)?;
    let source_path = match file {
        Some(path) => resolve_source_file(&ws, path)?,
        None => detect_compose_file(&ws).ok_or_else(|| {
            invalid(
                "No compose.yaml, compose.yml, docker-compose.yaml, or docker-compose.yml found",
            )
        })?,
    };
    let text = fs::read_to_string(&source_path)
        .map_err(|err| io_error("Read Compose file", &source_path, err))?;
    let root: YamlValue = serde_yaml_ng::from_str(&text).map_err(|source| CoreError::Yaml {
        path: source_path.clone(),
        source,
    })?;
    let mut warnings = Vec::new();
    let root_map = root
        .as_mapping()
        .ok_or_else(|| invalid("Compose file root must be a YAML mapping"))?;
    let compose_dir = source_path.parent().unwrap_or(&ws);

    let services_map = root_map
        .get(YamlValue::String("services".into()))
        .and_then(YamlValue::as_mapping)
        .filter(|map| !map.is_empty())
        .ok_or_else(|| invalid("Compose file defines no services"))?;

    if root_map.contains_key(YamlValue::String("networks".into())) {
        warnings.push(
            "Top-level Compose 'networks' replaced by ProjectHub isolated pod network (127.0.0.1 intra-pod)."
                .into(),
        );
    }

    let primary_key = select_primary_compose_service(services_map, primary_service)?;
    let primary_val = services_map
        .get(YamlValue::String(primary_key.clone()))
        .and_then(YamlValue::as_mapping)
        .ok_or_else(|| invalid(format!("Compose service {primary_key:?} must be a mapping")))?;

    let raw_name = project_name
        .map(str::to_owned)
        .or_else(|| {
            yaml_str(root_map, "name")
                .map(str::to_owned)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| fallback_dir_name(&ws));
    let name = derive_project_name(Some(&raw_name), &ws)?;

    let mut image = yaml_str(primary_val, "image").map(str::to_owned);
    let mut build = None;
    if let Some(build_val) = primary_val.get(YamlValue::String("build".into())) {
        match parse_compose_build(build_val, compose_dir, &ws, &mut warnings) {
            Some(parsed_build) => {
                build = Some(parsed_build);
                image = None;
            }
            None if image.is_none() => {
                return Err(invalid(format!(
                    "Primary service {primary_key:?} build context could not be mapped inside workspace"
                )));
            }
            None => {}
        }
    }
    if image.is_none() && build.is_none() {
        return Err(invalid(format!(
            "Primary service {primary_key:?} specifies neither an image nor a build"
        )));
    }

    let mut container_path = PathBuf::from("/workspace");
    if let Some(workdir) = yaml_str(primary_val, "working_dir") {
        let candidate = PathBuf::from(workdir);
        let probe_ws = Workspace {
            container_path: candidate.clone(),
        };
        let mut probe_cfg = minimal_probe(&name, image.clone(), build.clone());
        probe_cfg.workspace = probe_ws;
        if probe_cfg.validate().is_ok() {
            container_path = candidate;
        } else {
            warnings.push(format!(
                "Kept /workspace instead of unsupported or reserved working_dir {workdir:?}."
            ));
        }
    }

    let mut capabilities = Capabilities::default();
    let mut env = BTreeMap::new();
    let mut devices = Vec::new();
    let mut services = BTreeMap::new();
    let mut setup = Vec::new();
    let mut tasks = BTreeMap::new();

    collect_compose_env_files(
        primary_val,
        compose_dir,
        &ws,
        &mut env,
        &mut warnings,
        &primary_key,
    );
    collect_compose_env(primary_val, &mut env, &mut warnings, &primary_key);
    collect_compose_ports(primary_val, &mut capabilities.ports, &mut warnings);
    collect_compose_devices(primary_val, &mut devices, &mut warnings);
    collect_compose_volumes(primary_val, &mut warnings, &primary_key, None);
    warn_unsupported_compose_keys(primary_val, &primary_key, &mut warnings);

    if let Some(cmd) = extract_compose_command(primary_val, "command", &mut warnings, &primary_key)
    {
        let joined = shell_join(&cmd);
        if !joined.is_empty() {
            warnings.push(format!(
                "Primary service {primary_key:?} command mapped to start task 'service-command'."
            ));
            tasks.insert("service-command".into(), Task::Start { command: joined });
        }
    }
    let _ = &mut setup;

    for (k, v) in services_map {
        let Some(svc_name_raw) = k.as_str() else {
            continue;
        };
        if svc_name_raw == primary_key {
            continue;
        }
        let Some(svc_map) = v.as_mapping() else {
            warnings.push(format!("Skipped non-mapping service {svc_name_raw:?}."));
            continue;
        };
        let svc_name = match derive_project_name(Some(svc_name_raw), &ws) {
            Ok(valid) => valid,
            Err(_) => {
                warnings.push(format!(
                    "Skipped service with invalid name {svc_name_raw:?}."
                ));
                continue;
            }
        };
        let mut svc_image = yaml_str(svc_map, "image").map(str::to_owned);
        let mut svc_build = None;
        if let Some(build_val) = svc_map.get(YamlValue::String("build".into()))
            && let Some(parsed_build) =
                parse_compose_build(build_val, compose_dir, &ws, &mut warnings)
        {
            svc_build = Some(parsed_build);
            svc_image = None;
        }
        if svc_image.is_none() && svc_build.is_none() {
            warnings.push(format!(
                "Skipped sidecar {svc_name_raw:?}: sidecar services require an OCI image or workspace build context."
            ));
            continue;
        }
        let mut svc_env = BTreeMap::new();
        collect_compose_env_files(
            svc_map,
            compose_dir,
            &ws,
            &mut svc_env,
            &mut warnings,
            svc_name_raw,
        );
        collect_compose_env(svc_map, &mut svc_env, &mut warnings, svc_name_raw);
        collect_compose_ports(svc_map, &mut capabilities.ports, &mut warnings);

        let command = extract_compose_command(svc_map, "command", &mut warnings, svc_name_raw)
            .unwrap_or_default();
        let entrypoint =
            extract_compose_command(svc_map, "entrypoint", &mut warnings, svc_name_raw);

        let mut data_volume = false;
        let mut data_path = None;
        collect_compose_volumes(
            svc_map,
            &mut warnings,
            svc_name_raw,
            Some((&mut data_volume, &mut data_path)),
        );
        warn_unsupported_compose_keys(svc_map, svc_name_raw, &mut warnings);

        services.insert(
            svc_name,
            Service {
                image: svc_image,
                build: svc_build,
                command,
                entrypoint,
                env: svc_env,
                data_volume,
                data_path,
            },
        );
    }

    let config = ProjectConfig {
        version: 1,
        name,
        template: None,
        image,
        build,
        workspace: Workspace { container_path },
        capabilities,
        devices,
        env,
        setup,
        provision: None,
        services,
        tasks,
    };
    config.validate()?;

    Ok(ImportReport {
        config,
        source_kind: ImportSource::Compose,
        source_path,
        primary_service: Some(primary_key),
        warnings,
    })
}

/// Convert a `.devcontainer/devcontainer.json` (JSONC) specification into an isolated `ProjectConfig`.
///
/// # Errors
/// Returns parse, path, or validation errors when no usable environment configuration is found.
pub fn import_devcontainer(
    workspace: &Path,
    file: Option<&Path>,
    project_name: Option<&str>,
) -> Result<ImportReport, CoreError> {
    let ws = canonical_dir(workspace)?;
    let source_path = match file {
        Some(path) => resolve_source_file(&ws, path)?,
        None => detect_devcontainer_file(&ws).ok_or_else(|| {
            invalid("No .devcontainer/devcontainer.json or .devcontainer.json found")
        })?,
    };
    let text = fs::read_to_string(&source_path)
        .map_err(|err| io_error("Read devcontainer.json", &source_path, err))?;
    let parsed = jsonc_parser::parse_to_value(&text, &Default::default()).map_err(|err| {
        invalid(format!(
            "Failed to parse JSONC in {}: {err}",
            source_path.display()
        ))
    })?;
    let Some(JsonValue::Object(obj)) = parsed.map(jsonc_to_serde) else {
        return Err(invalid("devcontainer.json root must be a JSON object"));
    };

    let mut warnings = Vec::new();
    let dc_dir = source_path.parent().unwrap_or(&ws);

    // Handle compose-backed devcontainers cleanly.
    if let Some(compose_val) = obj.get("dockerComposeFile") {
        let first_compose = match compose_val {
            JsonValue::String(s) => Some(s.as_str()),
            JsonValue::Array(items) => items.first().and_then(JsonValue::as_str),
            _ => None,
        }
        .ok_or_else(|| invalid("Unsupported dockerComposeFile value in devcontainer.json"))?;
        if matches!(compose_val, JsonValue::Array(items) if items.len() > 1) {
            warnings.push(
                "Multiple dockerComposeFile entries are not merged automatically; imported the first compose file."
                    .into(),
            );
        }
        let compose_path = dc_dir.join(first_compose);
        let svc_hint = obj.get("service").and_then(JsonValue::as_str);
        let dc_name = project_name.map(str::to_owned).or_else(|| {
            obj.get("name")
                .and_then(JsonValue::as_str)
                .map(str::to_owned)
        });
        let mut report = import_compose(&ws, Some(&compose_path), dc_name.as_deref(), svc_hint)?;
        report.warnings.extend(warnings);
        apply_devcontainer_overlays(&obj, &mut report.config, &mut report.warnings);
        report.config.validate()?;
        report.source_kind = ImportSource::DevContainer;
        report.source_path = source_path;
        return Ok(report);
    }

    let raw_name = project_name
        .map(str::to_owned)
        .or_else(|| {
            obj.get("name")
                .and_then(JsonValue::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| fallback_dir_name(&ws));
    let name = derive_project_name(Some(&raw_name), &ws)?;

    let mut image = obj
        .get("image")
        .and_then(JsonValue::as_str)
        .map(str::to_owned);
    let mut build = None;

    if let Some(build_obj) = obj.get("build").and_then(JsonValue::as_object) {
        let context_raw = build_obj
            .get("context")
            .and_then(JsonValue::as_str)
            .unwrap_or(".");
        let dockerfile_raw = build_obj
            .get("dockerfile")
            .and_then(JsonValue::as_str)
            .unwrap_or("Dockerfile");
        let args = json_str_map(build_obj.get("args"));
        build = map_workspace_build(
            dc_dir,
            &ws,
            context_raw,
            dockerfile_raw,
            args,
            &mut warnings,
        )?;
        image = None;
    } else if let Some(dockerfile_raw) = obj.get("dockerFile").and_then(JsonValue::as_str) {
        let context_raw = obj
            .get("context")
            .and_then(JsonValue::as_str)
            .unwrap_or(".");
        build = map_workspace_build(
            dc_dir,
            &ws,
            context_raw,
            dockerfile_raw,
            BTreeMap::new(),
            &mut warnings,
        )?;
        image = None;
    }

    if image.is_none() && build.is_none() {
        return Err(invalid(
            "devcontainer.json must define 'image', 'build', 'dockerFile', or 'dockerComposeFile'",
        ));
    }

    let mut config = minimal_probe(&name, image, build);
    apply_devcontainer_overlays(&obj, &mut config, &mut warnings);
    config.validate()?;

    Ok(ImportReport {
        config,
        source_kind: ImportSource::DevContainer,
        source_path,
        primary_service: None,
        warnings,
    })
}

fn apply_devcontainer_overlays(
    obj: &serde_json::Map<String, JsonValue>,
    config: &mut ProjectConfig,
    warnings: &mut Vec<String>,
) {
    if let Some(folder) = obj.get("workspaceFolder").and_then(JsonValue::as_str) {
        let prev = config.workspace.container_path.clone();
        let candidate = PathBuf::from(folder);
        config.workspace.container_path = candidate;
        if config.validate().is_err() {
            config.workspace.container_path = prev;
            warnings.push(format!(
                "Kept {} instead of unsupported workspaceFolder {folder:?}.",
                config.workspace.container_path.display()
            ));
        }
    }
    let container_ws = config
        .workspace
        .container_path
        .to_string_lossy()
        .into_owned();
    for key in ["containerEnv", "remoteEnv"] {
        if let Some(JsonValue::Object(map)) = obj.get(key) {
            for (k, v) in map {
                let Some(raw) = v.as_str() else {
                    continue;
                };
                if !is_valid_env_key(k) || raw.contains('\0') {
                    warnings.push(format!("Skipped invalid/reserved {key} entry {k:?}."));
                    continue;
                }
                let expanded = raw.replace("${containerWorkspaceFolder}", &container_ws);
                if expanded.contains("${") {
                    warnings.push(format!(
                        "Environment variable {k:?} retains unexpanded devcontainer substitution."
                    ));
                }
                config.env.insert(k.clone(), expanded);
            }
        }
    }
    if let Some(JsonValue::Array(ports)) = obj.get("forwardPorts") {
        for item in ports {
            if let Some(port_num) = item.as_u64() {
                insert_port(&mut config.capabilities.ports, port_num, port_num, warnings);
            } else if let Some(text) = item.as_str() {
                parse_port_string(text, &mut config.capabilities.ports, warnings);
            }
        }
    }
    for key in ["onCreateCommand", "postCreateCommand"] {
        if let Some(cmd) = obj.get(key).and_then(json_command_to_shell) {
            config.setup.push(cmd);
        } else if obj.contains_key(key) {
            warnings.push(format!(
                "Skipped unsupported {key} object syntax in devcontainer.json."
            ));
        }
    }
    if let Some(cmd) = obj.get("postStartCommand").and_then(json_command_to_shell) {
        config
            .tasks
            .entry("post-start".into())
            .or_insert(Task::Start { command: cmd });
    } else if obj.contains_key("postStartCommand") {
        warnings.push("Skipped unsupported postStartCommand format in devcontainer.json.".into());
    }

    for unsupported in [
        "features",
        "customizations",
        "mounts",
        "runArgs",
        "privileged",
        "capAdd",
    ] {
        if obj.contains_key(unsupported) {
            warnings.push(format!(
                "Dev Container field '{unsupported}' is not auto-applied; review projecthub.yaml manually."
            ));
        }
    }
}

fn minimal_probe(name: &str, image: Option<String>, build: Option<Build>) -> ProjectConfig {
    ProjectConfig {
        version: 1,
        name: name.to_owned(),
        template: None,
        image,
        build,
        workspace: Workspace::default(),
        capabilities: Capabilities::default(),
        devices: Vec::new(),
        env: BTreeMap::new(),
        setup: Vec::new(),
        provision: None,
        services: BTreeMap::new(),
        tasks: BTreeMap::new(),
    }
}

fn canonical_dir(path: &Path) -> Result<PathBuf, CoreError> {
    fs::canonicalize(path).map_err(|err| io_error("Inspect directory", path, err))
}

fn resolve_source_file(workspace: &Path, path: &Path) -> Result<PathBuf, CoreError> {
    let joined = if path.is_relative() {
        workspace.join(path)
    } else {
        path.to_path_buf()
    };
    let resolved = fs::canonicalize(&joined)
        .map_err(|err| io_error("Resolve imported configuration file", &joined, err))?;
    if !resolved.is_file() {
        return Err(invalid(format!(
            "Imported configuration path is not a file: {}",
            resolved.display()
        )));
    }
    Ok(resolved)
}

fn fallback_dir_name(workspace: &Path) -> String {
    workspace
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("project")
        .to_owned()
}

fn derive_project_name(raw: Option<&str>, fallback_ws: &Path) -> Result<String, CoreError> {
    let candidate = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| fallback_dir_name(fallback_ws));
    let mut sanitized = String::with_capacity(candidate.len());
    for ch in candidate.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() || matches!(lower, '-' | '_') {
            sanitized.push(lower);
        } else if !sanitized.ends_with('-') {
            sanitized.push('-');
        }
    }
    let trimmed = sanitized.trim_matches(|c| c == '-' || c == '_');
    let shortened: String = trimmed.chars().take(48).collect();
    validate_name(&shortened)?;
    Ok(shortened)
}

fn select_primary_compose_service(
    services: &serde_yaml_ng::Mapping,
    explicit: Option<&str>,
) -> Result<String, CoreError> {
    if let Some(name) = explicit {
        if services.contains_key(YamlValue::String(name.to_owned())) {
            return Ok(name.to_owned());
        }
        return Err(invalid(format!(
            "Compose service {name:?} was not found in services"
        )));
    }
    let mut keys: Vec<String> = services
        .keys()
        .filter_map(YamlValue::as_str)
        .map(str::to_owned)
        .collect();
    keys.sort();
    // Prefer a service mounting the project workspace root, then one defining `build`.
    for key in &keys {
        if let Some(map) = services
            .get(YamlValue::String(key.clone()))
            .and_then(YamlValue::as_mapping)
            && mounts_workspace_root(map)
        {
            return Ok(key.clone());
        }
    }
    for key in &keys {
        if let Some(map) = services
            .get(YamlValue::String(key.clone()))
            .and_then(YamlValue::as_mapping)
            && map.contains_key(YamlValue::String("build".into()))
        {
            return Ok(key.clone());
        }
    }
    keys.into_iter()
        .next()
        .ok_or_else(|| invalid("Compose file contains no named services"))
}

fn mounts_workspace_root(service: &serde_yaml_ng::Mapping) -> bool {
    let Some(YamlValue::Sequence(vols)) = service.get(YamlValue::String("volumes".into())) else {
        return false;
    };
    vols.iter().any(|item| match item {
        YamlValue::String(spec) => {
            let src = spec.split(':').next().unwrap_or("");
            matches!(src, "." | "./")
        }
        YamlValue::Mapping(m) => yaml_str(m, "source").is_some_and(|src| matches!(src, "." | "./")),
        _ => false,
    })
}

fn yaml_str<'a>(map: &'a serde_yaml_ng::Mapping, key: &str) -> Option<&'a str> {
    map.get(YamlValue::String(key.to_owned()))
        .and_then(YamlValue::as_str)
}

fn parse_compose_build(
    value: &YamlValue,
    compose_dir: &Path,
    workspace: &Path,
    warnings: &mut Vec<String>,
) -> Option<Build> {
    match value {
        YamlValue::String(context) => map_workspace_build(
            compose_dir,
            workspace,
            context,
            "Dockerfile",
            BTreeMap::new(),
            warnings,
        )
        .ok()
        .flatten(),
        YamlValue::Mapping(map) => {
            let context = yaml_str(map, "context").unwrap_or(".");
            let dockerfile = yaml_str(map, "dockerfile").unwrap_or("Dockerfile");
            let mut args = BTreeMap::new();
            if let Some(raw_args) = map.get(YamlValue::String("args".into())) {
                match raw_args {
                    YamlValue::Mapping(m) => {
                        for (k, v) in m {
                            if let (Some(ks), Some(vs)) = (k.as_str(), scalar_to_string(v))
                                && is_valid_variable_name(ks)
                            {
                                args.insert(ks.to_owned(), vs);
                            }
                        }
                    }
                    YamlValue::Sequence(seq) => {
                        for item in seq {
                            if let Some(line) = item.as_str()
                                && let Some((k, v)) = line.split_once('=')
                                && is_valid_variable_name(k)
                            {
                                args.insert(k.to_owned(), v.to_owned());
                            }
                        }
                    }
                    _ => {}
                }
            }
            map_workspace_build(compose_dir, workspace, context, dockerfile, args, warnings)
                .ok()
                .flatten()
        }
        _ => None,
    }
}

fn map_workspace_build(
    base_dir: &Path,
    workspace: &Path,
    context_raw: &str,
    dockerfile_raw: &str,
    args: BTreeMap<String, String>,
    warnings: &mut Vec<String>,
) -> Result<Option<Build>, CoreError> {
    let context_abs = fs::canonicalize(base_dir.join(context_raw))
        .unwrap_or_else(|_| normalize_lexical(&base_dir.join(context_raw)));
    let Ok(context_rel) = context_abs.strip_prefix(workspace) else {
        warnings.push(format!(
            "Skipped build context {context_raw:?} because it resolves outside the workspace."
        ));
        return Ok(None);
    };
    let context = if context_rel.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        context_rel.to_path_buf()
    };

    let df_path = Path::new(dockerfile_raw);
    let containerfile = if df_path.is_absolute() {
        let Ok(rel) = df_path.strip_prefix(&context_abs) else {
            warnings.push(format!(
                "Skipped absolute Dockerfile path {dockerfile_raw:?} outside build context."
            ));
            return Ok(None);
        };
        rel.to_path_buf()
    } else {
        let joined_df = normalize_lexical(&context_abs.join(df_path));
        if let Ok(rel) = joined_df.strip_prefix(&context_abs) {
            if rel.as_os_str().is_empty() {
                PathBuf::from("Dockerfile")
            } else {
                rel.to_path_buf()
            }
        } else {
            warnings.push(format!(
                "Skipped Dockerfile {dockerfile_raw:?} escaping build context."
            ));
            return Ok(None);
        }
    };

    Ok(Some(Build {
        context,
        containerfile,
        args,
    }))
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

fn is_valid_env_key(key: &str) -> bool {
    is_valid_variable_name(key) && !matches!(key, "HOME" | "USER" | "LOGNAME" | "PHUB_PROJECT")
}

fn scalar_to_string(val: &YamlValue) -> Option<String> {
    match val {
        YamlValue::String(s) => Some(s.clone()),
        YamlValue::Bool(b) => Some(b.to_string()),
        YamlValue::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn collect_compose_env_files(
    service: &serde_yaml_ng::Mapping,
    compose_dir: &Path,
    workspace: &Path,
    out: &mut BTreeMap<String, String>,
    warnings: &mut Vec<String>,
    service_name: &str,
) {
    let Some(val) = service.get(YamlValue::String("env_file".into())) else {
        return;
    };
    let mut specs: Vec<(&str, bool)> = Vec::new();
    match val {
        YamlValue::String(s) => specs.push((s.as_str(), true)),
        YamlValue::Sequence(items) => {
            for item in items {
                match item {
                    YamlValue::String(s) => specs.push((s.as_str(), true)),
                    YamlValue::Mapping(m) => {
                        let Some(path) = yaml_str(m, "path") else {
                            continue;
                        };
                        let required = m
                            .get(YamlValue::String("required".into()))
                            .and_then(YamlValue::as_bool)
                            .unwrap_or(true);
                        specs.push((path, required));
                    }
                    _ => {}
                }
            }
        }
        _ => return,
    }

    for (raw_path, required) in specs {
        let candidate = if Path::new(raw_path).is_absolute() {
            PathBuf::from(raw_path)
        } else {
            normalize_lexical(&compose_dir.join(raw_path))
        };
        let resolved = match fs::canonicalize(&candidate) {
            Ok(real) => real,
            Err(_) => {
                if required {
                    warnings.push(format!(
                        "Service {service_name:?} env_file {raw_path:?} was not found and was skipped."
                    ));
                }
                continue;
            }
        };
        if !resolved.starts_with(workspace) {
            warnings.push(format!(
                "Skipped env_file {raw_path:?} on service {service_name:?}: path escapes workspace."
            ));
            continue;
        }
        let Ok(content) = fs::read_to_string(&resolved) else {
            warnings.push(format!(
                "Could not read env_file {raw_path:?} on service {service_name:?}."
            ));
            continue;
        };
        for line in content.lines() {
            let trimmed = line.trim_end_matches('\r').trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((key_raw, val_raw)) = trimmed.split_once('=') else {
                continue;
            };
            let key = key_raw.trim();
            let val_trimmed = val_raw.trim();
            let val = if val_trimmed.len() >= 2
                && ((val_trimmed.starts_with('"') && val_trimmed.ends_with('"'))
                    || (val_trimmed.starts_with('\'') && val_trimmed.ends_with('\'')))
            {
                &val_trimmed[1..val_trimmed.len() - 1]
            } else {
                val_trimmed
            };
            if is_valid_env_key(key) && !val.contains('\0') {
                out.insert(key.to_owned(), val.to_owned());
            } else {
                warnings.push(format!(
                    "Skipped invalid/reserved env key {key:?} in env_file {raw_path:?} for service {service_name:?}."
                ));
            }
        }
    }
}

fn collect_compose_env(
    service: &serde_yaml_ng::Mapping,
    out: &mut BTreeMap<String, String>,
    warnings: &mut Vec<String>,
    service_name: &str,
) {
    let Some(env_val) = service.get(YamlValue::String("environment".into())) else {
        return;
    };
    match env_val {
        YamlValue::Mapping(m) => {
            for (k, v) in m {
                let Some(key) = k.as_str() else {
                    continue;
                };
                let Some(val) = scalar_to_string(v) else {
                    warnings.push(format!(
                        "Service {service_name:?} env {key:?} has no inline value and was skipped."
                    ));
                    continue;
                };
                if is_valid_env_key(key) && !val.contains('\0') {
                    out.insert(key.to_owned(), val);
                } else {
                    warnings.push(format!(
                        "Skipped invalid/reserved env key {key:?} in service {service_name:?}."
                    ));
                }
            }
        }
        YamlValue::Sequence(seq) => {
            for item in seq {
                let Some(entry) = item.as_str() else {
                    continue;
                };
                let Some((key, val)) = entry.split_once('=') else {
                    warnings.push(format!(
                        "Service {service_name:?} passthrough env {entry:?} without value was skipped."
                    ));
                    continue;
                };
                if is_valid_env_key(key) && !val.contains('\0') {
                    out.insert(key.to_owned(), val.to_owned());
                } else {
                    warnings.push(format!(
                        "Skipped invalid/reserved env key {key:?} in service {service_name:?}."
                    ));
                }
            }
        }
        _ => {}
    }
}

fn collect_compose_ports(
    service: &serde_yaml_ng::Mapping,
    ports: &mut BTreeMap<u16, u16>,
    warnings: &mut Vec<String>,
) {
    let Some(YamlValue::Sequence(items)) = service.get(YamlValue::String("ports".into())) else {
        return;
    };
    for item in items {
        match item {
            YamlValue::String(text) => parse_port_string(text, ports, warnings),
            YamlValue::Number(num) => {
                if let Some(port) = num.as_u64() {
                    insert_port(ports, port, port, warnings);
                }
            }
            YamlValue::Mapping(m) => {
                let target = m
                    .get(YamlValue::String("target".into()))
                    .and_then(YamlValue::as_u64);
                let published = m
                    .get(YamlValue::String("published".into()))
                    .and_then(|v| {
                        v.as_u64()
                            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                    })
                    .or(target);
                if let (Some(host), Some(guest)) = (published, target) {
                    insert_port(ports, host, guest, warnings);
                }
            }
            _ => {}
        }
    }
}

fn parse_port_string(text: &str, ports: &mut BTreeMap<u16, u16>, warnings: &mut Vec<String>) {
    let (addr_part, proto) = text.split_once('/').map_or((text, "tcp"), |(a, p)| (a, p));
    if !proto.eq_ignore_ascii_case("tcp") {
        warnings.push(format!(
            "Skipped non-TCP port mapping {text:?} (isolated mode publishes TCP on 127.0.0.1)."
        ));
        return;
    }
    let parts: Vec<&str> = addr_part.split(':').collect();
    let parsed = (|| -> Option<(u64, u64)> {
        match parts.as_slice() {
            [single] => single.parse::<u64>().ok().map(|p| (p, p)),
            [host, guest] => Some((host.parse::<u64>().ok()?, guest.parse::<u64>().ok()?)),
            [_bind_ip, host, guest] => {
                Some((host.parse::<u64>().ok()?, guest.parse::<u64>().ok()?))
            }
            _ => None,
        }
    })();
    if let Some((host, guest)) = parsed {
        insert_port(ports, host, guest, warnings);
    } else {
        warnings.push(format!("Skipped unsupported port syntax {text:?}."));
    }
}

fn insert_port(ports: &mut BTreeMap<u16, u16>, host: u64, guest: u64, warnings: &mut Vec<String>) {
    if let (Ok(h), Ok(g)) = (u16::try_from(host), u16::try_from(guest))
        && h != 0
        && g != 0
    {
        if let Some(prev) = ports.insert(h, g)
            && prev != g
        {
            warnings.push(format!(
                "Host port {h} mapped multiple times; kept {h}->{g} over {h}->{prev}."
            ));
        }
    } else {
        warnings.push(format!("Skipped out-of-range port mapping {host}:{guest}."));
    }
}

fn collect_compose_devices(
    service: &serde_yaml_ng::Mapping,
    devices: &mut Vec<DeviceConfig>,
    warnings: &mut Vec<String>,
) {
    let Some(YamlValue::Sequence(items)) = service.get(YamlValue::String("devices".into())) else {
        return;
    };
    for item in items {
        let Some(spec) = item.as_str() else {
            continue;
        };
        let host_path = spec.split(':').next().unwrap_or("");
        let mut probe = minimal_probe("probe", Some("alpine".into()), None);
        probe.devices = vec![DeviceConfig::from(host_path)];
        if probe.validate().is_ok() {
            let entry = DeviceConfig::from(host_path);
            if !devices
                .iter()
                .any(|existing| existing.path() == entry.path())
            {
                devices.push(entry);
            }
        } else {
            warnings.push(format!("Skipped invalid device entry {spec:?}."));
        }
    }
}

fn collect_compose_volumes(
    service: &serde_yaml_ng::Mapping,
    warnings: &mut Vec<String>,
    service_name: &str,
    mut sidecar_storage: Option<(&mut bool, &mut Option<PathBuf>)>,
) {
    let Some(YamlValue::Sequence(items)) = service.get(YamlValue::String("volumes".into())) else {
        return;
    };
    for item in items {
        let (src, target) = match item {
            YamlValue::String(spec) => {
                let mut parts = spec.split(':');
                let s = parts.next().unwrap_or("");
                let t = parts.next().unwrap_or("");
                (s, t)
            }
            YamlValue::Mapping(m) => (
                yaml_str(m, "source").unwrap_or(""),
                yaml_str(m, "target").unwrap_or(""),
            ),
            _ => continue,
        };
        if matches!(src, "." | "./") {
            continue;
        }
        if let Some((data_volume, data_path)) = sidecar_storage.as_mut()
            && !target.is_empty()
            && !src.starts_with("./")
            && !src.starts_with('/')
        {
            let target_path = PathBuf::from(target);
            if valid_data_path(&target_path) {
                **data_volume = true;
                **data_path = Some(target_path);
                continue;
            }
        }
        warnings.push(format!(
            "Compose volume {src:?}:{target:?} on service {service_name:?} was not auto-mounted; review projecthub.yaml if needed."
        ));
    }
}

fn extract_compose_command(
    service: &serde_yaml_ng::Mapping,
    key: &str,
    warnings: &mut Vec<String>,
    service_name: &str,
) -> Option<Vec<String>> {
    let val = service.get(YamlValue::String(key.to_owned()))?;
    match val {
        YamlValue::String(s) => match shell_words::split(s) {
            Ok(parts) => Some(parts),
            Err(err) => {
                warnings.push(format!(
                    "Could not split {key} on service {service_name:?}: {err}"
                ));
                None
            }
        },
        YamlValue::Sequence(items) => {
            let parts: Vec<String> = items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect();
            Some(parts)
        }
        _ => None,
    }
}

fn shell_join(words: &[String]) -> String {
    shell_words::join(words)
}

fn warn_unsupported_compose_keys(
    service: &serde_yaml_ng::Mapping,
    service_name: &str,
    warnings: &mut Vec<String>,
) {
    for key in [
        "privileged",
        "cap_add",
        "network_mode",
        "depends_on",
        "extra_hosts",
        "restart",
    ] {
        if service.contains_key(YamlValue::String(key.to_owned())) {
            warnings.push(format!(
                "Service {service_name:?} field '{key}' is not applied automatically."
            ));
        }
    }
}

fn jsonc_to_serde(value: jsonc_parser::JsonValue<'_>) -> JsonValue {
    match value {
        jsonc_parser::JsonValue::String(s) => JsonValue::String(s.into_owned()),
        jsonc_parser::JsonValue::Number(n) => {
            if let Ok(i) = n.parse::<i64>() {
                JsonValue::Number(i.into())
            } else if let Ok(u) = n.parse::<u64>() {
                JsonValue::Number(u.into())
            } else if let Some(num) = n.parse::<f64>().ok().and_then(serde_json::Number::from_f64) {
                JsonValue::Number(num)
            } else {
                JsonValue::String(n.to_owned())
            }
        }
        jsonc_parser::JsonValue::Boolean(b) => JsonValue::Bool(b),
        jsonc_parser::JsonValue::Null => JsonValue::Null,
        jsonc_parser::JsonValue::Array(items) => {
            JsonValue::Array(items.into_iter().map(jsonc_to_serde).collect())
        }
        jsonc_parser::JsonValue::Object(map) => JsonValue::Object(
            map.into_iter()
                .map(|(k, v)| (k.into_owned(), jsonc_to_serde(v)))
                .collect(),
        ),
    }
}

fn json_str_map(val: Option<&JsonValue>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(JsonValue::Object(map)) = val else {
        return out;
    };
    for (k, v) in map {
        if !is_valid_variable_name(k) {
            continue;
        }
        let s = match v {
            JsonValue::String(s) => s.clone(),
            JsonValue::Bool(b) => b.to_string(),
            JsonValue::Number(n) => n.to_string(),
            _ => continue,
        };
        if !s.contains('\0') {
            out.insert(k.clone(), s);
        }
    }
    out
}

fn json_command_to_shell(val: &JsonValue) -> Option<String> {
    match val {
        JsonValue::String(s) => (!s.trim().is_empty()).then(|| s.trim().to_owned()),
        JsonValue::Array(items) => {
            let parts: Vec<String> = items
                .iter()
                .filter_map(JsonValue::as_str)
                .map(str::to_owned)
                .collect();
            (!parts.is_empty()).then(|| shell_words::join(&parts))
        }
        _ => None,
    }
}

/// Write a converted `ProjectConfig` cleanly only if `projecthub.yaml` does not already exist.
pub(crate) fn check_import_target(workspace: &Path) -> Result<(), CoreError> {
    let target = workspace.join(CONFIG_FILE);
    if target.symlink_metadata().is_ok() {
        return Err(invalid(format!(
            "{} already exists at {}; remove or register it normally with phub init",
            CONFIG_FILE,
            target.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{IpcMode, NetworkMode};

    #[test]
    fn imports_compose_with_sidecars_ports_build_and_isolated_defaults() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("api")).unwrap();
        fs::write(dir.path().join("api/Containerfile"), "FROM alpine:latest\n").unwrap();
        fs::write(
            dir.path().join("compose.yaml"),
            r#"name: My Stack!
services:
  web:
    build:
      context: ./api
      dockerfile: Containerfile
      args:
        NODE_ENV: development
    volumes:
      - .:/app
    working_dir: /app
    ports:
      - '18080:8080'
    environment:
      - API_KEY=dev-secret
      - HOME=/bad
  db:
    image: docker.io/library/postgres:16-alpine
    environment:
      POSTGRES_PASSWORD: secret
    volumes:
      - pgdata:/var/lib/postgresql/data
    depends_on: [web]
"#,
        )
        .unwrap();

        let report = import_compose(dir.path(), None, None, None).unwrap();
        assert_eq!(report.source_kind, ImportSource::Compose);
        assert_eq!(report.primary_service.as_deref(), Some("web"));
        assert_eq!(report.config.name, "my-stack");
        assert_eq!(report.config.workspace.container_path, Path::new("/app"));
        assert_eq!(report.config.capabilities.network, NetworkMode::Isolated);
        assert_eq!(report.config.capabilities.ipc, IpcMode::Private);
        assert!(!report.config.capabilities.gpu && !report.config.capabilities.gui);
        assert_eq!(report.config.capabilities.ports.get(&18080), Some(&8080));
        assert_eq!(
            report.config.env.get("API_KEY").map(String::as_str),
            Some("dev-secret")
        );
        assert!(!report.config.env.contains_key("HOME"));
        let build = report.config.build.as_ref().unwrap();
        assert_eq!(build.context, Path::new("api"));
        assert_eq!(build.containerfile, Path::new("Containerfile"));
        assert_eq!(
            build.args.get("NODE_ENV").map(String::as_str),
            Some("development")
        );
        let db = report.config.services.get("db").unwrap();
        assert!(db.data_volume);
        assert_eq!(
            db.data_path.as_deref(),
            Some(Path::new("/var/lib/postgresql/data"))
        );
        assert!(report.warnings.iter().any(|w| w.contains("HOME")));
        assert!(report.warnings.iter().any(|w| w.contains("depends_on")));
    }

    #[test]
    fn imports_jsonc_devcontainer_and_delegates_compose_when_present() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(".devcontainer")).unwrap();
        fs::write(
            dir.path().join(".devcontainer/devcontainer.json"),
            "// JSONC comment allowed\n\
             {\n\
               \"name\": \"Node Dev!\",\n\
               \"image\": \"docker.io/library/node:22\",\n\
               \"workspaceFolder\": \"/workspaces/app\",\n\
               \"containerEnv\": {\"APP_ROOT\": \"${containerWorkspaceFolder}/src\"},\n\
               \"forwardPorts\": [3000],\n\
               \"postCreateCommand\": [\"npm\", \"ci\"],\n\
               \"postStartCommand\": \"npm run dev\",\n\
               \"features\": {\"ghcr.io/devcontainers/features/git:1\": {}},\n\
             }\n",
        )
        .unwrap();

        let report = import_devcontainer(dir.path(), None, None).unwrap();
        assert_eq!(report.source_kind, ImportSource::DevContainer);
        assert_eq!(report.config.name, "node-dev");
        assert_eq!(
            report.config.workspace.container_path,
            Path::new("/workspaces/app")
        );
        assert_eq!(
            report.config.env.get("APP_ROOT").map(String::as_str),
            Some("/workspaces/app/src")
        );
        assert_eq!(report.config.capabilities.ports.get(&3000), Some(&3000));
        assert_eq!(report.config.setup, vec!["npm ci".to_string()]);
        assert!(report.config.tasks.contains_key("post-start"));
        assert!(report.warnings.iter().any(|w| w.contains("features")));
    }

    #[test]
    fn imports_compose_env_file_and_sidecar_build_context() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret.env"), "LEAK=nope\n").unwrap();
        fs::create_dir_all(dir.path().join("worker")).unwrap();
        fs::write(
            dir.path().join("worker/Dockerfile"),
            "FROM docker.io/library/alpine:latest\n",
        )
        .unwrap();
        fs::write(
            dir.path().join(".env"),
            "# comment\nAPP_ENV=\"production\"\nOVERRIDE_ME=from-file\nHOME=/bad\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("compose.yaml"),
            format!(
                r#"services:
  app:
    image: docker.io/library/node:22
    env_file:
      - .env
      - path: missing-opt.env
        required: false
      - {}
    environment:
      OVERRIDE_ME: from-env
  worker:
    build:
      context: ./worker
      dockerfile: Dockerfile
"#,
                outside.path().join("secret.env").display()
            ),
        )
        .unwrap();

        let report = import_compose(dir.path(), None, None, Some("app")).unwrap();
        assert_eq!(
            report.config.env.get("APP_ENV").map(String::as_str),
            Some("production")
        );
        assert_eq!(
            report.config.env.get("OVERRIDE_ME").map(String::as_str),
            Some("from-env")
        );
        assert!(!report.config.env.contains_key("LEAK"));
        assert!(!report.config.env.contains_key("HOME"));
        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.contains("escapes workspace"))
        );

        let worker = report.config.services.get("worker").unwrap();
        assert!(worker.image.is_none());
        let build = worker.build.as_ref().unwrap();
        assert_eq!(build.context, Path::new("worker"));
        assert_eq!(build.containerfile, Path::new("Dockerfile"));
    }
}
