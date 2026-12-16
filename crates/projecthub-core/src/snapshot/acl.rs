//! Host POSIX ACL and FIFO hard-link metadata for portable snapshots.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs, io,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::validate::normal_path;
use crate::{
    error::{CoreError, invalid, io_error},
    lifecycle::Hub,
    runner::CommandRunner,
};

pub(super) const ACL_NAMES: [&str; 2] = ["system.posix_acl_access", "system.posix_acl_default"];

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HostAcls {
    pub(super) workspace: Vec<FileAcl>,
    pub(super) isolated: Vec<FileAcl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) workspace_fifos: Vec<FifoLink>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) isolated_fifos: Vec<FifoLink>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FifoLink {
    pub(super) path: Vec<u8>,
    pub(super) target: Vec<u8>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FileAcl {
    pub(super) path: Vec<u8>,
    pub(super) access: Option<Vec<u8>>,
    pub(super) default: Option<Vec<u8>>,
}

impl<R: CommandRunner> Hub<R> {
    pub(super) fn read_fifo_links(
        &self,
        root: &Path,
        entries: &BTreeMap<PathBuf, tar::EntryType>,
    ) -> Result<Vec<FifoLink>, CoreError> {
        let mut pipes = BTreeMap::<(u64, u64), &Path>::new();
        let mut links = Vec::new();
        for (relative, kind) in entries {
            if !kind.is_fifo() {
                continue;
            }
            let path = root.join(relative);
            let identity = match fs::symlink_metadata(&path) {
                Ok(meta) => (meta.dev(), meta.ino()),
                Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                    let out = self
                        .runner
                        .run_capture_os(
                            "podman",
                            &[
                                "unshare".into(),
                                "stat".into(),
                                "-c".into(),
                                "%d:%i".into(),
                                "--".into(),
                                path.into_os_string(),
                            ],
                        )?
                        .checked("Read FIFO identity")?;
                    out.stdout
                        .trim()
                        .split_once(':')
                        .and_then(|(dev, ino)| Some((dev.parse().ok()?, ino.parse().ok()?)))
                        .ok_or_else(|| invalid("Invalid FIFO identity returned by stat"))?
                }
                Err(err) => return Err(io_error("Inspect archived FIFO", &path, err)),
            };
            if let Some(target) = pipes.get(&identity) {
                links.push(FifoLink {
                    path: relative.as_os_str().as_bytes().to_vec(),
                    target: target.as_os_str().as_bytes().to_vec(),
                });
            } else {
                pipes.insert(identity, relative);
            }
        }
        Ok(links)
    }

    pub(super) fn restore_fifo_links(
        &self,
        root: &Path,
        entries: &BTreeMap<PathBuf, tar::EntryType>,
        links: &[FifoLink],
    ) -> Result<(), CoreError> {
        let mut seen = BTreeSet::new();
        for link in links {
            let path = archive_file_path(&link.path)?;
            let target = archive_file_path(&link.target)?;
            if path == target
                || !seen.insert(path.clone())
                || [&path, &target]
                    .into_iter()
                    .any(|name| !entries.get(name).is_some_and(|kind| kind.is_fifo()))
            {
                return Err(invalid("Invalid archived FIFO hard link"));
            }
            self.runner
                .run_capture_os(
                    "podman",
                    &[
                        "unshare".into(),
                        "ln".into(),
                        "--force".into(),
                        "--no-dereference".into(),
                        "--".into(),
                        root.join(target).into_os_string(),
                        root.join(path).into_os_string(),
                    ],
                )?
                .checked("Restore FIFO hard link")?;
        }
        Ok(())
    }
}

pub(super) fn read_host_acls(
    root: &Path,
    entries: &BTreeMap<PathBuf, tar::EntryType>,
) -> Result<Vec<FileAcl>, CoreError> {
    let uid = rustix::process::geteuid().as_raw();
    let mut acls = Vec::new();
    for (relative, kind) in entries {
        if kind.is_symlink() {
            continue;
        }
        let path = root.join(relative);
        match fs::symlink_metadata(&path) {
            Ok(meta) if !meta.is_symlink() && meta.uid() == uid => {}
            Ok(_) => continue,
            // Subordinate-owned paths are already covered by GNU tar inside the user namespace.
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => continue,
            Err(err) => return Err(io_error("Inspect ACL owner", &path, err)),
        }
        let [access, default] = ACL_NAMES.map(|name| read_acl(&path, name));
        let (access, default) = (access?, default?);
        if access.is_some() || default.is_some() {
            acls.push(FileAcl {
                path: relative.as_os_str().as_bytes().to_vec(),
                access,
                default,
            });
        }
    }
    Ok(acls)
}

