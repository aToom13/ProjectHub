//! Base images and approved packages for declarative first-start provisioning.

use std::{collections::BTreeSet, env::consts::ARCH, path::Path};

use serde::{Deserialize, Serialize};

use crate::{
    config::ProjectConfig,
    error::{CoreError, invalid},
    templates::{TEMPLATES, configure_project},
};

const APT: &str = "apt-get -o APT::Status-Fd=2 -o Acquire::Retries=1 -o Acquire::http::Timeout=15 -o Acquire::https::Timeout=15 -o Acquire::Languages=none";
const CURL: &str = "timeout 180s curl -fLSs --retry 1 --connect-timeout 10 --speed-limit 1024 --speed-time 15 --proto '=https' --proto-redir '=https'";

pub(crate) fn python_setup() -> String {
    format!(
        "export DEBIAN_FRONTEND=noninteractive; {APT} update && {APT} install -y --no-install-recommends python3 python3-pip python3-venv python3-tk libgl1 libegl1"
    )
}

/// A supported Linux base for a new project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Base {
    /// Ubuntu 24.04 LTS (Noble).
    #[serde(rename = "ubuntu-24.04")]
    Ubuntu2404,
    /// Ubuntu 22.04 LTS (Jammy).
    #[serde(rename = "ubuntu-22.04")]
    Ubuntu2204,
    /// Arch Linux, rolling release.
    Arch,
    /// Fedora 41.
    #[serde(rename = "fedora-41")]
    Fedora41,
    /// Debian 13 (Trixie).
    #[serde(rename = "debian-13")]
    Debian13,
    /// Debian 12 (Bookworm).
    #[serde(rename = "debian-12")]
    Debian12,
    /// Alpine Linux 3.23.
    #[serde(rename = "alpine-3.23")]
    Alpine323,
    /// Alpine Linux 3.22.
    #[serde(rename = "alpine-3.22")]
    Alpine322,
    /// User-supplied Raspberry Pi OS image.
    RaspberryPiOs,
}

impl Base {
    /// Bases in the order shown in the project form.
    pub const ALL: &'static [Self] = &[
        Self::Ubuntu2404,
        Self::Ubuntu2204,
        Self::Arch,
        Self::Fedora41,
        Self::Debian13,
        Self::Debian12,
        Self::Alpine323,
        Self::Alpine322,
        Self::RaspberryPiOs,
    ];

    /// Base name shown in the project form.
    pub fn label(self) -> &'static str {
        match self {
            Self::Ubuntu2404 => "Ubuntu 24.04 LTS",
            Self::Ubuntu2204 => "Ubuntu 22.04 LTS",
            Self::Arch => "Arch Linux",
            Self::Fedora41 => "Fedora 41",
            Self::Debian13 => "Debian 13",
            Self::Debian12 => "Debian 12",
            Self::Alpine323 => "Alpine Linux 3.23",
            Self::Alpine322 => "Alpine Linux 3.22",
            Self::RaspberryPiOs => "Raspberry Pi OS",
        }
    }

    /// Short description of the image or the required OCI reference.
    pub fn description(self) -> &'static str {
        match self {
            Self::Ubuntu2404 => "Noble · Ubuntu APT repositories",
            Self::Ubuntu2204 => "Jammy · Ubuntu APT repositories",
            Self::Arch => "Rolling release · official x86-64 image",
            Self::Fedora41 => "Fedora 41 · DNF repositories",
            Self::Debian13 => "Trixie · Debian APT repositories",
            Self::Debian12 => "Bookworm · Debian APT repositories",
            Self::Alpine323 | Self::Alpine322 => "Lightweight musl Linux · Alpine APK repositories",
            Self::RaspberryPiOs => {
                "Supply a trusted Raspberry Pi OS OCI image matching your ARM host"
            }
        }
    }

    /// Stock OCI reference, if supplied by the catalog.
    pub fn image(self) -> Option<&'static str> {
        Some(match self {
            Self::Ubuntu2404 => "docker.io/library/ubuntu:24.04",
            Self::Ubuntu2204 => "docker.io/library/ubuntu:22.04",
            Self::Arch => "docker.io/library/archlinux:latest",
            Self::Fedora41 => "docker.io/library/fedora:41",
            Self::Debian13 => "docker.io/library/debian:13",
            Self::Debian12 => "docker.io/library/debian:12",
            Self::Alpine323 => "docker.io/library/alpine:3.23",
            Self::Alpine322 => "docker.io/library/alpine:3.22",
            Self::RaspberryPiOs => return None,
        })
    }

    /// Recognize a stock OCI reference, including one supplied by an existing template.
    pub fn for_image(image: &str) -> Option<Self> {
        match image {
            "docker.io/library/node:22-bookworm-slim" | "docker.io/library/node:22-bookworm" => {
                Some(Self::Debian12)
            }
            "docker.io/osrf/ros:jazzy-desktop-full" => Some(Self::Ubuntu2404),
            "docker.io/osrf/ros:humble-desktop-full" => Some(Self::Ubuntu2204),
            _ => Self::ALL
                .iter()
                .copied()
                .find(|base| base.image() == Some(image)),
        }
    }

    /// Explain why the image cannot run natively on the current host.
    pub fn unavailable_reason(self) -> Option<&'static str> {
        self.architecture_reason(ARCH)
    }

    fn architecture_reason(self, arch: &str) -> Option<&'static str> {
        match self {
            Self::Arch if arch != "x86_64" => Some("The official Arch Linux image requires x86-64"),
            Self::RaspberryPiOs if !matches!(arch, "arm" | "aarch64") => {
                Some("Raspberry Pi OS requires an ARM host and a matching OCI image")
            }
            _ => None,
        }
    }

    fn alpine(self) -> bool {
        matches!(self, Self::Alpine323 | Self::Alpine322)
    }
}

