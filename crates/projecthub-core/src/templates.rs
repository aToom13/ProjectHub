//! Built-in and user-defined project templates.

use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

use crate::{
    config::{Access, ProjectConfig, validate_name},
    error::{CoreError, invalid, io_error},
};

pub(crate) const PYTHON_SETUP: &str = "apt-get update && apt-get install -y --no-install-recommends python3 python3-pip python3-venv python3-tk libgl1 libegl1";

/// Defaults for a built-in template.
#[derive(Debug)]
pub struct Template {
    /// Command-line template identifier.
    pub name: &'static str,
    /// Fully qualified image reference.
    pub image: &'static str,
    /// Short purpose shown in the catalog.
    pub description: &'static str,
    /// Default host integration and isolation preset for this template.
    pub access: Access,
    env: &'static [(&'static str, &'static str)],
    setup: &'static [&'static str],
}

/// Templates installed with ProjectHub.
pub const TEMPLATES: &[Template] = &[
    Template {
        name: "ubuntu",
        image: "docker.io/library/ubuntu:24.04",
        description: "Ubuntu development",
        access: Access::Isolated,
        env: &[],
        setup: &[],
    },
    Template {
        name: "arch",
        image: "docker.io/library/archlinux:latest",
        description: "Arch Linux development",
        access: Access::Isolated,
        env: &[],
        setup: &[],
    },
    Template {
        name: "python",
        image: "docker.io/library/ubuntu:24.04",
        description: "Python, Tk and OpenGL",
        access: Access::Isolated,
        env: &[("PYTHONUNBUFFERED", "1")],
        setup: &[PYTHON_SETUP],
    },
    Template {
        name: "ros2-jazzy",
        image: "docker.io/osrf/ros:jazzy-desktop-full",
        description: "Ubuntu 24.04 with ROS 2 Jazzy, RViz and Gazebo (host network & GUI)",
        access: Access::Host,
        env: &[("ROS_DOMAIN_ID", "0")],
        setup: &[],
    },
    Template {
        name: "ros2-humble",
        image: "docker.io/osrf/ros:humble-desktop-full",
        description: "Ubuntu 22.04 with ROS 2 Humble, RViz and Gazebo (host network & GUI)",
        access: Access::Host,
        env: &[("ROS_DOMAIN_ID", "0")],
        setup: &[],
    },
    Template {
        name: "ros-noetic",
        image: "docker.io/library/ros:noetic-ros-base-focal",
        description: "ROS 1 Noetic Base · Ubuntu 20.04 · end of life",
        access: Access::Isolated,
        env: &[],
        setup: &[],
    },
    Template {
        name: "ros-noetic-full",
        image: "docker.io/osrf/ros:noetic-desktop-full-focal",
        description: "ROS 1 Noetic Desktop Full · x86-64 · end of life",
        access: Access::Isolated,
        env: &[],
        setup: &[],
    },
    Template {
        name: "node",
        image: "docker.io/library/node:22-bookworm-slim",
        description: "Node.js and web development",
        access: Access::Isolated,
        env: &[],
        setup: &[],
    },
];

/// Build a validated configuration from a template and optional image override.
pub fn configure(
    name: &str,
    template: Option<&str>,
    image: Option<&str>,
) -> Result<ProjectConfig, CoreError> {
    let selected = if template.is_none() && image.is_some() {
        None
    } else {
        let name = template.unwrap_or("ubuntu");
        Some(
            TEMPLATES
                .iter()
                .find(|entry| entry.name == name)
                .ok_or_else(|| invalid(format!("Unknown template {name:?}; see phub templates")))?,
        )
    };
    let config = ProjectConfig {
        version: 1,
        name: name.into(),
        template: selected.map(|entry| entry.name.into()),
        image: image
            .or_else(|| selected.map(|entry| entry.image))
            .map(str::to_owned),
        build: None,
        workspace: Default::default(),
        capabilities: selected.map_or_else(Default::default, |entry| entry.access.capabilities()),
        devices: Vec::new(),
        env: selected
            .into_iter()
            .flat_map(|entry| entry.env)
            .map(|&(key, value)| (key.into(), value.into()))
            .collect(),
        setup: selected
            .filter(|entry| image.is_none_or(|image| image == entry.image))
            .into_iter()
            .flat_map(|entry| entry.setup)
            .map(|&command| command.into())
            .collect(),
        provision: None,
        services: Default::default(),
        tasks: Default::default(),
    };
    config.validate()?;
    Ok(config)
}

/// Discoverable built-in or user-defined project template.
#[derive(Debug)]
pub struct TemplateSummary {
    /// Identifier passed to `phub create --template`.
    pub name: String,
    /// OCI image or Containerfile used by the template.
    pub source: String,
    /// Template purpose or source file path.
    pub description: String,
    /// Validation error for a template that could not be read.
    pub error: Option<String>,
}

pub(crate) fn config_home(home: &Path) -> PathBuf {
    env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(|| home.join(".config"))
}

pub(crate) fn configure_project(
    home: &Path,
    name: &str,
    template: Option<&str>,
    image: Option<&str>,
) -> Result<ProjectConfig, CoreError> {
    if let Some(template) = template
        && !TEMPLATES.iter().any(|entry| entry.name == template)
    {
        validate_name(template)?;
        let path = config_home(home)
            .join("projecthub/templates")
            .join(format!("{template}.yaml"));
        return read_template(&path, template, name, image);
    }
    configure(name, template, image)
}