fn read_acl(path: &Path, name: &str) -> Result<Option<Vec<u8>>, CoreError> {
    use rustix::io::Errno;
    let size = match rustix::fs::lgetxattr_query(path, name) {
        Ok(size) => size,
        Err(Errno::NODATA | Errno::NOTSUP) => return Ok(None),
        Err(err) => return Err(io_error("Read ACL size", path, err.into())),
    };
    let mut bytes = vec![0; size];
    let used = rustix::fs::lgetxattr(path, name, bytes.as_mut_slice())
        .map_err(|err| io_error("Read ACL", path, err.into()))?;
    bytes.truncate(used);
    Ok(Some(bytes))
}

pub(super) fn apply_host_acls(
    root: &Path,
    entries: &BTreeMap<PathBuf, tar::EntryType>,
    acls: &[FileAcl],
) -> Result<(), CoreError> {
    apply_host_acls_with(root, entries, acls, |path, name, bytes| {
        rustix::fs::lsetxattr(path, name, bytes, rustix::fs::XattrFlags::empty())
            .map_err(io::Error::from)
    })
}

fn apply_host_acls_with(
    root: &Path,
    entries: &BTreeMap<PathBuf, tar::EntryType>,
    acls: &[FileAcl],
    mut setter: impl FnMut(&Path, &str, &[u8]) -> io::Result<()>,
) -> Result<(), CoreError> {
    let mut seen = BTreeSet::new();
    let mut warned_unsupported = false;
    for acl in acls {
        let relative = archive_file_path(&acl.path)?;
        if !seen.insert(relative.clone())
            || !entries
                .get(&relative)
                .is_some_and(|kind| !kind.is_symlink())
        {
            return Err(invalid(
                "Archive ACL does not reference a unique restored file",
            ));
        }
        let path = root.join(&relative);
        for (name, bytes) in ACL_NAMES.into_iter().zip([&acl.access, &acl.default]) {
            if let Some(bytes) = bytes {
                match setter(&path, name, bytes) {
                    Ok(()) => {}
                    Err(err) if is_acl_unsupported(&err) => {
                        if !warned_unsupported {
                            warned_unsupported = true;
                            eprintln!(
                                "Warning: host filesystem at {} does not support POSIX ACLs ({err}); skipping ACL restoration.",
                                root.display()
                            );
                        }
                    }
                    Err(err) => return Err(io_error("Restore host ACL", &path, err)),
                }
            }
        }
    }
    Ok(())
}

fn is_acl_unsupported(err: &io::Error) -> bool {
    matches!(
        rustix::io::Errno::from_io_error(err),
        Some(rustix::io::Errno::NOTSUP)
    ) || matches!(
        err.raw_os_error(),
        Some(code) if code == libc_enotsup() || code == libc_eopnotsupp()
    ) || err.kind() == io::ErrorKind::Unsupported
}

const fn libc_enotsup() -> i32 {
    rustix::io::Errno::NOTSUP.raw_os_error()
}

const fn libc_eopnotsupp() -> i32 {
    rustix::io::Errno::OPNOTSUPP.raw_os_error()
}

fn archive_file_path(raw: &[u8]) -> Result<PathBuf, CoreError> {
    let path = PathBuf::from(OsString::from_vec(raw.to_vec()));
    if normal_path(&path)? == path {
        Ok(path)
    } else {
        Err(invalid("Invalid archived file metadata path"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_host_acls_tolerates_enotsup_and_eopnotsupp() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file.txt");
        fs::write(&file, b"data").unwrap();
        let entries = BTreeMap::from([(PathBuf::from("file.txt"), tar::EntryType::Regular)]);
        let acls = vec![FileAcl {
            path: b"file.txt".to_vec(),
            access: Some(vec![1, 2, 3]),
            default: None,
        }];

        apply_host_acls_with(dir.path(), &entries, &acls, |_, _, _| {
            Err(io::Error::from(rustix::io::Errno::NOTSUP))
        })
        .unwrap();

        apply_host_acls_with(dir.path(), &entries, &acls, |_, _, _| {
            Err(io::Error::from(rustix::io::Errno::OPNOTSUPP))
        })
        .unwrap();

        assert!(
            apply_host_acls_with(dir.path(), &entries, &acls, |_, _, _| {
                Err(io::Error::from(rustix::io::Errno::ACCESS))
            })
            .is_err()
        );
    }
}