/// One package or package group approved for container-root provisioning.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum Package {
    /// Git version control.
    Git,
    /// curl HTTP client.
    Curl,
    /// wget HTTP client.
    Wget,
    /// ripgrep text search.
    Ripgrep,
    /// fd file search.
    Fd,
    /// jq JSON processing.
    Jq,
    /// Vim text editor.
    Vim,
    /// Neovim text editor.
    Neovim,
    /// Nano text editor.
    Nano,
    /// Bash shell.
    Bash,
    /// Fish shell.
    Fish,
    /// GCC, Make and native build headers.
    BuildTools,
    /// CMake and Ninja.
    Cmake,
    /// Clang and LLVM tools.
    Clang,
    /// pkg-config.
    PkgConfig,
    /// Unzip and zip.
    Zip,
    /// OpenSSH client tools.
    SshClient,
    /// OpenJDK.
    Jdk,
    /// Go.
    Go,
    /// Rust and Cargo.
    Rust,
    /// Distribution default Python with pip.
    Python,
    /// Python 3.10 with pip.
    #[serde(rename = "python-3.10")]
    Python310,
    /// Python 3.11 with pip.
    #[serde(rename = "python-3.11")]
    Python311,
    /// Python 3.12 with pip.
    #[serde(rename = "python-3.12")]
    Python312,
    /// Python 3.13 with pip.
    #[serde(rename = "python-3.13")]
    Python313,
    /// Distribution default Node.js with npm.
    Node,
    /// Node.js 22 with npm.
    #[serde(rename = "node-22")]
    Node22,
    /// Node.js 24 with npm.
    #[serde(rename = "node-24")]
    Node24,
    /// ROS 2 Humble command-line and core libraries.
    RosHumbleBase,
    /// ROS 2 Humble desktop tools and RViz.
    RosHumbleDesktop,
    /// ROS 2 Humble desktop and simulation packages.
    RosHumbleFull,
    /// ROS 2 Jazzy command-line and core libraries.
    RosJazzyBase,
    /// ROS 2 Jazzy desktop tools and RViz.
    RosJazzyDesktop,
    /// ROS 2 Jazzy desktop and simulation packages.
    RosJazzyFull,
    /// ROS 2 Kilted command-line and core libraries.
    RosKiltedBase,
    /// ROS 2 Kilted desktop tools and RViz.
    RosKiltedDesktop,
    /// ROS 2 Kilted desktop and simulation packages.
    RosKiltedFull,
}

