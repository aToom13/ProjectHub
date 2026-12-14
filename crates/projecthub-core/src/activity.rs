//! Read per-process socket ownership for running ProjectHub containers.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
};

use serde::{Deserialize, Serialize};

use crate::{
    error::{CoreError, invalid, io_error},
    lifecycle::Hub,
    podman_spec::strings,
    runner::CommandRunner,
};

/// A socket bound by a project process, with its container and command name.
#[derive(Debug, PartialOrd, Ord, PartialEq, Eq, Serialize)]
pub struct Listener {
    /// Main environment or sidecar name.
    pub service: String,
    /// Process command name from Podman.
    pub process: String,
    /// Network protocol.
    pub protocol: &'static str,
    /// Local address in the container network namespace.
    pub address: SocketAddr,
}

/// An actual Podman port mapping and whether its guest port has a listener.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct PublishedPort {
    /// Host bind address.
    pub host: SocketAddr,
    /// Container-side port.
    pub guest: u16,
    /// Transport protocol.
    pub protocol: String,
    /// Whether a project process is listening on the mapped guest port.
    pub listening: bool,
}

/// Observed state of a configured lifecycle task.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct TaskActivity {
    /// The task's configuration key.
    pub name: String,
    /// Description of its trigger.
    pub schedule: String,
    /// Most recent status exposed by the task supervisor.
    pub state: String,
}

/// Live runtime details for one selected project.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct RuntimeActivity {
    /// Whether the running environment shares the host's network namespace.
    pub host_network: bool,
    /// TCP listening sockets and bound UDP sockets.
    pub listeners: Vec<Listener>,
    /// Published ports on the running project.
    pub published: Vec<PublishedPort>,
    /// Lifecycle and scheduled commands.
    pub tasks: Vec<TaskActivity>,
    /// Saved configuration differs from a runtime that has or needs tasks.
    pub tasks_need_apply: bool,
    /// Errors or partial observations.
    pub notes: Vec<String>,
}

/// Format an HTTP URL for a project socket, substituting loopback for wildcard binds.
pub fn local_http_url(mut address: SocketAddr) -> String {
    match address.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => address.set_ip(Ipv4Addr::LOCALHOST.into()),
        IpAddr::V6(ip) if ip.is_unspecified() => address.set_ip(Ipv6Addr::LOCALHOST.into()),
        _ => {}
    }
    format!("http://{address}/")
}

#[derive(Deserialize)]
pub(crate) struct PortMapping {
    #[serde(default)]
    host_ip: String,
    container_port: u16,
    #[serde(default)]
    host_port: u16,
    protocol: String,
    #[serde(default = "one")]
    range: u16,
}

const fn one() -> u16 {
    1
}

impl PortMapping {
    pub(crate) fn published(&self, listeners: &[Listener]) -> impl Iterator<Item = PublishedPort> {
        let address = self.host_ip.parse::<IpAddr>().ok();
        (0..self.range).filter_map(move |offset| {
            let host = self.host_port.checked_add(offset)?;
            let guest = self.container_port.checked_add(offset)?;
            (self.host_port > 0).then_some(PublishedPort {
                host: SocketAddr::new(address?, host),
                guest,
                protocol: self.protocol.clone(),
                listening: listeners.iter().any(|listener| {
                    listener.address.port() == guest
                        && listener.protocol == self.protocol
                        && !listener.address.ip().is_loopback()
                }),
            })
        })
    }
}

