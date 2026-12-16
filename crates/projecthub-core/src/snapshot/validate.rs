//! Tar archive path, link and header-consistency validation for imports.

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Component, Path, PathBuf},
};

use serde::Deserialize;

use super::{Seed, open};
use crate::error::{CoreError, invalid, io_error};

/// Reject raw tar header ambiguity that can cause GNU tar to diverge from `tar-rs`.
fn check_tar_headers_and_extensions(path: &Path, context: &'static str) -> Result<(), CoreError> {
    let archive_err = |err: io::Error| io_error(context, path, err);
    let mut raw_archive = tar::Archive::new(open(path)?);
    let mut saw_pax_local = false;
    let mut saw_gnu_longname = false;
    let mut saw_gnu_longlink = false;

    for raw in raw_archive
        .entries_with_seek()
        .map_err(archive_err)?
        .raw(true)
    {
        let raw = raw.map_err(archive_err)?;
        let kind = raw.header().entry_type();
        if kind.is_pax_global_extensions() {
            return Err(invalid(
                "PAX global extended headers are unsupported in archive",
            ));
        }
        if kind.is_pax_local_extensions() {
            if saw_pax_local || saw_gnu_longname || saw_gnu_longlink {
                return Err(invalid(
                    "Conflicting or duplicate PAX extended headers in archive",
                ));
            }
            saw_pax_local = true;
        } else if kind.is_gnu_longname() {
            if saw_gnu_longname || saw_pax_local {
                return Err(invalid(
                    "Conflicting or duplicate GNU longname headers in archive",
                ));
            }
            saw_gnu_longname = true;
        } else if kind.is_gnu_longlink() {
            if saw_gnu_longlink || saw_pax_local {
                return Err(invalid(
                    "Conflicting or duplicate GNU longlink headers in archive",
                ));
            }
            saw_gnu_longlink = true;
        } else {
            saw_pax_local = false;
            saw_gnu_longname = false;
            saw_gnu_longlink = false;
        }
    }

    if saw_pax_local || saw_gnu_longname || saw_gnu_longlink {
        return Err(invalid("Dangling tar extension header at end of archive"));
    }
    Ok(())
}

fn check_entry_pax_records<R: io::Read>(
    entry: &mut tar::Entry<'_, R>,
    path: &Path,
    context: &'static str,
) -> Result<(), CoreError> {
    let archive_err = |err: io::Error| io_error(context, path, err);
    let Some(extensions) = entry.pax_extensions().map_err(archive_err)? else {
        return Ok(());
    };
    let mut seen_path = false;
    let mut seen_linkpath = false;
    for extension in extensions {
        let extension =
            extension.map_err(|_| invalid("Malformed PAX extension record in archive"))?;
        match extension.key() {
            Ok("path") => {
                if seen_path {
                    return Err(invalid("Duplicate PAX path record in archive"));
                }
                seen_path = true;
            }
            Ok("linkpath") => {
                if seen_linkpath {
                    return Err(invalid("Duplicate PAX linkpath record in archive"));
                }
                seen_linkpath = true;
            }
            Err(_) => return Err(invalid("Non-UTF-8 PAX extension key in archive")),
            _ => {}
        }
    }
    Ok(())
}

pub(super) fn validate_images(path: &Path, seed: &Seed) -> Result<(), CoreError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Image {
        repo_tags: Vec<String>,
    }
    check_tar_header_consistency_and_entry_extensions(path, "Read OCI image archive")?;
    let mut archive = tar::Archive::new(open(path)?);
    let archive_err = |err| io_error("Read OCI image archive", path, err);
    let mut entries = BTreeSet::new();
    let mut manifest = None;
    for entry in archive.entries_with_seek().map_err(archive_err)? {
        let mut entry = entry.map_err(archive_err)?;
        check_entry_pax_records(&mut entry, path, "Read OCI image archive")?;
        let member = normal_path(&entry.path().map_err(archive_err)?)?;
        if !entries.insert(member.clone()) {
            return Err(invalid("Duplicate file in OCI image archive"));
        }
        let kind = entry.header().entry_type();
        if kind.is_symlink() {
            let link = entry
                .link_name()
                .map_err(archive_err)?
                .ok_or_else(|| invalid("Missing OCI layer link"))?;
            let mut parts = link.components();
            // Podman writes legacy Docker layer links in HASH/layer.tar pointing to ../HASH.tar.
            if member.components().count() != 2
                || member.file_name().is_none_or(|name| name != "layer.tar")
                || !matches!((parts.next(), parts.next(), parts.next()),
                    (Some(Component::ParentDir), Some(Component::Normal(name)), None)
                        if Path::new(name).extension().is_some_and(|ext| ext == "tar"))
            {
                return Err(invalid("Unexpected link in OCI image archive"));
            }
        } else if !kind.is_file() && !kind.is_dir() {
            return Err(invalid("Unsupported file type in OCI image archive"));
        }
        if member != Path::new("manifest.json") {
            continue;
        }
        if !kind.is_file() || entry.size() > 1024 * 1024 {
            break;
        }
        manifest = Some(
            serde_json::from_reader::<_, Vec<Image>>(entry).map_err(|source| CoreError::Json {
                path: path.to_owned(),
                source,
            })?,
        );
    }
    let contents =
        manifest.ok_or_else(|| invalid("Archived OCI image manifest is missing or invalid"))?;
    let expected = seed.images().collect::<BTreeSet<_>>();
    let actual = contents
        .iter()
        .flat_map(|image| image.repo_tags.iter().map(String::as_str))
        .collect::<BTreeSet<_>>();
    if actual != expected {
        return Err(invalid(
            "Archived OCI image tags do not match the project manifest",
        ));
    }
    Ok(())
}

