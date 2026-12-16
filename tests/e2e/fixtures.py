"""Fixtures, raw PAX/GNU tar builders, .phub.tar.zst bundle builders, and YAML/JSON helpers."""

from __future__ import annotations

import hashlib
import io
import json
import os
import subprocess
import tarfile
from pathlib import Path
from typing import Any


def zstd_compress(raw_bytes: bytes) -> bytes:
    proc = subprocess.run(
        ["zstd", "-q", "-c", "-3", "-"],
        input=raw_bytes,
        capture_output=True,
        check=True,
        timeout=30,
    )
    return proc.stdout


def _encode_pax_record(key: str, value: str) -> bytes:
    body = f" {key}={value}\n".encode("utf-8")
    # Iteratively converge on total decimal length prefix
    total = len(body) + 1
    while True:
        prefix = str(total).encode("ascii")
        if len(prefix) + len(body) == total:
            return prefix + body
        total = len(prefix) + len(body)


def _tar_header_block(
    *,
    name: bytes,
    mode: int = 0o644,
    uid: int = 1000,
    gid: int = 1000,
    size: int = 0,
    mtime: int = 1_700_000_000,
    typeflag: bytes = b"0",
    linkname: bytes = b"",
    magic: bytes = b"ustar\x00",
    version: bytes = b"00",
) -> bytes:
    buf = bytearray(512)
    buf[0 : min(len(name), 100)] = name[:100]
    buf[100:108] = f"{mode:07o}\x00".encode("ascii")
    buf[108:116] = f"{uid:07o}\x00".encode("ascii")
    buf[116:124] = f"{gid:07o}\x00".encode("ascii")
    buf[124:136] = f"{size:011o}\x00".encode("ascii")
    buf[136:148] = f"{mtime:011o}\x00".encode("ascii")
    buf[148:156] = b"        "
    buf[156:157] = typeflag[:1]
    buf[157 : 157 + min(len(linkname), 100)] = linkname[:100]
    buf[257:263] = magic[:6]
    buf[263:265] = version[:2]
    chksum = sum(buf)
    buf[148:156] = f"{chksum:06o}\x00 ".encode("ascii")
    return bytes(buf)


def _pad512(data: bytes) -> bytes:
    rem = len(data) % 512
    if rem == 0:
        return data
    return data + b"\x00" * (512 - rem)


def tar_entry_bytes(
    name: str,
    data: bytes = b"",
    *,
    typeflag: bytes = b"0",
    mode: int = 0o644,
    linkname: str = "",
) -> bytes:
    hdr = _tar_header_block(
        name=name.encode("utf-8"),
        mode=mode,
        size=len(data) if typeflag in (b"0", b"x", b"g", b"L", b"K") else 0,
        typeflag=typeflag,
        linkname=linkname.encode("utf-8"),
    )
    if typeflag in (b"0", b"x", b"g", b"L", b"K") and data:
        return hdr + _pad512(data)
    return hdr


def pax_header_entry(records: list[tuple[str, str]], *, global_hdr: bool = False) -> bytes:
    payload = b"".join(_encode_pax_record(k, v) for k, v in records)
    return tar_entry_bytes(
        "PaxHeader/entry",
        payload,
        typeflag=b"g" if global_hdr else b"x",
        mode=0o644,
    )


def gnu_long_entry(value: str, *, is_link: bool = False) -> bytes:
    payload = value.encode("utf-8") + b"\x00"
    return _gnu_long_raw(payload, is_link=is_link)


def _gnu_long_raw(payload: bytes, *, is_link: bool) -> bytes:
    hdr = _tar_header_block(
        name=b"././@LongLink",
        mode=0o644,
        uid=0,
        gid=0,
        size=len(payload),
        typeflag=b"K" if is_link else b"L",
        magic=b"ustar ",
        version=b" \x00",
    )
    return hdr + _pad512(payload)


def finish_tar(chunks: list[bytes], *, trailing_bytes: bytes = b"") -> bytes:
    return b"".join(chunks) + (b"\x00" * 1024) + trailing_bytes


def build_standard_tar(entries: list[tuple[str, bytes | None, str | None]]) -> bytes:
    """Build a valid tar bytes buffer from (arcname, file_bytes_or_None_for_dir, symlink_target)."""
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w", format=tarfile.PAX_FORMAT) as tf:
        for arcname, content, symlink in entries:
            info = tarfile.TarInfo(name=arcname)
            info.uid = 1000
            info.gid = 1000
            info.mtime = 1_700_000_000
            if symlink is not None:
                info.type = tarfile.SYMTYPE
                info.linkname = symlink
                info.mode = 0o777
                tf.addfile(info)
            elif content is None:
                info.type = tarfile.DIRTYPE
                info.mode = 0o755
                tf.addfile(info)
            else:
                info.type = tarfile.REGTYPE
                info.mode = 0o644
                info.size = len(content)
                tf.addfile(info, io.BytesIO(content))
    return buf.getvalue()