impl Package {
    /// Development tools included when generating a supported stock configuration.
    pub const DEVELOPMENT_DEFAULTS: &'static [Self] = &[
        Self::Git,
        Self::Curl,
        Self::Wget,
        Self::Ripgrep,
        Self::Jq,
        Self::Nano,
        Self::Zip,
    ];

    /// Ordered application catalog.
    pub const ALL: &'static [Self] = &[
        Self::Git,
        Self::Curl,
        Self::Wget,
        Self::Ripgrep,
        Self::Fd,
        Self::Jq,
        Self::Vim,
        Self::Neovim,
        Self::Nano,
        Self::Bash,
        Self::Fish,
        Self::BuildTools,
        Self::Cmake,
        Self::Clang,
        Self::PkgConfig,
        Self::Zip,
        Self::SshClient,
        Self::Jdk,
        Self::Go,
        Self::Rust,
        Self::Python,
        Self::Python310,
        Self::Python311,
        Self::Python312,
        Self::Python313,
        Self::Node,
        Self::Node22,
        Self::Node24,
        Self::RosHumbleBase,
        Self::RosHumbleDesktop,
        Self::RosHumbleFull,
        Self::RosJazzyBase,
        Self::RosJazzyDesktop,
        Self::RosJazzyFull,
        Self::RosKiltedBase,
        Self::RosKiltedDesktop,
        Self::RosKiltedFull,
    ];

    /// Name shown in the package picker.
    pub fn label(self) -> &'static str {
        match self {
            Self::Git => "Git",
            Self::Curl => "curl",
            Self::Wget => "wget",
            Self::Ripgrep => "ripgrep",
            Self::Fd => "fd",
            Self::Jq => "jq",
            Self::Vim => "Vim",
            Self::Neovim => "Neovim",
            Self::Nano => "Nano",
            Self::Bash => "Bash",
            Self::Fish => "Fish",
            Self::BuildTools => "Build tools",
            Self::Cmake => "CMake and Ninja",
            Self::Clang => "Clang and LLVM",
            Self::PkgConfig => "pkg-config",
            Self::Zip => "Zip and unzip",
            Self::SshClient => "OpenSSH client",
            Self::Jdk => "OpenJDK",
            Self::Go => "Go",
            Self::Rust => "Rust and Cargo",
            Self::Python => "Python (OS default)",
            Self::Python310 => "Python 3.10",
            Self::Python311 => "Python 3.11",
            Self::Python312 => "Python 3.12",
            Self::Python313 => "Python 3.13",
            Self::Node => "Node.js (OS default)",
            Self::Node22 => "Node.js 22",
            Self::Node24 => "Node.js 24",
            Self::RosHumbleBase => "ROS 2 Humble Base",
            Self::RosHumbleDesktop => "ROS 2 Humble Desktop",
            Self::RosHumbleFull => "ROS 2 Humble Desktop Full",
            Self::RosJazzyBase => "ROS 2 Jazzy Base",
            Self::RosJazzyDesktop => "ROS 2 Jazzy Desktop",
            Self::RosJazzyFull => "ROS 2 Jazzy Desktop Full",
            Self::RosKiltedBase => "ROS 2 Kilted Base",
            Self::RosKiltedDesktop => "ROS 2 Kilted Desktop",
            Self::RosKiltedFull => "ROS 2 Kilted Desktop Full",
        }
    }

    /// Purpose of the package or suite.
    pub fn description(self) -> &'static str {
        match self {
            Self::Git => "Version control",
            Self::Curl | Self::Wget => "HTTP client",
            Self::Ripgrep => "Recursive text search",
            Self::Fd => "File name search (fdfind on Debian and Ubuntu)",
            Self::Jq => "Filter and transform JSON",
            Self::Vim | Self::Neovim | Self::Nano => "Terminal text editor",
            Self::Bash | Self::Fish => "Interactive shell",
            Self::BuildTools => "C and C++ compilers, Make and development headers",
            Self::Cmake => "Build configuration and execution",
            Self::Clang => "C and C++ compiler and LLVM tools",
            Self::PkgConfig => "Find installed compiler and linker flags",
            Self::Zip => "Compress and extract ZIP archives",
            Self::SshClient => "ssh, scp, and sftp",
            Self::Jdk => "Java compiler and runtime",
            Self::Go => "Go compiler and tools",
            Self::Rust => "Rust compiler and package manager",
            Self::Python
            | Self::Python310
            | Self::Python311
            | Self::Python312
            | Self::Python313 => "Interpreter, pip and virtual environments",
            Self::Node | Self::Node22 | Self::Node24 => "JavaScript runtime and npm",
            Self::RosHumbleBase | Self::RosJazzyBase | Self::RosKiltedBase => {
                "Core libraries and command-line tools"
            }
            Self::RosHumbleDesktop | Self::RosJazzyDesktop | Self::RosKiltedDesktop => {
                "Core tools, RViz, and demos"
            }
            Self::RosHumbleFull | Self::RosJazzyFull | Self::RosKiltedFull => {
                "Desktop tools and simulation packages"
            }
        }
    }

    /// Explain incompatible bases, architectures or selections.
    pub fn unavailable_reason(self, base: Option<Base>, selected: &[Self]) -> Option<String> {
        let Some(base) = base else {
            return Some("Choose a supported OS base to use the application catalog".into());
        };
        base.unavailable_reason()
            .map(str::to_owned)
            .or_else(|| self.selection_reason(base, selected))
            .or_else(|| self.architecture_reason(base, ARCH))
    }

    fn selection_reason(self, base: Base, selected: &[Self]) -> Option<String> {
        if let Some(ros) = self.ros() {
            if ros.base != base {
                return Some(format!("{} requires {}", self.label(), ros.base.label()));
            }
        } else if self.repo_packages(base).is_none() && !self.uses_node_archive(base) {
            return Some(format!(
                "{} is unavailable on {}",
                self.label(),
                base.label()
            ));
        }
        let group = self.group()?;
        selected
            .iter()
            .find(|&&other| self != other && other.group() == Some(group))
            .map(|other| format!("Deselect {} to use {}", other.label(), self.label()))
    }

    fn architecture_reason(self, base: Base, arch: &str) -> Option<String> {
        if !matches!(arch, "x86_64" | "aarch64")
            && (self.ros().is_some() || self.uses_node_archive(base))
        {
            return Some(format!(
                "{} on {} requires x86-64 or ARM64",
                self.label(),
                base.label()
            ));
        }
        None
    }

    fn group(self) -> Option<&'static str> {
        match self {
            Self::Python
            | Self::Python310
            | Self::Python311
            | Self::Python312
            | Self::Python313 => Some("Python"),
            Self::Node | Self::Node22 | Self::Node24 => Some("Node.js"),
            _ if self.ros().is_some() => Some("ROS 2"),
            _ => None,
        }
    }

    fn repo_packages(self, base: Base) -> Option<&'static str> {
        use Base::*;
        let arch = base == Arch;
        let fedora = base == Fedora41;
        let alpine = base.alpine();
        Some(match self {
            Self::Git => "git",
            Self::Curl => "curl ca-certificates",
            Self::Wget => "wget ca-certificates",
            Self::Ripgrep => "ripgrep",
            Self::Fd if arch || alpine => "fd",
            Self::Fd => "fd-find",
            Self::Jq => "jq",
            Self::Vim if fedora => "vim-enhanced",
            Self::Vim => "vim",
            Self::Neovim => "neovim",
            Self::Nano => "nano",
            Self::Bash => "bash",
            Self::Fish => "fish",
            Self::BuildTools if arch => "base-devel",
            Self::BuildTools if fedora => "gcc gcc-c++ make",
            Self::BuildTools if alpine => "build-base",
            Self::BuildTools => "build-essential",
            Self::Cmake if arch || alpine => "cmake ninja",
            Self::Cmake => "cmake ninja-build",
            Self::Clang => "clang llvm",
            Self::PkgConfig if arch || alpine => "pkgconf",
            Self::PkgConfig if fedora => "pkgconf-pkg-config",
            Self::PkgConfig => "pkg-config",
            Self::Zip => "zip unzip",
            Self::SshClient if arch => "openssh",
            Self::SshClient if fedora => "openssh-clients",
            Self::SshClient => "openssh-client",
            Self::Jdk if arch => "jdk-openjdk",
            Self::Jdk if fedora => "java-21-openjdk-devel",
            Self::Jdk if alpine => "openjdk21",
            Self::Jdk => "default-jdk",
            Self::Go if arch || alpine => "go",
            Self::Go if fedora => "golang",
            Self::Go => "golang-go",
            Self::Rust if arch => "rust",
            Self::Rust if fedora || alpine => "rust cargo",
            Self::Rust => "rustc cargo",
            Self::Python if arch => "python python-pip",
            Self::Python if fedora => "python3 python3-pip",
            Self::Python | Self::Python312 if alpine => "python3 py3-pip",
            Self::Python => "python3 python3-pip python3-venv",
            Self::Python310 if base == Ubuntu2204 => "python3.10 python3-pip python3.10-venv",
            Self::Python311 if base == Debian12 => "python3.11 python3-pip python3.11-venv",
            Self::Python312 if base == Ubuntu2404 => "python3.12 python3-pip python3.12-venv",
            Self::Python313 if base == Debian13 || fedora => "python3.13 python3-pip",
            Self::Node | Self::Node22 if base == Alpine322 => "nodejs npm",
            Self::Node | Self::Node24 if base == Alpine323 => "nodejs npm",
            Self::Node => "nodejs npm",
            Self::Node22 if arch => "nodejs-lts-jod npm",
            Self::Node24 if arch => "nodejs-lts-krypton npm",
            _ => return None,
        })
    }

    fn uses_node_archive(self, base: Base) -> bool {
        matches!(self, Self::Node22 | Self::Node24)
            && matches!(
                base,
                Base::Ubuntu2404 | Base::Ubuntu2204 | Base::Debian13 | Base::Debian12
            )
    }

    fn node_archive(self, base: Base) -> Option<(&'static str, &'static str, &'static str)> {
        if !self.uses_node_archive(base) {
            return None;
        }
        // Published in nodejs.org/dist/{version}/SHASUMS256.txt.
        Some(match (self, ARCH) {
            (Self::Node22, "x86_64") => (
                "v22.24.0",
                "x64",
                "d97f6cf3dcda8aac8401ffc168b0e6b6debb387a10816752e40e4bc88de33fa2",
            ),
            (Self::Node22, "aarch64") => (
                "v22.24.0",
                "arm64",
                "2c80687029b236cb3db838be270e061391b6cee0bf32ac9aa303a3f15c405152",
            ),
            (Self::Node24, "x86_64") => (
                "v24.24.0",
                "x64",
                "e18f625c59096773a08eabc889e41a9b44a265478ca3ad36441b66f8216dde17",
            ),
            (Self::Node24, "aarch64") => (
                "v24.24.0",
                "arm64",
                "1d72b6c0f94bed300f455af7a57c373b1b899cf6768c51176b336a200db5de31",
            ),
            _ => return None,
        })
    }

    fn ros(self) -> Option<Ros> {
        let (release, base) = match self {
            Self::RosHumbleBase | Self::RosHumbleDesktop | Self::RosHumbleFull => {
                ("humble", Base::Ubuntu2204)
            }
            Self::RosJazzyBase | Self::RosJazzyDesktop | Self::RosJazzyFull => {
                ("jazzy", Base::Ubuntu2404)
            }
            Self::RosKiltedBase | Self::RosKiltedDesktop | Self::RosKiltedFull => {
                ("kilted", Base::Ubuntu2404)
            }
            _ => return None,
        };
        let flavor = match self {
            Self::RosHumbleBase | Self::RosJazzyBase | Self::RosKiltedBase => "ros-base",
            Self::RosHumbleDesktop | Self::RosJazzyDesktop | Self::RosKiltedDesktop => "desktop",
            _ => "desktop-full",
        };
        Some(Ros {
            release,
            base,
            flavor,
        })
    }
}

