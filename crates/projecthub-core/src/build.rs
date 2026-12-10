//! Project-local Containerfile recipes and Podman build arguments.

use std::{
    fs, io,
    io::Write,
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
        ignore: &Path,
    ) -> Result<Vec<String>, CoreError> {
        let mut args = strings([
            "build",
            "--tag",
            &image_tag(entry),
            "--file",
            mount_path(&self.file)?,
            "--ignorefile",
            mount_path(ignore)?,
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

    pub(crate) fn ignore_file(&self, staging: &Path) -> Result<tempfile::NamedTempFile, CoreError> {
        let mut combined = tempfile::NamedTempFile::new_in(staging)
            .map_err(|err| io_error("Stage build ignore rules in", staging, err))?;
        // Mirror Podman's precedence, then reserve ProjectHub's recovery files.
        for name in [".containerignore", ".dockerignore"] {
            let path = self.context.join(name);
            match fs::metadata(&path) {
                Ok(meta) if meta.is_file() => {
                    let mut input = fs::File::open(&path)
                        .map_err(|err| io_error("Open build ignore rules", &path, err))?;
                    io::copy(&mut input, &mut combined)
                        .map_err(|err| io_error("Copy build ignore rules from", &path, err))?;
                    break;
                }
                Ok(_) => {
                    return Err(invalid(format!(
                        "Build ignore path must be a regular file: {}",
                        path.display()
                    )));
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(io_error("Inspect build ignore rules", &path, err)),
            }
        }
        combined
            .write_all(b"\n*.phub-previous.*\n**/*.phub-previous.*\n")
            .map_err(|err| io_error("Write build ignore rules", combined.path(), err))?;
        Ok(combined)
    }
}

fn resolve(path: &Path) -> Result<PathBuf, CoreError> {
    fs::canonicalize(path).map_err(|err| io_error("Resolve build path", path, err))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_ignore_rules_keep_user_precedence_and_exclude_recovery_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("Containerfile"), "FROM scratch\n").unwrap();
        fs::write(dir.path().join(".dockerignore"), "docker-only").unwrap();
        let container_ignore = dir.path().join(".containerignore");
        fs::write(&container_ignore, "podman-only").unwrap();
        let recipe = Recipe::read(
            dir.path(),
            &Build {
                context: ".".into(),
                containerfile: "Containerfile".into(),
                args: Default::default(),
            },
        )
        .unwrap();
        let combined = recipe.ignore_file(dir.path()).unwrap();
        let pattern = "\n*.phub-previous.*\n**/*.phub-previous.*\n";
        assert_eq!(
            fs::read_to_string(combined.path()).unwrap(),
            format!("podman-only{pattern}")
        );
        fs::remove_file(container_ignore).unwrap();
        let fallback = recipe.ignore_file(dir.path()).unwrap();
        assert_eq!(
            fs::read_to_string(fallback.path()).unwrap(),
            format!("docker-only{pattern}")
        );
    }
}
