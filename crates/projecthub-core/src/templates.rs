//! Built-in project template catalog.

use crate::{
    config::ProjectConfig,
    error::{CoreError, invalid},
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
    env: &'static [(&'static str, &'static str)],
    setup: &'static [&'static str],
}

/// Templates installed with ProjectHub.
pub const TEMPLATES: &[Template] = &[
    Template {
        name: "ubuntu",
        image: "docker.io/library/ubuntu:24.04",
        description: "Ubuntu development",
        env: &[],
        setup: &[],
    },
    Template {
        name: "arch",
        image: "docker.io/library/archlinux:latest",
        description: "Arch Linux development",
        env: &[],
        setup: &[],
    },
    Template {
        name: "python",
        image: "docker.io/library/ubuntu:24.04",
        description: "Python, Tk and OpenGL",
        env: &[("PYTHONUNBUFFERED", "1")],
        setup: &[PYTHON_SETUP],
    },
    Template {
        name: "ros2-jazzy",
        image: "docker.io/osrf/ros:jazzy-desktop-full",
        description: "ROS 2, RViz and Gazebo",
        env: &[("ROS_DOMAIN_ID", "0")],
        setup: &[],
    },
    Template {
        name: "node",
        image: "docker.io/library/node:22-bookworm",
        description: "Node.js and web development",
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
            .unwrap_or_default()
            .into(),
        workspace: Default::default(),
        capabilities: Default::default(),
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
    };
    config.validate()?;
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