struct Ros {
    release: &'static str,
    base: Base,
    flavor: &'static str,
}

impl Ros {
    fn apt_source(&self) -> (&'static str, &'static str) {
        // Checksums published with the ros-infrastructure/ros-apt-source 1.3.0 release.
        if self.base == Base::Ubuntu2204 {
            (
                "jammy",
                "110b9a462d55252decb8b7c816f61c2ba0d9890ce5fb93ac504e97cae5860d76",
            )
        } else {
            (
                "noble",
                "f31d84adf5054c7d60ded0e82c0f776a77ea33af53d08f40b9ad7c94cca55296",
            )
        }
    }
}

/// OS and application choices used to create a project or register a folder.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Provisioning<'a> {
    /// Selected OS, if separate from a template or custom OCI reference.
    pub base: Option<Base>,
    /// Approved applications to install.
    pub packages: &'a [Package],
    /// Defaults to omit when generating the package list.
    pub excluded_defaults: &'a [Package],
}

impl Provisioning<'_> {
    pub(crate) fn is_empty(&self) -> bool {
        self.base.is_none() && self.packages.is_empty() && self.excluded_defaults.is_empty()
    }
}

/// Persisted catalog provisioning for a supported base.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProvisionConfig {
    /// Operating system expected for these packages.
    pub base: Base,
    /// Applications installed automatically by the container's package manager.
    pub packages: Vec<Package>,
}

