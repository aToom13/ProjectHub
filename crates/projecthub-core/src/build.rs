//! Project-local Containerfile recipes and Podman build arguments.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};

use crate::{
    config::{Build, ProjectConfig},
    error::{CoreError, invalid, io_error},
    podman_spec::{mount_path, strings},
    registry::ProjectEntry,
};

pub(crate) fn image_tag(entry: &ProjectEntry) -> String {
    format!("localhost/phub-build-{}:latest", entry.id)
}

pub(crate) fn image_for(config: &ProjectConfig, entry: &ProjectEntry) -> String {
    config.image.clone().unwrap_or_else(|| image_tag(entry))
}

pub(crate) struct Recipe {
    context: PathBuf,
    file: PathBuf,
    pub(crate) hash: String,
}

impl Recipe {
    pub(crate) fn read(workspace: &Path, build: &Build) -> Result<Self, CoreError> {
        let context = resolve(&workspace.join(&build.context))?;
        if !context.starts_with(workspace) || !context.is_dir() {
            return Err(invalid(
                "Build context must be a directory inside the workspace",
            ));
        }
        let file = resolve(&context.join(&build.containerfile))?;
        if !file.starts_with(&context) || !file.is_file() {
            return Err(invalid(
                "Containerfile must be a regular file inside the build context",
            ));
        }
        let mut hasher = Sha256::new();
        for (name, value) in &build.args {
            for field in [name, value] {
                hasher.update((field.len() as u64).to_le_bytes());
                hasher.update(field.as_bytes());
            }
        }
        hasher.update([0]);
        let mut input =
            fs::File::open(&file).map_err(|err| io_error("Open Containerfile", &file, err))?;
        io::copy(&mut input, &mut hasher)
            .map_err(|err| io_error("Hash Containerfile", &file, err))?;
        let hash = format!("{:x}", hasher.finalize());
        Ok(Self {
            context,
            file,
            hash,
        })
    }

    pub(crate) fn args(
        &self,
        entry: &ProjectEntry,
        build: &Build,
    ) -> Result<Vec<String>, CoreError> {
        let mut args = strings([
            "build",
            "--tag",
            &image_tag(entry),
            "--file",
            mount_path(&self.file)?,
            "--label",
            &format!("projecthub.build.owner={}", entry.id),
            "--label",
            &format!("projecthub.build.hash={}", self.hash),
        ])
        .to_vec();
        for (name, value) in &build.args {
            args.extend(strings(["--build-arg", &format!("{name}={value}")]));
        }
        args.extend(strings(["--", mount_path(&self.context)?]));
        Ok(args)
    }
}

fn resolve(path: &Path) -> Result<PathBuf, CoreError> {
    fs::canonicalize(path).map_err(|err| io_error("Resolve build path", path, err))
}
