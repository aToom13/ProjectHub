//! Podman sidecars and project-owned service data.

use std::{collections::BTreeMap, path::Path};

use serde::Deserialize;

use super::{Hub, Seed, parse_output};
use crate::{
    config::{NetworkMode, ProjectConfig, Service, valid_data_path},
    error::{CoreError, after_recovery, invalid},
    podman_spec::{mount_path, strings},
    registry::{ProjectEntry, private_dir},
    runner::CommandRunner,
};

impl<R: CommandRunner> Hub<R> {
    pub(super) fn prepare_service_images(
        &self,
        config: &ProjectConfig,
        seed: Option<&Seed>,
        notify: &impl Fn(&str),
    ) -> Result<(), CoreError> {
        for (name, service) in &config.services {
            let image = service_image(name, service, seed);
            self.ensure_image(image, notify)?;
            if service.data_volume {
                self.service_data_path(service, image)?;
            }
        }
        Ok(())
    }

    pub(super) fn create_pod(
        &self,
        entry: &ProjectEntry,
        config: &ProjectConfig,
        seed: Option<&Seed>,
    ) -> Result<Option<String>, CoreError> {
        if config.services.is_empty() {
            return Ok(None);
        }
        let alternate = self.meta(entry)?.is_some_and(|meta| meta.alternate);
        let name = pod_name(entry, alternate);
        let owner = format!("projecthub.id={}", entry.id);
        let network = match config.capabilities.network {
            NetworkMode::Host => "--network=host",
            NetworkMode::Isolated => "--network=bridge",
        };
        let mut args = strings([
            "pod",
            "create",
            "--name",
            &name,
            "--share=net",
            "--userns=keep-id",
            network,
            "--label",
            "managed-by=projecthub",
            "--label",
            &owner,
        ])
        .to_vec();
        args.extend(crate::podman_spec::published_ports(config));
        let output = self.capture(&args)?.checked("Create project pod")?;
        let pod = output.stdout.trim();
        if pod.is_empty() {
            return Err(invalid("Podman did not return a project pod ID"));
        }
        for (service_name, service) in &config.services {
            let created = self
                .service_args(
                    entry,
                    pod,
                    &format!("{}{service_name}", service_prefix(entry, alternate)),
                    service_name,
                    service,
                    service_image(service_name, service, seed),
                )
                .and_then(|args| self.capture(&args))
                .and_then(|out| out.checked("Create project sidecar"));
            if let Err(err) = created {
                return after_recovery(Err(err), self.remove_pod(entry));
            }
        }
        Ok(Some(pod.to_owned()))
    }

    fn service_args(
        &self,
        entry: &ProjectEntry,
        pod: &str,
        container_name: &str,
        name: &str,
        service: &Service,
        image: &str,
    ) -> Result<Vec<String>, CoreError> {
        let mut args = strings([
            "create",
            "--pod",
            pod,
            "--name",
            container_name,
            "--label",
            "managed-by=projecthub",
            "--label",
            &format!("projecthub.id={}", entry.id),
            "--image-volume=ignore",
            "--pull=never",
        ])
        .to_vec();
        for (key, value) in &service.env {
            args.extend(strings(["--env", &format!("{key}={value}")]));
        }
        if service.data_volume {
            let target = self.service_data_path(service, image)?;
            let volumes = self.env_dir(entry).join("volumes");
            private_dir(&volumes)?;
            let source = volumes.join(name);
            // Keep the host-owned parent stable when a service changes the data owner.
            private_dir(&source)?;
            let source = source.join("data");
            match std::fs::create_dir(&source) {
                Ok(()) => {}
                Err(err)
                    if err.kind() == std::io::ErrorKind::AlreadyExists
                        && std::fs::symlink_metadata(&source).is_ok_and(|meta| meta.is_dir()) => {}
                Err(err) => {
                    return Err(crate::error::io_error(
                        "Create service volume",
                        &source,
                        err,
                    ));
                }
            }
            args.extend(strings([
                "--volume",
                &format!("{}:{target}", mount_path(&source)?),
            ]));
        }
        if let Some(entrypoint) = &service.entrypoint {
            args.extend(strings([
                "--entrypoint",
                &serde_json::to_string(entrypoint)
                    .map_err(|err| invalid(format!("Encode service entrypoint: {err}")))?,
            ]));
        }
        args.extend(strings(["--", image]));
        args.extend(service.command.iter().cloned());
        Ok(args)
    }

