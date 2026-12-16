//! Image and package source definitions for project creation and registration.

use std::path::PathBuf;

use projecthub_core::{
    provisioning::{Base, Package},
    templates::TEMPLATES,
};

pub(super) const IMAGE_FILTERS: &[&str] = &["All", "Systems", "Templates", "Local", "Import"];
pub(super) const PACKAGE_FILTERS: &[&str] = &["All", "Selected", "Defaults", "Available"];

pub(super) enum Source {
    System(Base),
    Template {
        name: String,
        image: String,
        description: String,
    },
    Local(String),
    ImportCompose {
        label: String,
        path: PathBuf,
    },
    ImportDevContainer {
        label: String,
        path: PathBuf,
    },
    Custom,
}

pub(super) fn selectable_local_image(image: &str) -> bool {
    ![
        "localhost/phub-catalog:",
        "localhost/phub-build-",
        "localhost/phub-svc-",
        "localhost/phub-snapshot-",
        "localhost/phub-transfer-",
    ]
    .iter()
    .any(|prefix| image.starts_with(prefix))
}

impl Source {
    pub(super) fn display(&self) -> &str {
        match self {
            Self::System(base) => base.label(),
            Self::Template { name, .. }
            | Self::Local(name)
            | Self::ImportCompose { label: name, .. }
            | Self::ImportDevContainer { label: name, .. } => name,
            Self::Custom => "Custom OCI image",
        }
    }

    pub(super) fn group(&self) -> usize {
        match self {
            Self::System(_) => 1,
            Self::Template { .. } => 2,
            Self::Local(_) => 3,
            Self::ImportCompose { .. } | Self::ImportDevContainer { .. } => 4,
            Self::Custom => 0,
        }
    }

    pub(super) fn reference(&self) -> Option<&str> {
        match self {
            Self::System(base) => base.image(),
            Self::Template { image, .. } | Self::Local(image) => Some(image),
            Self::ImportCompose { path, .. } | Self::ImportDevContainer { path, .. } => {
                path.to_str()
            }
            Self::Custom => None,
        }
    }

    pub(super) fn asks_for_image(&self) -> bool {
        matches!(self, Self::Custom) || matches!(self, Self::System(base) if base.image().is_none())
    }

    pub(super) fn description(&self) -> &str {
        match self {
            Self::System(base) => base
                .unavailable_reason()
                .unwrap_or_else(|| base.description()),
            Self::Template { description, .. } => description,
            Self::Local(_) => "Use an OCI image already in the local Podman store.",
            Self::ImportCompose { .. } => {
                "Import services, build/image, ports and env from this Compose file."
            }
            Self::ImportDevContainer { .. } => {
                "Import image, build, ports, env and lifecycle commands from devcontainer.json."
            }
            Self::Custom => "Enter the full OCI image reference, including its tag.",
        }
    }

    pub(super) fn base(&self) -> Option<Base> {
        match self {
            Self::System(base) => Some(*base),
            _ => None,
        }
    }

    pub(super) fn software_base(&self) -> Option<Base> {
        match self {
            Self::Template { image, .. } | Self::Local(image) => Base::for_image(image),
            _ => self.base(),
        }
    }

    pub(super) fn includes(&self, package: Package) -> bool {
        Package::DEVELOPMENT_DEFAULTS.contains(&package)
            && match self {
                Self::System(base) => base.image().is_some(),
                Self::Template { name, image, .. } => {
                    Base::for_image(image).is_some()
                        && TEMPLATES.iter().any(|template| template.name == name)
                }
                _ => false,
            }
    }
}
