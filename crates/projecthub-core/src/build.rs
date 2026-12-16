//! Project-local Containerfile recipes and Podman build arguments.

use std::{
    fs, io,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use globset::{GlobBuilder, GlobMatcher};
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

pub(crate) fn service_image_tag(entry: &ProjectEntry, service: &str) -> String {
    format!("localhost/phub-svc-{}-{}:latest", entry.id, service)
}

pub(crate) fn image_for(config: &ProjectConfig, entry: &ProjectEntry) -> String {
    config.image.clone().unwrap_or_else(|| image_tag(entry))
}

pub(crate) struct Recipe {
    context: PathBuf,
    file: PathBuf,
    pub(crate) hash: String,
    ignore: Vec<u8>,
}

impl Recipe {
    pub(crate) fn read(workspace: &Path, build: &Build) -> Result<Self, CoreError> {
        Self::read_version(workspace, build, false)
    }

    fn read_version(
        workspace: &Path,
        build: &Build,
        legacy_context: bool,
    ) -> Result<Self, CoreError> {
        let (context, file) = build_paths(workspace, build)?;
        let ignore = combined_ignore(&context)?;
        let version = if legacy_context { "v1" } else { "v2" };
        let mut hasher = Sha256::new();
        hasher.update(format!("projecthub-build-context-{version}"));
        hash_field(&mut hasher, build.context.as_os_str().as_encoded_bytes());
        hash_field(
            &mut hasher,
            build.containerfile.as_os_str().as_encoded_bytes(),
        );
        hasher.update((build.args.len() as u64).to_le_bytes());
        for (name, value) in &build.args {
            hash_field(&mut hasher, name.as_bytes());
            hash_field(&mut hasher, value.as_bytes());
        }
        // Hash the recipe explicitly even when its name matches a recovery pattern.
        hasher.update(file_digest(&file)?);
        if legacy_context {
            hash_legacy_context(&mut hasher, &context)?;
        } else {
            let rules = IgnoreRules::read(&ignore)?;
            hash_context(&mut hasher, &context, Path::new(""), &rules)?;
        }
        let hash = format!("{version}:{:x}", hasher.finalize());
        Ok(Self {
            context,
            file,
            hash,
            ignore,
        })
    }

    pub(crate) fn matches_saved(
        workspace: &Path,
        build: &Build,
        saved: Option<&str>,
        allow_legacy: bool,
    ) -> Result<bool, CoreError> {
        let Some(saved) = saved else {
            return Ok(false);
        };
        if saved.starts_with("v2:") {
            return Ok(Self::read(workspace, build)?.hash == saved);
        }
        if !allow_legacy {
            return Ok(false);
        }
        if saved.starts_with("v1:") {
            return Ok(Self::read_version(workspace, build, true)?.hash == saved);
        }
        let (_, file) = build_paths(workspace, build)?;
        let mut hasher = Sha256::new();
        for (name, value) in &build.args {
            hash_field(&mut hasher, name.as_bytes());
            hash_field(&mut hasher, value.as_bytes());
        }
        hasher.update([0]);
        hash_file_into(&file, &mut hasher)?;
        Ok(format!("{:x}", hasher.finalize()) == saved)
    }

    pub(crate) fn args(
        &self,
        entry: &ProjectEntry,
        build: &Build,
        ignore: &Path,
    ) -> Result<Vec<String>, CoreError> {
        self.args_for_tag(entry, &image_tag(entry), build, ignore)
    }

    pub(crate) fn args_for_tag(
        &self,
        entry: &ProjectEntry,
        tag: &str,
        build: &Build,
        ignore: &Path,
    ) -> Result<Vec<String>, CoreError> {
        let mut args = strings([
            "build",
            "--tag",
            tag,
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
        combined
            .write_all(&self.ignore)
            .map_err(|err| io_error("Write build ignore rules", combined.path(), err))?;
        Ok(combined)
    }
}

fn combined_ignore(context: &Path) -> Result<Vec<u8>, CoreError> {
    let mut rules = Vec::new();
    for name in [".containerignore", ".dockerignore"] {
        let path = context.join(name);
        match fs::metadata(&path) {
            Ok(meta) if meta.is_file() => {
                rules = fs::read(&path)
                    .map_err(|err| io_error("Read build ignore rules", &path, err))?;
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
    rules.extend_from_slice(b"\n*.phub-previous.*\n**/*.phub-previous.*\n");
    Ok(rules)
}

struct IgnoreRules(Vec<(bool, GlobMatcher)>);

impl IgnoreRules {
    fn read(bytes: &[u8]) -> Result<Self, CoreError> {
        let text = String::from_utf8_lossy(bytes);
        let mut rules = Vec::new();
        for line in text.trim_start_matches('\u{feff}').lines() {
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            let line = line.trim();
            let (include, pattern) = match line.strip_prefix('!') {
                Some(pattern) => (true, pattern.trim()),
                None => (false, line),
            };
            let mut parts = Vec::new();
            for part in pattern.split('/') {
                match part {
                    "" | "." => {}
                    ".." if parts.last().is_some_and(|last| *last != "..") => {
                        parts.pop();
                    }
                    _ => parts.push(part),
                }
            }
            if parts.is_empty() && !pattern.is_empty() {
                continue;
            }
            let pattern = parts.join("/");
            if pattern.is_empty() {
                return Err(invalid("Empty negation in build ignore rules"));
            }
            // Brace alternatives are literal in Podman's ignore syntax.
            let pattern = pattern.replace('{', "\\{").replace('}', "\\}");
            let matcher = GlobBuilder::new(&pattern)
                .literal_separator(true)
                .backslash_escape(true)
                .build()
                .map_err(|error| invalid(format!("Invalid build ignore pattern: {error}")))?
                .compile_matcher();
            rules.push((include, matcher));
        }
        Ok(Self(rules))
    }

    fn decision(&self, path: &Path) -> (bool, bool) {
        let mut included = true;
        let mut last = 0;
        for (index, (include, matcher)) in self.0.iter().enumerate() {
            if path
                .ancestors()
                .filter(|part| !part.as_os_str().is_empty())
                .any(|part| matcher.is_match(part))
            {
                included = *include;
                last = index + 1;
            }
        }
        (included, self.0[last..].iter().any(|(include, _)| *include))
    }
}

fn hash_context(
    hasher: &mut Sha256,
    context: &Path,
    relative: &Path,
    rules: &IgnoreRules,
) -> Result<(), CoreError> {
    let directory = context.join(relative);
    let mut entries = fs::read_dir(&directory)
        .and_then(|entries| entries.collect::<Result<Vec<_>, _>>())
        .map_err(|err| io_error("Read build context", &directory, err))?;
    entries.sort_unstable_by_key(|entry| entry.file_name());
    for entry in entries {
        let relative = relative.join(entry.file_name());
        let (included, may_reinclude) = rules.decision(&relative);
        if !included && !may_reinclude {
            continue;
        }
        let path = entry.path();
        let metadata = entry
            .metadata()
            .map_err(|err| io_error("Inspect build input", &path, err))?;
        if included {
            hash_field(hasher, relative.as_os_str().as_encoded_bytes());
            hasher.update(metadata.permissions().mode().to_le_bytes());
            if metadata.is_file() {
                hasher.update(file_digest(&path)?);
            } else if metadata.is_symlink() {
                let target = fs::read_link(&path)
                    .map_err(|err| io_error("Read build symlink", &path, err))?;
                hash_field(hasher, target.as_os_str().as_encoded_bytes());
            }
        }
        if metadata.is_dir() {
            hash_context(hasher, context, &relative, rules)?;
        }
    }
    Ok(())
}

fn build_paths(workspace: &Path, build: &Build) -> Result<(PathBuf, PathBuf), CoreError> {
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
    Ok((context, file))
}

fn hash_field(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn file_digest(path: &Path) -> Result<impl AsRef<[u8]>, CoreError> {
    let mut digest = Sha256::new();
    hash_file_into(path, &mut digest)?;
    Ok(digest.finalize())
}

fn hash_file_into(path: &Path, digest: &mut Sha256) -> Result<(), CoreError> {
    use rustix::fs::{Mode, OFlags, open};

    let fd = open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|err| io_error("Open build input", path, err.into()))?;
    let mut input = fs::File::from(fd);
    if !input
        .metadata()
        .map_err(|err| io_error("Inspect build input", path, err))?
        .is_file()
    {
        return Err(invalid(format!(
            "Build input changed while reading: {}",
            path.display()
        )));
    }
    io::copy(&mut input, digest).map_err(|err| io_error("Hash build input", path, err))?;
    Ok(())
}

fn hash_legacy_context(hasher: &mut Sha256, directory: &Path) -> Result<(), CoreError> {
    let mut entries = fs::read_dir(directory)
        .and_then(|entries| entries.collect::<Result<Vec<_>, _>>())
        .map_err(|err| io_error("Read build context", directory, err))?;
    entries.sort_unstable_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name();
        let name = name.as_encoded_bytes();
        if name
            .windows(b".phub-previous.".len())
            .any(|part| part == b".phub-previous.")
        {
            continue;
        }
        let path = entry.path();
        let metadata = entry
            .metadata()
            .map_err(|err| io_error("Inspect build input", &path, err))?;
        let kind = metadata.file_type();
        hash_field(hasher, name);
        hasher.update(metadata.permissions().mode().to_le_bytes());
        if kind.is_dir() {
            hash_legacy_context(hasher, &path)?;
        } else if kind.is_symlink() {
            let target =
                fs::read_link(&path).map_err(|err| io_error("Read build symlink", &path, err))?;
            hash_field(hasher, target.as_os_str().as_encoded_bytes());
        } else if kind.is_file() {
            hasher.update(file_digest(&path)?);
        }
    }
    hash_field(hasher, b"");
    Ok(())
}

fn resolve(path: &Path) -> Result<PathBuf, CoreError> {
    fs::canonicalize(path).map_err(|err| io_error("Resolve build path", path, err))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_detects_context_content_modes_and_symlink_changes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(
            root.join("Containerfile"),
            "FROM scratch\nCOPY input /input\n",
        )
        .unwrap();
        let input = root.join("input");
        fs::write(&input, "one").unwrap();
        let build = Build {
            context: ".".into(),
            containerfile: "Containerfile".into(),
            args: Default::default(),
        };
        let hash = || Recipe::read(root, &build).unwrap().hash;
        let initial = hash();
        fs::write(root.join("config.phub-previous.1"), "ignored").unwrap();
        assert_eq!(initial, hash());

        fs::write(&input, "two").unwrap();
        let changed = hash();
        assert_ne!(initial, changed);
        fs::set_permissions(&input, fs::Permissions::from_mode(0o755)).unwrap();
        assert_ne!(changed, hash());

        let link = root.join("link");
        std::os::unix::fs::symlink("input", &link).unwrap();
        let linked = hash();
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink("missing", &link).unwrap();
        assert_ne!(linked, hash());
    }

    #[test]
    fn ignore_rules_skip_nested_outputs_and_reinclude_only_the_selected_file() {
        let rules = IgnoreRules::read(
            b"\xef\xbb\xbf# test\r\n/out/\r\n!out/nested/keep.txt\n**/*.tmp\n*.{literal}\n",
        )
        .unwrap();
        for path in [
            "out",
            "out/nested/hide.txt",
            "file.tmp",
            "a/b/file.tmp",
            "a.{literal}",
        ] {
            assert!(!rules.decision(Path::new(path)).0, "{path}");
        }
        for path in ["out/nested/keep.txt", "a/out/deep", "file.rs"] {
            assert!(rules.decision(Path::new(path)).0, "{path}");
        }
        assert!(rules.decision(Path::new("out")).1);
    }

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
        let fallback = Recipe::read(
            dir.path(),
            &Build {
                context: ".".into(),
                containerfile: "Containerfile".into(),
                args: Default::default(),
            },
        )
        .unwrap()
        .ignore_file(dir.path())
        .unwrap();
        assert_eq!(
            fs::read_to_string(fallback.path()).unwrap(),
            format!("docker-only{pattern}")
        );
    }
}
