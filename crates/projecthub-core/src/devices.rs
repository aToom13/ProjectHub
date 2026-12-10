//! Linux device discovery and stable YAML attachments.

use std::{
    fs, io,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
};

use super::Hub;
use crate::{
    config::{CONFIG_FILE, ProjectConfig},
    error::{CoreError, invalid, io_error},
    registry::{ProjectEntry, write_bytes_if_unchanged},
    runner::CommandRunner,
};

/// A device the host can pass through to a project.
#[derive(Debug)]
pub struct Device {
    /// Stable path when the kernel or udev provides one.
    pub path: PathBuf,
    /// The active kernel device node.
    pub target: PathBuf,
    /// Device category shown in the catalog.
    pub kind: &'static str,
    /// Manufacturer, product or device name from sysfs.
    pub description: String,
    /// Whether the current user has read and write permissions.
    pub accessible: bool,
}

/// Discover serial ports, cameras, game controllers, HID and raw USB nodes.
///
/// # Errors
/// Returns an I/O error if an existing device directory cannot be enumerated.
pub fn scan() -> Result<Vec<Device>, CoreError> {
    scan_at(Path::new("/dev"), Path::new("/sys"))
}

fn scan_at(dev: &Path, sys: &Path) -> Result<Vec<Device>, CoreError> {
    let mut devices = Vec::new();
    for (dir, prefix, kind) in [
        ("serial/by-id", "", "Serial"),
        ("", "ttyUSB", "Serial"),
        ("", "ttyACM", "Serial"),
        ("", "video", "Camera"),
        ("input", "js", "Joystick"),
        ("", "hidraw", "HID"),
    ] {
        for path in children(&dev.join(dir))? {
            if path
                .file_name()
                .is_some_and(|name| name.as_encoded_bytes().starts_with(prefix.as_bytes()))
                && let Some(device) = describe(path, kind, sys)
                && (dir == "serial/by-id"
                    || !devices
                        .iter()
                        .any(|other: &Device| other.target == device.target))
            {
                devices.push(device);
            }
        }
    }
    for bus in children(&dev.join("bus/usb"))? {
        for path in children(&bus)? {
            if let Some(device) = describe(path, "USB", sys) {
                devices.push(device);
            }
        }
    }
    devices.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(devices)
}

fn children(path: &Path) -> Result<Vec<PathBuf>, CoreError> {
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(io_error("Read device directory", path, err)),
    };
    entries
        .map(|entry| {
            entry
                .map(|entry| entry.path())
                .map_err(|err| io_error("Read device entry", path, err))
        })
        .collect()
}