fn check_tar_header_consistency_and_entry_extensions(
    path: &Path,
    context: &'static str,
) -> Result<(), CoreError> {
    check_tar_headers_and_extensions(path, context)
}

pub(super) fn normal_path(path: &Path) -> Result<PathBuf, CoreError> {
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(name) => clean.push(name),
            Component::CurDir => {}
            _ => {
                return Err(invalid(format!(
                    "Unsafe path in archive: {}",
                    path.display()
                )));
            }
        }
    }
    Ok(clean)
}

pub(super) fn validate_tree(
    path: &Path,
    isolated: bool,
) -> Result<BTreeMap<PathBuf, tar::EntryType>, CoreError> {
    check_tar_header_consistency_and_entry_extensions(path, "Read exported files")?;
    let mut archive = tar::Archive::new(open(path)?);
    let archive_err = |err| io_error("Read exported files", path, err);
    let mut types = BTreeMap::new();
    let mut home = false;
    for entry in archive.entries_with_seek().map_err(archive_err)? {
        let mut entry = entry.map_err(archive_err)?;
        check_entry_pax_records(&mut entry, path, "Read exported files")?;
        let kind = entry.header().entry_type();
        let path = normal_path(&entry.path().map_err(archive_err)?)?;
        if !(kind.is_file()
            || kind.is_dir()
            || kind.is_symlink()
            || kind.is_hard_link()
            || kind.is_fifo())
            || (path.as_os_str().is_empty() && !kind.is_dir())
        {
            return Err(invalid(format!(
                "Unsupported archived entry at {}",
                path.display()
            )));
        }
        if isolated {
            let top = path.components().next().map(|part| part.as_os_str());
            if !matches!(top.and_then(|name| name.to_str()), Some("home" | "volumes"))
                || (path.components().count() == 1 && !kind.is_dir())
            {
                return Err(invalid(format!(
                    "Unexpected isolated path {}",
                    path.display()
                )));
            }
            home |= path == Path::new("home");
        }
        if kind.is_hard_link() {
            let link = entry
                .link_name()
                .map_err(archive_err)?
                .ok_or_else(|| invalid("Missing hard link target"))?;
            let link = normal_path(&link)?;
            if !types.get(&link).is_some_and(|kind: &tar::EntryType| {
                kind.is_file() || kind.is_hard_link() || kind.is_fifo()
            }) {
                return Err(invalid(
                    "Archive hard link must target an earlier regular file",
                ));
            }
        }
        if types.insert(path, kind).is_some() {
            return Err(invalid("Duplicate archive file path"));
        }
    }
    if isolated && !home {
        return Err(invalid("Archive is missing its isolated home"));
    }
    for path in types.keys() {
        for ancestor in path.ancestors().skip(1) {
            if types.get(ancestor).is_some_and(|kind| !kind.is_dir()) {
                return Err(invalid(format!(
                    "Archive path crosses a non-directory: {}",
                    path.display()
                )));
            }
        }
    }
    Ok(types)
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use super::*;

    fn append_raw_record(bytes: &mut Vec<u8>, entry_type: tar::EntryType, name: &str, data: &[u8]) {
        let mut header = tar::Header::new_ustar();
        header.set_entry_type(entry_type);
        header.set_path(name).unwrap();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        bytes.extend_from_slice(header.as_bytes());
        bytes.extend_from_slice(data);
        let rem = data.len() % 512;
        if rem != 0 {
            bytes.extend(std::iter::repeat_n(0, 512 - rem));
        }
    }

    fn finish_raw_tar(bytes: &mut Vec<u8>) {
        bytes.extend(std::iter::repeat_n(0, 1024));
    }

    fn pax_record(key: &str, value: &str) -> Vec<u8> {
        let body = format!(" {key}={value}\n");
        let mut len = body.len() + 1;
        while len.to_string().len() + body.len() != len {
            len = len.to_string().len() + body.len();
        }
        format!("{len}{body}").into_bytes()
    }

    #[test]
    fn archive_rejects_files_beneath_symlinks() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("unsafe.tar");
        let mut tar = tar::Builder::new(File::create(&path).unwrap());
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        tar.append_link(&mut header, "jump", "/tmp").unwrap();
        let mut header = tar::Header::new_gnu();
        header.set_size(3);
        tar.append_data(&mut header, "jump/file", b"abc".as_slice())
            .unwrap();
        tar.finish().unwrap();
        assert!(
            validate_tree(&path, false)
                .unwrap_err()
                .to_string()
                .contains("non-directory")
        );
    }

    #[test]
    fn validate_tree_and_images_reject_duplicate_pax_path_and_linkpath() {
        let directory = tempfile::tempdir().unwrap();

        let mut dup_path_tar = Vec::new();
        let mut pax = pax_record("path", "safe.txt");
        pax.extend(pax_record("path", "../escape.txt"));
        append_raw_record(
            &mut dup_path_tar,
            tar::EntryType::XHeader,
            "PaxHeaders",
            &pax,
        );
        append_raw_record(
            &mut dup_path_tar,
            tar::EntryType::Regular,
            "fallback.txt",
            b"ok",
        );
        finish_raw_tar(&mut dup_path_tar);
        let tree_path = directory.path().join("dup_path.tar");
        std::fs::write(&tree_path, &dup_path_tar).unwrap();
        assert!(
            validate_tree(&tree_path, false)
                .unwrap_err()
                .to_string()
                .contains("Duplicate PAX path")
        );
        let seed = Seed {
            main_image: "localhost/phub-transfer-0:main".into(),
            services: BTreeMap::new(),
            build_hash: None,
            digest: "d".into(),
            retired: false,
        };
        assert!(
            validate_images(&tree_path, &seed)
                .unwrap_err()
                .to_string()
                .contains("Duplicate PAX path")
        );

        let mut dup_link_tar = Vec::new();
        let mut pax_link = pax_record("linkpath", "safe-target");
        pax_link.extend(pax_record("linkpath", "/etc/passwd"));
        append_raw_record(
            &mut dup_link_tar,
            tar::EntryType::XHeader,
            "PaxHeaders",
            &pax_link,
        );
        append_raw_record(&mut dup_link_tar, tar::EntryType::Symlink, "sym", b"");
        finish_raw_tar(&mut dup_link_tar);
        let link_path = directory.path().join("dup_link.tar");
        std::fs::write(&link_path, &dup_link_tar).unwrap();
        assert!(
            validate_tree(&link_path, false)
                .unwrap_err()
                .to_string()
                .contains("Duplicate PAX linkpath")
        );
    }

    #[test]
    fn validate_tree_rejects_gnu_and_pax_combined_headers() {
        let directory = tempfile::tempdir().unwrap();
        let mut mixed = Vec::new();
        append_raw_record(
            &mut mixed,
            tar::EntryType::GNULongName,
            "././@LongLink",
            b"safe.txt\0",
        );
        append_raw_record(
            &mut mixed,
            tar::EntryType::XHeader,
            "PaxHeaders",
            &pax_record("path", "other.txt"),
        );
        append_raw_record(&mut mixed, tar::EntryType::Regular, "short", b"hi");
        finish_raw_tar(&mut mixed);
        let path = directory.path().join("mixed.tar");
        std::fs::write(&path, &mixed).unwrap();
        assert!(
            validate_tree(&path, false)
                .unwrap_err()
                .to_string()
                .contains("Conflicting or duplicate PAX")
        );

        let mut global = Vec::new();
        append_raw_record(
            &mut global,
            tar::EntryType::XGlobalHeader,
            "pax_global_header",
            &pax_record("comment", "global"),
        );
        append_raw_record(&mut global, tar::EntryType::Regular, "file.txt", b"ok");
        finish_raw_tar(&mut global);
        let gpath = directory.path().join("global.tar");
        std::fs::write(&gpath, &global).unwrap();
        assert!(
            validate_tree(&gpath, false)
                .unwrap_err()
                .to_string()
                .contains("PAX global")
        );
    }
}