pub(crate) fn catalog(home: &Path) -> Result<Vec<TemplateSummary>, CoreError> {
    catalog_from(&config_home(home).join("projecthub/templates"))
}

fn catalog_from(directory: &Path) -> Result<Vec<TemplateSummary>, CoreError> {
    let mut catalog: Vec<_> = TEMPLATES
        .iter()
        .map(|entry| TemplateSummary {
            name: entry.name.into(),
            source: entry.image.into(),
            description: entry.description.into(),
            error: None,
        })
        .collect();
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(catalog),
        Err(err) => return Err(io_error("Read template directory", directory, err)),
    };
    let mut local = Vec::new();
    for entry in entries {
        let path = entry
            .map_err(|err| io_error("Read template directory entry", directory, err))?
            .path();
        if path.extension().is_none_or(|ext| ext != "yaml") {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|name| name.to_str()) else {
            continue;
        };
        if validate_name(name).is_err() || TEMPLATES.iter().any(|entry| entry.name == name) {
            continue;
        }
        let (source, error) = match read_template(&path, name, name, None) {
            Ok(config) => (
                config
                    .image
                    .or_else(|| {
                        config
                            .build
                            .map(|build| build.containerfile.display().to_string())
                    })
                    .unwrap_or_default(),
                None,
            ),
            Err(err) => ("invalid".into(), Some(err.to_string())),
        };
        local.push(TemplateSummary {
            name: name.into(),
            source,
            description: path.display().to_string(),
            error,
        });
    }
    local.sort_by(|left, right| left.name.cmp(&right.name));
    catalog.extend(local);
    Ok(catalog)
}

fn read_template(
    path: &Path,
    template: &str,
    name: &str,
    image: Option<&str>,
) -> Result<ProjectConfig, CoreError> {
    let text = fs::read_to_string(path).map_err(|err| {
        if err.kind() == io::ErrorKind::NotFound {
            invalid(format!("Unknown template {template:?}; see phub templates"))
        } else {
            io_error("Read template", path, err)
        }
    })?;
    let yaml_error = |source| CoreError::Yaml {
        path: path.to_owned(),
        source,
    };
    let mut yaml: serde_yaml_ng::Mapping = serde_yaml_ng::from_str(&text).map_err(yaml_error)?;
    yaml.entry("version".into()).or_insert(1.into());
    yaml.insert("name".into(), name.into());
    yaml.insert("template".into(), template.into());
    let mut config: ProjectConfig = serde_yaml_ng::from_value(yaml.into()).map_err(yaml_error)?;
    config.validate()?;
    if let Some(image) = image
        && config.image.as_deref() != Some(image)
    {
        config.image = Some(image.to_owned());
        config.build = None;
        config.setup.clear();
        config.provision = None;
        config.validate()?;
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_templates_merge_defaults_and_report_invalid_entries_individually() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("robotics.yaml");
        fs::write(
            &path,
            "image: ubuntu\nname: ignored\nenv: { MODE: dev }\nsetup: [install]\n",
        )
        .unwrap();
        fs::write(dir.path().join("invalid.yaml"), "image: [").unwrap();
        let catalog = catalog_from(dir.path()).unwrap();
        assert!(
            catalog
                .iter()
                .any(|item| item.name == "ubuntu" && item.error.is_none())
        );
        assert!(catalog.iter().any(|item| item.name == "robotics"
            && item.source == "ubuntu"
            && item.error.is_none()));
        assert!(
            catalog
                .iter()
                .any(|item| item.name == "invalid" && item.error.is_some())
        );
        let custom = read_template(&path, "robotics", "sample", Some("alpine")).unwrap();
        assert_eq!(
            (
                custom.version,
                custom.name.as_str(),
                custom.template.as_deref(),
                custom.image.as_deref()
            ),
            (1, "sample", Some("robotics"), Some("alpine"))
        );
        assert!(custom.setup.is_empty());
        assert_eq!(custom.env["MODE"], "dev");
        assert!(configure_project(dir.path(), "sample", Some("../robotics"), None).is_err());
    }

    #[test]
    fn custom_images_preserve_template_env_without_running_distro_setup() {
        let python = configure("sample", Some("python"), None).unwrap();
        assert_eq!(python.setup, [PYTHON_SETUP]);
        let custom = configure(
            "sample",
            Some("python"),
            Some("docker.io/library/python:3.12-alpine"),
        )
        .unwrap();
        assert_eq!(
            custom.env.get("PYTHONUNBUFFERED").map(String::as_str),
            Some("1")
        );
        assert!(custom.setup.is_empty());
    }

    #[test]
    fn ros2_templates_default_to_host_access_and_gui_gpu() {
        for name in ["ros2-jazzy", "ros2-humble"] {
            let cfg = configure("robot", Some(name), None).unwrap();
            assert_eq!(cfg.capabilities.preset_label(), "host", "{name}");
            assert!(cfg.capabilities.gui && cfg.capabilities.gpu && cfg.capabilities.audio);
            assert_eq!(cfg.env.get("ROS_DOMAIN_ID").map(String::as_str), Some("0"));
        }
        let ubuntu = configure("plain", Some("ubuntu"), None).unwrap();
        assert_eq!(ubuntu.capabilities.preset_label(), "isolated");
    }
}