def minimal_projecthub_yaml(
    name: str,
    *,
    image: str = "docker.io/library/alpine:latest",
    template: str | None = None,
    extra_yaml: str = "",
) -> str:
    tpl_line = f'template: "{template}"' if template else "template: null"
    lines = [
        "version: 1",
        f"name: {name}",
        tpl_line,
        f"image: {image}",
    ]
    if extra_yaml:
        lines.append(extra_yaml.rstrip("\n"))
    return "\n".join(lines) + "\n"


def minimal_images_tar(transfer_hex: str) -> bytes:
    main_tag = f"localhost/phub-transfer-{transfer_hex}:main"
    manifest = json.dumps([{"Config": "cfg.json", "RepoTags": [main_tag], "Layers": []}]).encode("utf-8")
    return build_standard_tar([
        ("manifest.json", manifest, None),
        ("cfg.json", b"{}", None),
    ])


def minimal_workspace_tar(name: str = "imported-proj") -> bytes:
    yaml_bytes = minimal_projecthub_yaml(name).encode("utf-8")
    return build_standard_tar([
        ("./", None, None),
        ("./projecthub.yaml", yaml_bytes, None),
    ])


def minimal_data_tar() -> bytes:
    return build_standard_tar([
        ("home/", None, None),
        ("home/.keep", b"ok\n", None),
    ])


def build_phub_bundle(
    *,
    version: int = 1,
    transfer_hex: str = "0123456789abcdef0123456789abcdef",
    images_tar: bytes | None = None,
    workspace_tar: bytes | None = None,
    data_tar: bytes | None = None,
    host_acls_json: bytes | None = None,
    digest: str = "0" * 64,
    retired: bool = False,
    corrupt_part_sha: str | None = None,
    trailing_bytes: bytes = b"",
) -> bytes:
    """Create a `.phub.tar.zst` archive matching ProjectHub bundle structure."""
    img = images_tar if images_tar is not None else minimal_images_tar(transfer_hex)
    ws = workspace_tar if workspace_tar is not None else minimal_workspace_tar()
    dt = data_tar if data_tar is not None else minimal_data_tar()

    parts: dict[str, bytes] = {
        "images.tar": img,
        "workspace.tar": ws,
        "data.tar": dt,
    }
    if version == 2:
        acls = host_acls_json if host_acls_json is not None else json.dumps(
            {"workspace": [], "isolated": []}
        ).encode("utf-8")
        parts["host-acls.json"] = acls

    files_meta: dict[str, dict[str, Any]] = {}
    for part_name, payload in parts.items():
        sha = hashlib.sha256(payload).hexdigest()
        if corrupt_part_sha == part_name:
            sha = "f" * 64 if sha != "f" * 64 else "0" * 64
        files_meta[part_name] = {"size": len(payload), "sha256": sha}

    manifest = {
        "version": version,
        "transfer": transfer_hex,
        "seed": {
            "main_image": f"localhost/phub-transfer-{transfer_hex}:main",
            "services": {},
            "build_hash": None,
            "digest": digest,
            "retired": retired,
        },
        "files": files_meta,
    }
    manifest_bytes = json.dumps(manifest).encode("utf-8")

    chunks = [tar_entry_bytes("manifest.json", manifest_bytes, mode=0o600)]
    for part_name, payload in parts.items():
        chunks.append(tar_entry_bytes(part_name, payload, mode=0o600))
    raw_outer_tar = finish_tar(chunks, trailing_bytes=trailing_bytes)
    return zstd_compress(raw_outer_tar)


def make_adversarial_tar_duplicate_pax_path() -> bytes:
    """Tar with two PAX `path` records on a single file entry (R1.1)."""
    chunks = [
        tar_entry_bytes("./", None, typeflag=b"5", mode=0o755),
        tar_entry_bytes("./projecthub.yaml", minimal_projecthub_yaml("paxdup").encode(), mode=0o644),
        pax_header_entry([
            ("path", "./safe.txt"),
            ("path", "./evil.txt"),
        ]),
        tar_entry_bytes("./fallback.txt", b"payload\n", mode=0o644),
    ]
    return finish_tar(chunks)


def make_adversarial_tar_duplicate_pax_linkpath() -> bytes:
    """Tar with two PAX `linkpath` records on a symlink entry (R1.1)."""
    chunks = [
        tar_entry_bytes("./", None, typeflag=b"5", mode=0o755),
        tar_entry_bytes("./projecthub.yaml", minimal_projecthub_yaml("paxlink").encode(), mode=0o644),
        pax_header_entry([
            ("path", "./link"),
            ("linkpath", "safe-target"),
            ("linkpath", "/etc/passwd"),
        ]),
        tar_entry_bytes("./link", b"", typeflag=b"2", mode=0o777, linkname="safe-target"),
    ]
    return finish_tar(chunks)


