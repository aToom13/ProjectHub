# Snapshots and transfer

[ProjectHub README](../README.md) · [CLI and dashboard](usage.md)

## Choose what to save

| Operation | Contents and effect |
| --- | --- |
| `phub snapshot NAME --tag TAG` | Commits the main container's writable layer as a local Podman image, including manually installed system packages. Bind-mounted workspace, guest home, and service data remain separate. |
| `phub export NAME --output FILE` | Creates a portable archive with the current workspace, isolated home and service data, and prepared images. |
| `phub export NAME --snapshot TAG --output FILE` | Uses the named snapshot for the main image and captures the current workspace, isolated data, and service state at export time. |
| `phub import FILE --path DIR` | Restores an archive into a new workspace and creates a registration using the archived name and image seed. |

Use the workspace, isolated HOME, or a configured sidecar data volume for application data that must survive `apply`. An application may default to a data directory in the main container layer even when its source is mounted. Copy existing data to a durable location and point the application there before replacing that runtime. A snapshot preserves the container layer as a local image. The export captures mounted files and sidecar data at export time.

To save both the system layer and the files together, quiesce the project and take the snapshot and export before editing `projecthub.yaml`. An existing drifted or incomplete runtime can block export. With drift, use `phub snapshot` to retain the layer of the existing setup-complete runtime and back up the mounted data separately. Use a new destination filename outside the source workspace. [Export validation](../crates/projecthub-core/src/snapshot.rs#L155)

```sh
phub snapshot robot --tag baseline
phub export robot --snapshot baseline --output ../robot-baseline.phub.tar.zst
```

On the destination host, use a new workspace path and a registry without a project of the same name.

```sh
phub import ./robot-baseline.phub.tar.zst --path ./restored-robot
phub status robot
phub shell robot
```

## Export and import behavior

Export temporarily stops running project containers to capture consistent files and service data, then attempts to restore the previous running state. Graceful stop tasks can run during quiescing and startup tasks can run when containers resume. Restart other manually launched guest processes as needed. Allow space for the compressed archive and staging files. Images must match the destination's supported host architecture. Host device paths and graphical endpoints are resolved against the destination system.

The archive is a compressed tar stream with a versioned manifest and checksums for its components. Separate members carry the images, workspace, and isolated data, with host ACL metadata when supported. Import validates the manifest, image references, member paths, checksums, and project configuration before installing the workspace and registry entry. Imported images seed the first run. Applying the declarative configuration recreates the runtime from that configuration.

Archives may contain source code, credentials, service datasets, and password hashes from the container layer. Store and share them as sensitive project data. Integrity checks detect corruption. Use trusted sources to establish who produced an archive. After changing a stopped project's root password policy, open the project before snapshot or export so the image reflects the policy.