    fn service_data_path(&self, service: &Service, image: &str) -> Result<String, CoreError> {
        if let Some(path) = &service.data_path {
            return Ok(mount_path(path)?.to_owned());
        }
        let output = self
            .capture(&strings([
                "image",
                "inspect",
                "--format",
                "{{json .Config.Volumes}}",
                "--",
                image,
            ]))?
            .checked("Inspect sidecar data directories")?;
        let volumes: Option<BTreeMap<String, serde_json::Value>> =
            parse_output(output.stdout.trim(), "podman image inspect volumes")?;
        if let Some(volumes) = volumes
            && volumes.len() == 1
            && let Some((path, _)) = volumes.into_iter().next()
            && valid_data_path(Path::new(&path))
        {
            return Ok(path);
        }
        Err(invalid(format!(
            "Set data_path for service image {} with no single declared data volume",
            service.image
        )))
    }

    pub(super) fn pod_id(&self, entry: &ProjectEntry) -> Result<Option<String>, CoreError> {
        Ok(self.inspect_pod(entry)?.map(|pod| pod.id))
    }

    pub(super) fn pod_running_members(
        &self,
        entry: &ProjectEntry,
    ) -> Result<(String, Vec<String>), CoreError> {
        let pod = self
            .inspect_pod(entry)?
            .ok_or_else(|| invalid("Project pod is missing; run phub apply"))?;
        let mut running = Vec::new();
        for member in pod.containers {
            match member.state.as_str() {
                "running" => running.push(member.id),
                "created" | "initialized" | "configured" | "exited" | "stopped" => {}
                _ => {
                    return Err(invalid(
                        "Project pod has a paused or transitional container. Stop it before exporting.",
                    ));
                }
            }
        }
        // Start the network namespace owner before its dependent containers.
        running.sort_by_key(|id| id != &pod.infra_container_id);
        Ok((pod.id, running))
    }

    fn inspect_pod(&self, entry: &ProjectEntry) -> Result<Option<Pod>, CoreError> {
        let alternate = self.meta(entry)?.is_some_and(|meta| meta.alternate);
        self.inspect_pod_slot(entry, alternate)
    }

    fn inspect_pod_slot(
        &self,
        entry: &ProjectEntry,
        alternate: bool,
    ) -> Result<Option<Pod>, CoreError> {
        let name = pod_name(entry, alternate);
        let output = self.capture(&strings(["pod", "exists", &name]))?;
        if output.exit_code == 1 {
            return Ok(None);
        }
        output.checked("Check project pod")?;
        let output = self
            .capture(&strings([
                "pod",
                "inspect",
                "--format",
                "{{json .}}",
                &name,
            ]))?
            .checked("Inspect project pod")?;
        let pod: Pod = parse_output(output.stdout.trim(), "podman pod inspect")?;
        if pod.labels.get("managed-by").map(String::as_str) != Some("projecthub")
            || pod.labels.get("projecthub.id") != Some(&entry.id)
            || pod.id.is_empty()
        {
            return Err(invalid(format!("Pod {name} is not owned by this project")));
        }
        for member in &pod.containers {
            if member.id != pod.infra_container_id {
                self.inspect_owned(entry, &member.id)?;
            }
        }
        Ok(Some(pod))
    }

    pub(super) fn remove_pod(&self, entry: &ProjectEntry) -> Result<(), CoreError> {
        let alternate = self.meta(entry)?.is_some_and(|meta| meta.alternate);
        self.remove_pod_slot(entry, alternate)
    }

    pub(super) fn remove_pod_slot(
        &self,
        entry: &ProjectEntry,
        alternate: bool,
    ) -> Result<(), CoreError> {
        if let Some(pod) = self.inspect_pod_slot(entry, alternate)? {
            self.capture(&strings(["pod", "rm", "--force", "--ignore", &pod.id]))?
                .checked("Remove project pod and sidecars")?;
        }
        Ok(())
    }
}

fn service_image<'a>(name: &str, service: &'a Service, seed: Option<&'a Seed>) -> &'a str {
    seed.and_then(|seed| seed.services.get(name))
        .map_or(&service.image, String::as_str)
}

fn pod_name(entry: &ProjectEntry, alternate: bool) -> String {
    let suffix = if alternate { ".alt" } else { "" };
    format!("phub-pod-{}{suffix}", entry.id)
}

pub(super) fn service_prefix(entry: &ProjectEntry, alternate: bool) -> String {
    let suffix = if alternate { ".alt" } else { "" };
    format!("phub-svc-{}{suffix}-", entry.id)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Pod {
    id: String,
    #[serde(rename = "InfraContainerID", default)]
    infra_container_id: String,
    #[serde(default)]
    containers: Vec<PodMember>,
    #[serde(default)]
    labels: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PodMember {
    id: String,
    state: String,
}