impl<R: CommandRunner> Hub<R> {
    pub(super) fn listeners(&self, id: &str, service: &str) -> Result<Vec<Listener>, CoreError> {
        let top = self
            .capture(&strings(["top", id, "hpid", "comm"]))?
            .checked("Read project processes")?;
        let processes = top
            .stdout
            .lines()
            .skip(1)
            .filter_map(|line| {
                let (pid, name) = line.trim_start().split_once(char::is_whitespace)?;
                let pid = pid.parse::<u32>().ok()?;
                (pid > 0).then_some((pid, name.trim()))
            })
            .collect::<Vec<_>>();
        let Some(&(pid, _)) = processes.first() else {
            return Ok(Vec::new());
        };
        let mut sockets = BTreeMap::new();
        for (file, protocol) in [
            ("tcp", "tcp"),
            ("tcp6", "tcp"),
            ("udp", "udp"),
            ("udp6", "udp"),
        ] {
            let path = format!("/proc/{pid}/net/{file}");
            let table = match fs::read_to_string(&path) {
                Ok(table) => table,
                Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                    self.capture(&strings(["unshare", "cat", &path]))?
                        .checked("Read container socket table")?
                        .stdout
                }
                // IPv6 can be disabled in the kernel.
                Err(err) if err.kind() == io::ErrorKind::NotFound && file.ends_with('6') => {
                    continue;
                }
                Err(err) => {
                    return Err(io_error("Read container socket table", path.as_ref(), err));
                }
            };
            for (inode, address) in socket_table(&table, protocol) {
                sockets.insert(inode, (protocol, address));
            }
        }
        let mut listeners = BTreeSet::new();
        let mut restricted = Vec::new();
        for &(pid, name) in &processes {
            match socket_links(pid, &sockets) {
                Ok(owned) => {
                    for (protocol, address) in owned {
                        listeners.insert(listener(service, name, protocol, address));
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                    restricted.push((pid, name))
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(io_error(
                        "Read project process sockets",
                        "/proc".as_ref(),
                        err,
                    ));
                }
            }
        }
        if !restricted.is_empty() {
            // The rootless user namespace can read descriptors owned by mapped guest users.
            let mut args = strings([
                "unshare",
                "sh",
                "-c",
                r#"
for pid do
    printf 'pid %s\n' "$pid"
    if [ -d "/proc/$pid" ]; then
        test -r "/proc/$pid/fd" && test -x "/proc/$pid/fd" || exit 1
        readlink /proc/"$pid"/fd/* 2>/dev/null || :
    fi
done
"#,
                "phub-sockets",
            ])
            .to_vec();
            args.extend(restricted.iter().map(|(pid, _)| pid.to_string()));
            let output = self
                .capture(&args)?
                .checked("Read mapped project process sockets")?;
            let mut name = None;
            for line in output.stdout.lines() {
                if let Some(pid) = line.strip_prefix("pid ") {
                    let pid = pid
                        .parse::<u32>()
                        .map_err(|_| invalid("Invalid project process ID"))?;
                    name = restricted
                        .iter()
                        .find_map(|&(known, comm)| (pid == known).then_some(comm));
                } else if let Some(name) = name
                    && let Some((protocol, address)) =
                        socket_inode(line).and_then(|inode| sockets.get(&inode))
                {
                    listeners.insert(listener(service, name, protocol, *address));
                }
            }
        }
        Ok(listeners.into_iter().collect())
    }
}

fn listener(service: &str, process: &str, protocol: &'static str, address: SocketAddr) -> Listener {
    Listener {
        service: service.into(),
        process: process.chars().filter(|c| !c.is_control()).collect(),
        protocol,
        address,
    }
}

fn socket_links(
    pid: u32,
    table: &BTreeMap<u64, (&'static str, SocketAddr)>,
) -> io::Result<Vec<(&'static str, SocketAddr)>> {
    let mut sockets = Vec::new();
    for entry in fs::read_dir(format!("/proc/{pid}/fd"))? {
        match fs::read_link(entry?.path()) {
            Ok(target) => {
                if let Some(socket) =
                    socket_inode(&target.to_string_lossy()).and_then(|inode| table.get(&inode))
                {
                    sockets.push(*socket);
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    Ok(sockets)
}

fn socket_inode(target: &str) -> Option<u64> {
    target
        .strip_prefix("socket:[")?
        .strip_suffix(']')?
        .parse()
        .ok()
}

fn socket_table(table: &str, protocol: &str) -> impl Iterator<Item = (u64, SocketAddr)> {
    table.lines().skip(1).filter_map(move |line| {
        let mut fields = line.split_whitespace();
        let addr = fields.nth(1)?;
        let peer = fields.next()?;
        let state = fields.next()?;
        if (protocol == "tcp" && state != "0A") || (protocol == "udp" && !peer.ends_with(":0000")) {
            return None;
        }
        let inode = fields.nth(5)?.parse().ok()?;
        let (host, port) = addr.split_once(':')?;
        let port = u16::from_str_radix(port, 16).ok()?;
        let ip = match host.len() {
            8 => IpAddr::V4(Ipv4Addr::from(
                u32::from_str_radix(host, 16).ok()?.to_ne_bytes(),
            )),
            32 if host.is_ascii() => {
                let mut bytes = [0; 16];
                for (index, slice) in bytes.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let word = u32::from_str_radix(&host[index * 8..(index + 1) * 8], 16).ok()?;
                    slice.copy_from_slice(&word.to_ne_bytes());
                }
                IpAddr::V6(Ipv6Addr::from(bytes))
            }
            _ => return None,
        };
        Some((inode, SocketAddr::new(ip, port)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_table_keeps_bound_ports_and_excludes_tcp_connections() {
        let sample = "\n 0: 0100007F:4E91 00000000:0000 0A 0:0 0:0 0 1000 0 100\n 1: 0100007F:4E92 0100007F:0123 01 0:0 0:0 0 1000 0 101";
        let found = socket_table(sample, "tcp").collect::<Vec<_>>();
        assert_eq!(found, vec![(100, "127.0.0.1:20113".parse().unwrap())]);
    }
}