impl ProvisionConfig {
    pub(crate) fn validate(&self, image: Option<&str>) -> Result<(), CoreError> {
        if self.base == Base::RaspberryPiOs && image.is_none() {
            return Err(invalid(
                "Specify a Raspberry Pi OS OCI image that matches the target ARM host",
            ));
        }
        if image.is_none()
            || (self.base != Base::RaspberryPiOs
                && image.and_then(Base::for_image) != Some(self.base))
        {
            return Err(invalid(format!(
                "Provisioning for {} requires its catalog image",
                self.base.label()
            )));
        }
        for &package in &self.packages {
            if let Some(reason) = package.selection_reason(self.base, &self.packages) {
                return Err(invalid(reason));
            }
        }
        Ok(())
    }

    pub(crate) fn ros_release(&self) -> Option<&'static str> {
        self.packages
            .iter()
            .find_map(|package| package.ros().map(|ros| ros.release))
    }

    pub(crate) fn image_command(&self) -> Option<String> {
        self.install_command(true)
    }

    pub(crate) fn command(&self) -> Option<String> {
        self.install_command(false)
    }

    fn install_command(&self, image: bool) -> Option<String> {
        if self.packages.is_empty() {
            return None;
        }
        let mut packages = self
            .packages
            .iter()
            .filter_map(|package| package.repo_packages(self.base))
            .flat_map(str::split_whitespace)
            .collect::<BTreeSet<_>>();
        let ros = self.packages.iter().find_map(|package| package.ros());
        let node = self
            .packages
            .iter()
            .find_map(|package| package.node_archive(self.base));
        // Work outside the bind-mounted project as container root.
        let mut script = String::from("set -eu\numask 077\nexport LC_ALL=C\n");
        if ros.is_some() || node.is_some() {
            packages.extend(["ca-certificates", "curl"]);
            script.push_str("work=$(mktemp -d /tmp/phub-provision.XXXXXX)\ntrap 'rm -rf -- \"$work\"' EXIT\ncd \"$work\"\n");
        }
        if node.is_some() {
            packages.insert("xz-utils");
        }
        if image {
            packages.insert("sudo");
        }
        let packages = packages.into_iter().collect::<Vec<_>>().join(" ");
        script.push_str("umask 022\n");
        if self.base == Base::Arch {
            // A partial system upgrade is unsupported by Arch Linux.
            script.push_str(&format!("pacman -Syu --needed --noconfirm {packages}\n"));
        } else if self.base == Base::Fedora41 {
            script.push_str(&format!(
                "dnf install -y --setopt=install_weak_deps=False {packages}\n"
            ));
        } else if self.base.alpine() {
            script.push_str(&format!("apk add --no-cache --timeout 15 {packages}\n"));
        } else {
            script.push_str(&format!(
                "export DEBIAN_FRONTEND=noninteractive\n{APT} -o APT::Update::Error-Mode=any update\n\
                 {APT} install -y --no-install-recommends {packages}\n"
            ));
        }
        if let Some(ros) = ros {
            let (codename, digest) = ros.apt_source();
            let release = ros.release;
            let flavor = ros.flavor;
            script.push_str(&format!(
                "(umask 077 && {CURL} -o ros-apt-source.deb \
                 https://github.com/ros-infrastructure/ros-apt-source/releases/download/1.3.0/ros2-apt-source_1.3.0.{codename}_all.deb)\n\
                 printf '%s  %s\\n' '{digest}' ros-apt-source.deb | sha256sum -c -\n\
                 chmod 0711 \"$work\"\nchmod 0644 ros-apt-source.deb\n\
                 {APT} install -y --no-install-recommends ./ros-apt-source.deb\n\
                 {APT} -o APT::Update::Error-Mode=any update\n\
                 {APT} install -y --no-install-recommends ros-{release}-{flavor}\n"
            ));
        }
        if let Some((version, platform, digest)) = node {
            let archive = format!("node-{version}-linux-{platform}.tar.xz");
            script.push_str(&format!(
                "(umask 077 && {CURL} -o '{archive}' \
                 https://nodejs.org/dist/{version}/{archive})\n\
                 printf '%s  %s\\n' '{digest}' '{archive}' | sha256sum -c -\n\
                 tar -xJf '{archive}' --no-same-owner --strip-components=1 -C /usr/local\n"
            ));
        }
        Some(script)
    }
}