def make_adversarial_tar_gnu_longname_plus_pax() -> bytes:
    """Tar combining GNU `'L'` longname and PAX `'x'` extended header on same entry (R1.1)."""
    chunks = [
        tar_entry_bytes("./", None, typeflag=b"5", mode=0o755),
        tar_entry_bytes("./projecthub.yaml", minimal_projecthub_yaml("gnupax").encode(), mode=0o644),
        gnu_long_entry("./gnu-name.txt", is_link=False),
        pax_header_entry([("path", "./pax-name.txt")]),
        tar_entry_bytes("./ustar.txt", b"conflict\n", mode=0o644),
    ]
    return finish_tar(chunks)


def make_adversarial_tar_gnu_longlink_plus_pax() -> bytes:
    """Tar combining GNU `'K'` longlink and PAX `'x'` extended header on same entry (R1.1)."""
    chunks = [
        tar_entry_bytes("./", None, typeflag=b"5", mode=0o755),
        tar_entry_bytes("./projecthub.yaml", minimal_projecthub_yaml("gnulink").encode(), mode=0o644),
        gnu_long_entry("gnu-target", is_link=True),
        pax_header_entry([("linkpath", "pax-target")]),
        tar_entry_bytes("./sym", b"", typeflag=b"2", mode=0o777, linkname="ustar-target"),
    ]
    return finish_tar(chunks)


def make_adversarial_images_tar_gnu_plus_pax(transfer_hex: str) -> bytes:
    """OCI images.tar with valid manifest plus GNU `'L'` + PAX `'x'` entry (R1.1)."""
    main_tag = f"localhost/phub-transfer-{transfer_hex}:main"
    manifest = json.dumps([{"Config": "cfg.json", "RepoTags": [main_tag], "Layers": []}]).encode("utf-8")
    chunks = [
        tar_entry_bytes("manifest.json", manifest, mode=0o644),
        tar_entry_bytes("cfg.json", b"{}", mode=0o644),
        gnu_long_entry("gnu-extra", is_link=False),
        pax_header_entry([("path", "pax-extra")]),
        tar_entry_bytes("extra", b"data", mode=0o644),
    ]
    return finish_tar(chunks)


def write_executable_stub(bin_dir: Path, name: str, script_body: str) -> Path:
    path = bin_dir / name
    path.write_text(f"#!/bin/sh\n{script_body}\n", encoding="utf-8")
    os.chmod(path, 0o755)
    return path


def read_registry(data_dir: Path) -> dict[str, Any]:
    return json.loads((data_dir / "registry.json").read_text(encoding="utf-8"))


def find_project_entry(data_dir: Path, name: str) -> dict[str, Any]:
    reg = read_registry(data_dir)
    for item in reg["projects"]:
        if item["name"] == name:
            return item
    raise KeyError(f"Project {name!r} not found in registry")


def write_apply_recovery(
    data_dir: Path,
    project_id: str,
    *,
    previous_digest: str = "0" * 64,
    running_ids: list[str] | None = None,
    alternate: bool = False,
    pod: bool = False,
) -> Path:
    env_dir = data_dir / "envs" / project_id
    env_dir.mkdir(parents=True, exist_ok=True)
    os.chmod(env_dir, 0o700)
    recovery_path = env_dir / "apply-recovery.json"
    payload = {
        "previous": {
            "digest": previous_digest,
            "setup_completed": True,
            "setup_next": 0,
            "provision_completed": True,
            "pod": pod,
            "alternate": alternate,
        },
        "running": running_ids if running_ids is not None else ["nonexistent-container-id-12345"],
    }
    recovery_path.write_text(json.dumps(payload, indent=2), encoding="utf-8")
    os.chmod(recovery_path, 0o600)
    return recovery_path


def lsp_frame(obj: dict[str, Any]) -> bytes:
    body = json.dumps(obj).encode("utf-8")
    return f"Content-Length: {len(body)}\r\n\r\n".encode("ascii") + body


def parse_lsp_frames(raw: bytes) -> list[dict[str, Any]]:
    messages: list[dict[str, Any]] = []
    idx = 0
    while idx < len(raw):
        sep = raw.find(b"\r\n\r\n", idx)
        if sep == -1:
            break
        headers = raw[idx:sep].decode("ascii", errors="replace")
        length = None
        for line in headers.split("\r\n"):
            if ":" in line:
                k, v = line.split(":", 1)
                if k.strip().lower() == "content-length":
                    length = int(v.strip())
        if length is None:
            raise ValueError(f"Missing Content-Length in LSP headers: {headers!r}")
        body_start = sep + 4
        body_end = body_start + length
        if body_end > len(raw):
            raise ValueError("Truncated LSP frame body")
        messages.append(json.loads(raw[body_start:body_end].decode("utf-8")))
        idx = body_end
    return messages