fn describe(path: PathBuf, kind: &'static str, sys: &Path) -> Option<Device> {
    let target = path.canonicalize().ok()?;
    let metadata = fs::metadata(&target).ok()?;
    if !metadata.file_type().is_char_device() {
        return None;
    }
    let node = target.file_name()?;
    let rdev = metadata.rdev();
    let class = match kind {
        "Serial" => Some("tty"),
        "Camera" => Some("video4linux"),
        "Joystick" => Some("input"),
        "HID" => Some("hidraw"),
        _ => None,
    };
    let info = class
        .map(|class| sys.join("class").join(class).join(node))
        .filter(|path| path.exists())
        .unwrap_or_else(|| {
            sys.join("dev/char").join(format!(
                "{}:{}",
                rustix::fs::major(rdev),
                rustix::fs::minor(rdev)
            ))
        });
    let mut description = attribute(&info, "name").unwrap_or_default();
    if let Ok(real) = info.canonicalize() {
        for parent in real
            .ancestors()
            .take_while(|parent| parent.starts_with(sys))
        {
            if let (Some(vendor), Some(product)) = (
                attribute(parent, "idVendor"),
                attribute(parent, "idProduct"),
            ) {
                let label = [
                    attribute(parent, "manufacturer"),
                    attribute(parent, "product"),
                    Some(format!("{vendor}:{product}")),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ");
                if description.is_empty() {
                    description = label;
                } else {
                    description.push_str(&format!(" ({label})"));
                }
                break;
            }
        }
    }
    let accessible = rustix::fs::access(
        &path,
        rustix::fs::Access::READ_OK | rustix::fs::Access::WRITE_OK,
    )
    .is_ok();
    Some(Device {
        path,
        target,
        kind,
        description,
        accessible,
    })
}

fn attribute(path: &Path, name: &str) -> Option<String> {
    let value = fs::read_to_string(path.join(name)).ok()?;
    let value: String = value.trim().chars().filter(|c| !c.is_control()).collect();
    (!value.is_empty()).then_some(value)
}

impl<R: CommandRunner> Hub<R> {
    /// Add a discovered device to the desired configuration and return its saved path.
    ///
    /// # Errors
    /// Fails if the device is unavailable, inaccessible or the configuration cannot be updated.
    pub fn attach_device(
        &self,
        entry: &ProjectEntry,
        path: &Path,
        notify: impl Fn(&str),
    ) -> Result<PathBuf, CoreError> {
        let _lock = self.lock_project(entry)?;
        let config = self.load_config(entry)?;
        let devices = scan()?;
        let device = devices
            .into_iter()
            .find(|device| device.path == path || device.target == path)
            .ok_or_else(|| {
                invalid(format!(
                    "No supported device at {}; run phub devices scan",
                    path.display()
                ))
            })?;
        if device.kind == "USB" {
            return Err(invalid(
                "Raw USB addresses can change after reconnecting. Enable capabilities.usb_bus in projecthub.yaml for libusb access, or attach a stable serial, video or HID path.",
            ));
        }
        if !device.accessible {
            return Err(invalid(format!(
                "No read/write access to {}; check device permissions or group membership",
                device.path.display()
            )));
        }
        if !config.devices.contains(&device.path) {
            edit_devices(entry, &config.devices, &device.path, true, notify)?;
        }
        Ok(device.path)
    }

    /// Remove the exact configured path, including when the device is disconnected.
    ///
    /// # Errors
    /// Returns errors reading or updating the project configuration.
    pub fn detach_device(
        &self,
        entry: &ProjectEntry,
        path: &Path,
        notify: impl Fn(&str),
    ) -> Result<bool, CoreError> {
        let _lock = self.lock_project(entry)?;
        let config = self.load_config(entry)?;
        if !config.devices.iter().any(|device| device == path) {
            return Ok(false);
        }
        edit_devices(entry, &config.devices, path, false, notify)?;
        Ok(true)
    }
}

fn edit_devices(
    entry: &ProjectEntry,
    devices: &[PathBuf],
    device: &Path,
    attach: bool,
    notify: impl Fn(&str),
) -> Result<(), CoreError> {
    let path = entry.workspace_path.join(CONFIG_FILE);
    let meta = fs::symlink_metadata(&path)
        .map_err(|err| io_error("Inspect device configuration at", &path, err))?;
    if !meta.is_file() {
        return Err(invalid(
            "Device editing requires a regular projecthub.yaml file",
        ));
    }
    let source = fs::read_to_string(&path).map_err(|err| io_error("Read", &path, err))?;
    let parse = |source: &str| {
        serde_yaml_ng::from_str::<ProjectConfig>(source).map_err(|source| CoreError::Yaml {
            path: path.clone(),
            source,
        })
    };
    let mut expected = parse(&source)?;
    if expected.name != entry.name || expected.devices != devices {
        return Err(invalid(
            "projecthub.yaml changed while editing devices; retry the command",
        ));
    }
    let device_text = device
        .to_str()
        .ok_or_else(|| invalid("Device path must be UTF-8"))?;
    let doc: yaml_edit::Document = source
        .parse()
        .map_err(|err| invalid(format!("Could not edit {}: {err}", path.display())))?;
    let mapping = doc
        .as_mapping()
        .ok_or_else(|| invalid("projecthub.yaml must be a mapping"))?;
    if attach {
        expected.devices.push(device.to_owned());
    } else {
        expected.devices.retain(|item| item != device);
    }
    if let Some(sequence) = mapping.get_sequence("devices")
        && !expected.devices.is_empty()
    {
        if attach {
            sequence.push(device_text);
        } else {
            for (index, existing) in devices.iter().enumerate().rev() {
                if existing == device {
                    sequence.remove(index);
                }
            }
        }
    } else {
        let values = expected
            .devices
            .iter()
            .map(|path| {
                let path = path
                    .to_str()
                    .ok_or_else(|| invalid("Device path must be UTF-8"))?;
                Ok(yaml_edit::YamlValue::scalar(path))
            })
            .collect::<Result<Vec<_>, CoreError>>()?;
        mapping.set("devices", yaml_edit::YamlValue::Sequence(values));
    }
    let edited = doc.to_string();
    let actual = parse(&edited)?;
    actual.validate()?;
    if actual.digest()? != expected.digest()?
        || actual.name != expected.name
        || actual.template != expected.template
    {
        return Err(invalid(
            "Could not preserve the other YAML settings; edit devices by hand",
        ));
    }
    if let Some(backup) =
        write_bytes_if_unchanged(&path, edited.as_bytes(), meta.mode() & 0o777, Some(&source))?
    {
        notify(&format!(
            "Previous project configuration preserved at {}",
            backup.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn device_edits_keep_yaml_comments_settings_and_file_mode() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(CONFIG_FILE);
        fs::write(&path, "# project notes\nversion: 1\nname: robot\nimage: ubuntu\n# pass-through devices\ndevices: [] # add below\nenv: {MODE: audit}\n").unwrap();
        let config = ProjectConfig::load(temp.path()).unwrap();
        let entry = ProjectEntry::new(&config, temp.path().to_owned(), &[]).unwrap();
        let camera = Path::new("/dev/video0");
        edit_devices(&entry, &[], camera, true, |_| {}).unwrap();
        assert!(edit_devices(&entry, &[], camera, true, |_| {}).is_err());
        let updated = ProjectConfig::load(temp.path()).unwrap();
        assert_eq!(updated.devices, [camera]);
        edit_devices(&entry, &updated.devices, camera, false, |_| {}).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("# project notes") && text.contains("# pass-through devices"));
        assert!(text.contains("env: {MODE: audit}"));
        assert!(ProjectConfig::load(temp.path()).unwrap().devices.is_empty());
    }

    #[test]
    fn resolves_by_id_links_with_usb_identity_from_sysfs() {
        let fixture = tempfile::tempdir().unwrap();
        let dev = fixture.path().join("dev");
        let sys = fixture.path().join("sys");
        let serial = dev.join("serial/by-id");
        let usb = sys.join("devices/usb1/1-2");
        fs::create_dir_all(&serial).unwrap();
        fs::create_dir_all(usb.join("tty/ttyUSB0")).unwrap();
        fs::create_dir_all(sys.join("class/tty")).unwrap();
        symlink("/dev/null", dev.join("ttyUSB0")).unwrap();
        symlink("../../ttyUSB0", serial.join("usb-test-lidar")).unwrap();
        symlink(
            "../../devices/usb1/1-2/tty/ttyUSB0",
            sys.join("class/tty/null"),
        )
        .unwrap();
        fs::write(usb.join("idVendor"), "10c4\n").unwrap();
        fs::write(usb.join("idProduct"), "ea60\n").unwrap();
        fs::write(usb.join("manufacturer"), "Fixture Labs\n").unwrap();
        let scan = scan_at(&dev, &sys).unwrap();
        assert_eq!(scan.len(), 1);
        assert_eq!(scan[0].path, serial.join("usb-test-lidar"));
        assert_eq!(scan[0].target, Path::new("/dev/null"));
        assert_eq!(scan[0].description, "Fixture Labs 10c4:ea60");
    }
}
