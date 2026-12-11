//! Guest root password policy stored outside the mounted workspace and home.

use std::{fs, fs::File, io, path::PathBuf};

use sha_crypt::{Sha512Params, sha512_simple};
use sha2::{Digest, Sha256};

use super::Hub;
use crate::{
    error::{CoreError, invalid, io_error},
    registry::{ProjectEntry, write_bytes},
    runner::CommandRunner,
};

impl<R: CommandRunner> Hub<R> {
    /// Set or clear the root password immediately for a running container.
    ///
    /// # Errors
    /// Returns an error for invalid input or a registry, storage or guest update failure.
    /// [`CoreError::RootPolicyPublished`] means the saved policy is retried on the next project command.
    pub fn set_root_password(
        &self,
        entry: &ProjectEntry,
        password: Option<&str>,
    ) -> Result<(), CoreError> {
        let _lock = self.lock_project(entry)?;
        let hash = match password {
            Some(password) => {
                if password.is_empty()
                    || password.len() > 255
                    || password.chars().any(char::is_control)
                {
                    return Err(invalid(
                        "Use 1 to 255 bytes without control characters for the root password",
                    ));
                }
                let params = Sha512Params::new(100_000)
                    .map_err(|_| invalid("Invalid password hashing parameters"))?;
                sha512_simple(password, &params)
                    .map_err(|_| invalid("Could not hash root password"))?
            }
            None => "!".to_owned(),
        };
        self.write_root_hash(entry, &hash)?;
        (|| {
            if self.meta(entry)?.is_some()
                && let Some(container) = self.inspect(entry)?
                && container.state.status == "running"
            {
                self.bootstrap_user(entry, &self.host()?, &container.id, false, |_| {})?;
            }
            Ok(())
        })()
        .map_err(|source| CoreError::RootPolicyPublished {
            source: Box::new(source),
        })
    }

    /// Whether the project requires a password for container root access.
    ///
    /// # Errors
    /// Returns an error if the registration or private policy cannot be read.
    pub fn has_root_password(&self, entry: &ProjectEntry) -> Result<bool, CoreError> {
        self.check_registered(entry)?;
        let path = self.root_policy_path(entry);
        match fs::read_to_string(&path) {
            Ok(state) => Ok(state != "!\n"),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(io_error("Read root password policy", &path, err)),
        }
    }

    pub(super) fn write_root_hash(
        &self,
        entry: &ProjectEntry,
        hash: &str,
    ) -> Result<(), CoreError> {
        if hash != "!" {
            let (salt, digest) = hash
                .strip_prefix("$6$rounds=100000$")
                .and_then(|tail| tail.split_once('$'))
                .ok_or_else(|| invalid("Invalid container root password hash"))?;
            if salt.len() != 16
                || digest.len() != 86
                || !salt
                    .bytes()
                    .chain(digest.bytes())
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'/' | b'.'))
            {
                return Err(invalid("Invalid container root password hash"));
            }
        }
        write_bytes(
            &self.root_policy_path(entry),
            format!("{hash}\n").as_bytes(),
            0o600,
        )
    }

    pub(super) fn root_policy_file(&self, entry: &ProjectEntry) -> Result<Option<File>, CoreError> {
        let path = self.root_policy_path(entry);
        match File::open(&path) {
            Ok(file) => Ok(Some(file)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(io_error("Open root password policy", &path, err)),
        }
    }

    pub(super) fn delete_root_policy(&self, entry: &ProjectEntry) -> Result<(), CoreError> {
        let path = self.root_policy_path(entry);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(io_error("Remove root password policy", &path, err)),
        }
    }

    fn root_policy_digest(&self, entry: &ProjectEntry) -> Result<Option<String>, CoreError> {
        let path = self.root_policy_path(entry);
        match fs::read(&path) {
            Ok(state) => Ok(Some(format!("{:x}", Sha256::digest(state)))),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(io_error("Read root password policy", &path, err)),
        }
    }

    fn check_applied_policy(&self, entry: &ProjectEntry, record: bool) -> Result<(), CoreError> {
        let Some(digest) = self.root_policy_digest(entry)? else {
            return Ok(());
        };
        let path = self.env_dir(entry).join("root-policy.applied");
        match fs::read_to_string(&path) {
            Ok(applied) if applied == digest => return Ok(()),
            Err(err) if err.kind() != io::ErrorKind::NotFound => {
                return Err(io_error("Read applied root policy", &path, err));
            }
            _ => (),
        }
        if record {
            return write_bytes(&path, digest.as_bytes(), 0o600);
        }
        Err(invalid(
            "Run phub shell to apply the saved root password before taking a snapshot or exporting.",
        ))
    }

    pub(super) fn record_applied_root_policy(&self, entry: &ProjectEntry) -> Result<(), CoreError> {
        self.check_applied_policy(entry, true)
    }

    pub(super) fn require_applied_root_policy(
        &self,
        entry: &ProjectEntry,
    ) -> Result<(), CoreError> {
        self.check_applied_policy(entry, false)
    }

    fn root_policy_path(&self, entry: &ProjectEntry) -> PathBuf {
        self.data.join(format!("root-{}.crypt", entry.id))
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::MetadataExt;

    use super::*;
    use crate::{lifecycle::RegisterOptions, runner::SystemRunner};

    #[test]
    fn password_is_private_and_clear_overrides_an_imported_policy() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("private");
        let hub = Hub::with_runner(SystemRunner, temp.path(), &data).unwrap();
        let entry = hub
            .create(
                "dev",
                &temp.path().join("dev"),
                &RegisterOptions::default(),
                |_| {},
            )
            .unwrap();
        assert!(!hub.has_root_password(&entry).unwrap());
        assert!(hub.set_root_password(&entry, Some("bad\nvalue")).is_err());
        hub.set_root_password(&entry, Some("test password"))
            .unwrap();
        assert!(hub.has_root_password(&entry).unwrap());
        let path = hub.root_policy_path(&entry);
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        let state = fs::read_to_string(&path).unwrap();
        assert!(sha_crypt::sha512_check("test password", state.trim_end()).is_ok());
        let env = hub.env_dir(&entry);
        fs::create_dir_all(&env).unwrap();
        fs::write(env.join("meta.json"), "invalid json").unwrap();
        assert!(matches!(
            hub.set_root_password(&entry, None),
            Err(CoreError::RootPolicyPublished { source }) if matches!(*source, CoreError::Json { .. })
        ));
        assert!(!hub.has_root_password(&entry).unwrap());
        assert_eq!(fs::read_to_string(path).unwrap(), "!\n");
    }
}