impl ProjectConfig {
    pub(crate) fn validate_runtime_architecture(&self) -> Result<(), CoreError> {
        self.validate_architecture_for(ARCH)
    }

    fn validate_architecture_for(&self, arch: &str) -> Result<(), CoreError> {
        let base = self
            .provision
            .as_ref()
            .map(|provision| provision.base)
            .or_else(|| self.image.as_deref().and_then(Base::for_image));
        let Some(base) = base else { return Ok(()) };
        let reason = base
            .architecture_reason(arch)
            .map(str::to_owned)
            .or_else(|| {
                self.provision
                    .as_ref()?
                    .packages
                    .iter()
                    .find_map(|package| package.architecture_reason(base, arch))
            });
        match reason {
            Some(reason) => Err(invalid(format!(
                "Host architecture {arch} is incompatible. {reason}"
            ))),
            None => Ok(()),
        }
    }
}

pub(crate) fn configure(
    home: &Path,
    name: &str,
    template: Option<&str>,
    image: Option<&str>,
    selection: &Provisioning<'_>,
) -> Result<ProjectConfig, CoreError> {
    if let Some(base) = selection.base {
        if template.is_some() {
            return Err(invalid("Choose one OS base or project template"));
        }
        if base.image().is_some() && image.is_some() && image != base.image() {
            return Err(invalid(format!(
                "{} already specifies a stock OCI image",
                base.label()
            )));
        }
        if base == Base::RaspberryPiOs && image.is_none() {
            return Err(invalid(
                "Specify a Raspberry Pi OS OCI image that matches the target ARM host",
            ));
        }
    }
    let include_defaults = selection.base.and_then(Base::image).is_some()
        || (image.is_none()
            && template.is_none_or(|name| TEMPLATES.iter().any(|item| item.name == name)));
    let image = selection.base.and_then(Base::image).or(image);
    let mut config = configure_project(home, name, template, image)?;
    let stock_base = config.image.as_deref().and_then(Base::for_image);
    let include_defaults = include_defaults && stock_base.is_some();
    if include_defaults
        || selection.base == Some(Base::RaspberryPiOs)
        || !selection.packages.is_empty()
    {
        let previous = config.provision.take();
        let base = selection
            .base
            .or_else(|| previous.as_ref().map(|provision| provision.base))
            .or(stock_base)
            .ok_or_else(|| invalid("Choose a supported OS base to use the application catalog"))?;
        let mut packages = previous.map_or_else(Vec::new, |provision| provision.packages);
        if include_defaults {
            packages.extend(
                Package::DEVELOPMENT_DEFAULTS
                    .iter()
                    .filter(|package| !selection.excluded_defaults.contains(package)),
            );
        }
        packages.extend_from_slice(selection.packages);
        packages.sort_unstable();
        packages.dedup();
        config.provision = Some(ProvisionConfig { base, packages });
    }
    config.validate()?;
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_yaml_checks_architecture_only_for_runtime() {
        let home = Path::new("/nonexistent");
        let work = tempfile::tempdir().unwrap();
        for (base, image, packages, native, foreign, needed) in [
            (
                Base::RaspberryPiOs,
                Some("localhost/raspios:trixie"),
                &[][..],
                "aarch64",
                "x86_64",
                "ARM host",
            ),
            (
                Base::Arch,
                None,
                &[Package::Git][..],
                "x86_64",
                "aarch64",
                "requires x86-64",
            ),
            (
                Base::Ubuntu2404,
                None,
                &[Package::Node22][..],
                "x86_64",
                "arm",
                "requires x86-64 or ARM64",
            ),
            (
                Base::Ubuntu2404,
                None,
                &[Package::RosJazzyBase][..],
                "aarch64",
                "riscv64",
                "requires x86-64 or ARM64",
            ),
        ] {
            let config = configure(
                home,
                "example",
                None,
                image,
                &Provisioning {
                    base: Some(base),
                    packages,
                    ..Provisioning::default()
                },
            )
            .unwrap();
            std::fs::write(
                work.path().join(crate::config::CONFIG_FILE),
                serde_yaml_ng::to_string(&config).unwrap(),
            )
            .unwrap();
            let loaded = ProjectConfig::load(work.path()).unwrap();
            assert_eq!(loaded.provision.as_ref().map(|p| p.base), Some(base));
            assert!(loaded.validate_architecture_for(native).is_ok());
            let err = loaded
                .validate_architecture_for(foreign)
                .unwrap_err()
                .to_string();
            assert!(err.contains(foreign) && err.contains(needed), "{err}");
        }
        let legacy_arch = configure(
            home,
            "example",
            Some("arch"),
            Base::Arch.image(),
            &Provisioning::default(),
        )
        .unwrap();
        assert!(legacy_arch.provision.is_none());
        assert!(legacy_arch.validate_architecture_for("aarch64").is_err());
        let missing_pi_image = ProvisionConfig {
            base: Base::RaspberryPiOs,
            packages: Vec::new(),
        };
        assert!(
            missing_pi_image
                .validate(None)
                .unwrap_err()
                .to_string()
                .contains("Raspberry Pi OS OCI image")
        );
    }

    #[test]
    fn configuration_round_trips_and_rejects_incompatible_packages() {
        let home = Path::new("/nonexistent");
        let selection = Provisioning {
            base: Some(Base::Ubuntu2404),
            packages: &[Package::Python312, Package::Git, Package::Git],
            ..Provisioning::default()
        };
        let config = configure(home, "example", None, None, &selection).unwrap();
        let yaml = serde_yaml_ng::to_string(&config).unwrap();
        assert!(yaml.contains("base: ubuntu-24.04"));
        assert!(
            serde_yaml_ng::from_str::<ProjectConfig>(
                &yaml.replace("python-3.12", "arbitrary-command")
            )
            .is_err()
        );
        let config: ProjectConfig = serde_yaml_ng::from_str(&yaml).unwrap();
        config.validate().unwrap();
        let script = config.provision.unwrap().command().unwrap();
        assert!(script.contains("install -y --no-install-recommends"));
        assert!(script.contains("git jq nano python3-pip python3.12 python3.12-venv"));
        assert!(script.contains("Acquire::http::Timeout=15"));
        assert!(Package::Git.unavailable_reason(None, &[]).is_some());
        assert!(
            Package::Python311
                .unavailable_reason(selection.base, &[])
                .is_some()
        );
        assert!(
            Package::Python312
                .unavailable_reason(selection.base, selection.packages)
                .is_none()
        );
        assert!(
            Package::Python
                .unavailable_reason(selection.base, selection.packages)
                .is_some()
        );
        assert!(configure(home, "example", None, Some("alpine"), &selection).is_err());
    }

    #[test]
    fn stock_project_defaults_include_development_tools() {
        let home = Path::new("/nonexistent");
        for template in [
            None,
            Some("python"),
            Some("arch"),
            Some("node"),
            Some("ros2-jazzy"),
        ] {
            let config = configure(home, "demo", template, None, &Provisioning::default()).unwrap();
            let provision = config.provision.unwrap();
            assert!(
                Package::DEVELOPMENT_DEFAULTS
                    .iter()
                    .all(|tool| provision.packages.contains(tool))
            );
            assert!(provision.image_command().unwrap().contains("nano"));
        }
        let raw = configure(
            home,
            "demo",
            None,
            Base::Ubuntu2404.image(),
            &Provisioning::default(),
        )
        .unwrap();
        assert!(raw.provision.is_none());
    }

    #[test]
    fn stock_defaults_can_all_be_skipped_and_explicit_packages_still_install() {
        let selection = Provisioning {
            excluded_defaults: Package::DEVELOPMENT_DEFAULTS,
            ..Provisioning::default()
        };
        let configure = |selection| {
            configure(Path::new("/nonexistent"), "demo", None, None, selection)
                .unwrap()
                .provision
                .unwrap()
        };
        assert!(configure(&selection).image_command().is_none());
        let explicit = Provisioning {
            packages: &[Package::Nano],
            ..selection
        };
        assert_eq!(configure(&explicit).packages, [Package::Nano]);
    }

    #[test]
    fn fedora41_base_resolves_and_generates_dnf_command() {
        let home = Path::new("/nonexistent");
        let cfg = configure(
            home,
            "fed",
            None,
            None,
            &Provisioning {
                base: Some(Base::Fedora41),
                packages: &[Package::Vim, Package::BuildTools, Package::Rust],
                ..Provisioning::default()
            },
        )
        .unwrap();
        assert_eq!(cfg.image.as_deref(), Some("docker.io/library/fedora:41"));
        assert_eq!(
            Base::for_image("docker.io/library/fedora:41"),
            Some(Base::Fedora41)
        );
        let cmd = cfg.provision.unwrap().command().unwrap();
        assert!(cmd.contains("dnf install -y --setopt=install_weak_deps=False"));
        assert!(cmd.contains("vim-enhanced"));
        assert!(cmd.contains("gcc gcc-c++"));
        assert!(cmd.contains("rust") && cmd.contains("cargo"));
    }
}
