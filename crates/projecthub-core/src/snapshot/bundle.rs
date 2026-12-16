//! Compressed project archive manifest, hashing and bundle I/O.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, Read},
    path::Path,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{ACLS_PART, PIECES, Seed, open};
use crate::error::{CoreError, invalid, io_error};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Bundle {
    pub(super) version: u32,
    pub(super) transfer: String,
    pub(super) seed: Seed,
    pub(super) files: BTreeMap<String, Part>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Part {
    pub(super) size: u64,
    pub(super) sha256: String,
}

pub(super) fn hash_file(path: &Path) -> Result<Part, CoreError> {
    let mut file = open(path)?;
    let mut sha256 = Sha256::new();
    let size =
        io::copy(&mut file, &mut sha256).map_err(|err| io_error("Read and hash", path, err))?;
    Ok(Part {
        size,
        sha256: format!("{:x}", sha256.finalize()),
    })
}

pub(super) fn write_bundle(
    stage: &Path,
    output: &Path,
    manifest: &Bundle,
) -> Result<(), CoreError> {
    let parent = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut outfile = tempfile::NamedTempFile::new_in(parent)
        .map_err(|err| io_error("Create temporary archive for", output, err))?;
    let archive_err = |err| io_error("Write compressed archive", output, err);
    let mut compressor =
        zstd::stream::write::Encoder::new(outfile.as_file_mut(), 3).map_err(archive_err)?;
    compressor.include_checksum(true).map_err(archive_err)?;
    let mut tar = tar::Builder::new(compressor);
    let serialized = serde_json::to_vec(manifest).map_err(|source| CoreError::Json {
        path: output.to_owned(),
        source,
    })?;
    let mut header = tar::Header::new_gnu();
    header.set_size(serialized.len() as u64);
    header.set_mode(0o600);
    tar.append_data(&mut header, "manifest.json", serialized.as_slice())
        .map_err(archive_err)?;
    for name in manifest.files.keys() {
        tar.append_path_with_name(stage.join(name), name)
            .map_err(archive_err)?;
    }
    tar.into_inner()
        .map_err(archive_err)?
        .finish()
        .map_err(archive_err)?;
    outfile.as_file().sync_all().map_err(archive_err)?;
    outfile
        .persist_noclobber(output)
        .map_err(|err| io_error("Install archive at", output, err.error))?;
    Ok(())
}

pub(super) fn read_bundle(path: &Path, stage: &Path) -> Result<Bundle, CoreError> {
    let archive_err = |err| io_error("Read compressed archive", path, err);
    let decoder = zstd::stream::read::Decoder::new(open(path)?).map_err(archive_err)?;
    let mut tar = tar::Archive::new(decoder);
    let mut entries = tar.entries().map_err(archive_err)?;
    let entry = entries
        .next()
        .transpose()
        .map_err(archive_err)?
        .ok_or_else(|| invalid("Archive contains no manifest"))?;
    if !entry.header().entry_type().is_file()
        || entry.path().map_err(archive_err)?.as_ref() != Path::new("manifest.json")
        || entry.size() > 256 * 1024
    {
        return Err(invalid("Archive must begin with a valid manifest.json"));
    }
    let manifest: Bundle = serde_json::from_reader(entry).map_err(|source| CoreError::Json {
        path: path.to_owned(),
        source,
    })?;
    validate_manifest(&manifest)?;
    let mut found = BTreeSet::new();
    for item in entries {
        let mut item = item.map_err(archive_err)?;
        let name = item
            .path()
            .map_err(archive_err)?
            .to_str()
            .ok_or_else(|| invalid("Invalid archive member name"))?
            .to_owned();
        let part = manifest
            .files
            .get(&name)
            .ok_or_else(|| invalid(format!("Unexpected archive member {name:?}")))?;
        if !found.insert(name.clone())
            || !item.header().entry_type().is_file()
            || item.size() != part.size
        {
            return Err(invalid(format!("Invalid archive member {name:?}")));
        }
        let dest = stage.join(&name);
        let mut file =
            File::create_new(&dest).map_err(|err| io_error("Stage archive member", &dest, err))?;
        io::copy(&mut item, &mut file).map_err(archive_err)?;
        let actual = hash_file(&dest)?;
        if actual.size != part.size || actual.sha256 != part.sha256 {
            return Err(invalid(format!("Checksum mismatch in {name}")));
        }
    }
    if found.len() != manifest.files.len() {
        return Err(invalid("Archive is missing a required member"));
    }
    // Consume the frame checksum and reject data appended after the tar terminator.
    let mut tail = tar.into_inner();
    let mut buffer = [0; 8192];
    loop {
        let read = tail.read(&mut buffer).map_err(archive_err)?;
        if read == 0 {
            break;
        }
        if buffer[..read].iter().any(|byte| *byte != 0) {
            return Err(invalid("Unexpected data after the archive"));
        }
    }
    Ok(manifest)
}

fn validate_manifest(manifest: &Bundle) -> Result<(), CoreError> {
    let transfer = &manifest.transfer;
    let file_count = match manifest.version {
        1 => PIECES.len(),
        2 if manifest.files.contains_key(ACLS_PART) => PIECES.len() + 1,
        _ => return Err(invalid("Unsupported ProjectHub archive version")),
    };
    if manifest.seed.retired
        || transfer.len() != 32
        || !transfer.bytes().all(|c| c.is_ascii_hexdigit())
        || manifest.seed.main_image != super::transfer_image(transfer, "main")
        || manifest.files.len() != file_count
        || PIECES
            .iter()
            .any(|name| !manifest.files.contains_key(*name))
    {
        return Err(invalid("Invalid ProjectHub export manifest"));
    }
    for (name, image) in &manifest.seed.services {
        crate::config::validate_name(name)?;
        if *image != super::transfer_image(transfer, &format!("service-{name}")) {
            return Err(invalid("Invalid archived sidecar image reference"));
        }
    }
    Ok(())
}
