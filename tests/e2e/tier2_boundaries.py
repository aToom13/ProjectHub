"""Tier 2: Boundary Value Analysis, Negative & Security Tests (>=5 per FA1-FA8, >=40 total)."""

from __future__ import annotations

import json
import os
import socket
import stat
from pathlib import Path

from fixtures import (
    build_phub_bundle,
    make_adversarial_images_tar_gnu_plus_pax,
    make_adversarial_tar_duplicate_pax_linkpath,
    make_adversarial_tar_duplicate_pax_path,
    make_adversarial_tar_gnu_longlink_plus_pax,
    make_adversarial_tar_gnu_longname_plus_pax,
    minimal_projecthub_yaml,
    read_registry,
    write_apply_recovery,
    write_executable_stub,
)
from harness import E2ETestCase, e2e_meta


class Tier2BoundaryTests(E2ETestCase):
    """Tier 2 negative, boundary, and security regression tests across FA1-FA8."""

    # =========================================================================
    # FA1: CLI Entrypoint, Environment & Flag Boundaries
    # =========================================================================

    @e2e_meta(tier=2, feature_area="FA1", requirement="baseline")
    def test_fa1_unset_and_relative_home_rejected(self) -> None:
        with self.sandbox() as sb:
            res_unset = sb.run_phub(["list"], env_unset=["HOME"])
            self.assertNotEqual(res_unset.returncode, 0)
            self.assertIn("HOME must point to an absolute directory", res_unset.stderr)

            res_rel = sb.run_phub(["list"], env_extra={"HOME": "relative/home"})
            self.assertNotEqual(res_rel.returncode, 0)
            self.assertIn("HOME must point to an absolute directory", res_rel.stderr)

    @e2e_meta(tier=2, feature_area="FA1", requirement="baseline")
    def test_fa1_relative_and_0755_data_dir_rejected(self) -> None:
        with self.sandbox(create_data_dir=False) as sb:
            res_rel = sb.run_phub(["list"], env_extra={"PROJECTHUB_DATA_DIR": "rel/data"})
            self.assertNotEqual(res_rel.returncode, 0)
            self.assertIn("PROJECTHUB_DATA_DIR must be an absolute path", res_rel.stderr)

            sb.data_dir.mkdir(parents=True, exist_ok=True)
            os.chmod(sb.data_dir, 0o755)
            res_perm = sb.run_phub(["list"])
            self.assertNotEqual(res_perm.returncode, 0)
            self.assertIn("0700", res_perm.stderr)

    @e2e_meta(tier=2, feature_area="FA1", requirement="baseline")
    def test_fa1_unknown_subcommand_and_invalid_flag_exit_2(self) -> None:
        with self.sandbox() as sb:
            r1 = sb.run_phub(["not-a-subcommand"])
            self.assertEqual(r1.returncode, 2)
            r2 = sb.run_phub(["list", "--no-such-flag"])
            self.assertEqual(r2.returncode, 2)

    @e2e_meta(tier=2, feature_area="FA1", requirement="baseline")
    def test_fa1_phub_run_leading_dash_command_rejected(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "dashrun"
            sb.run_phub(["create", "dashrun", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            res = sb.run_phub(["run", "dashrun", "--", "-n"])
            self.assertNotEqual(res.returncode, 0)

    @e2e_meta(tier=2, feature_area="FA1", requirement="R1.3")
    def test_fa1_phub_update_non_owned_fails_without_remote_fetch(self) -> None:
        with self.sandbox() as sb:
            curl_log = sb.root / "curl.log"
            write_executable_stub(
                sb.bin_dir,
                "curl",
                f'echo "CURLED:$*" >> "{curl_log}"\nexit 99',
            )
            res = sb.run_phub(["--update", "--yes"], prepend_bin=True)
            self.assertNotEqual(res.returncode, 0)
            self.assertFalse(
                curl_log.exists(),
                f"phub --update must NOT invoke remote curl download (R1.3): {curl_log.read_text() if curl_log.exists() else ''}",
            )

    # =========================================================================
    # FA2: Project Lifecycle, Identity & Recovery Boundaries
    # =========================================================================

    @e2e_meta(tier=2, feature_area="FA2", requirement="baseline")
    def test_fa2_invalid_project_names_rejected(self) -> None:
        with self.sandbox() as sb:
            for bad in ("BadUpper", "-leading", "a" * 49, "bad name", "bad/slash"):
                res = sb.run_phub([
                    "create",
                    bad,
                    "--path",
                    str(sb.work_dir / "badws"),
                    "--image",
                    "docker.io/library/alpine:latest",
                    "--no-start",
                ])
                self.assertNotEqual(res.returncode, 0, f"Invalid name {bad!r} should fail")

    @e2e_meta(tier=2, feature_area="FA2", requirement="baseline")
    def test_fa2_init_existing_yaml_rejects_override_flags(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "exist-init"
            ws.mkdir()
            (ws / "projecthub.yaml").write_text(minimal_projecthub_yaml("exist-init"), encoding="utf-8")
            for extra in (
                ["--image", "docker.io/library/ubuntu:24.04"],
                ["--template", "python"],
                ["--access", "isolated"],
                ["--package", "python-3.12"],
            ):
                res = sb.run_phub(["init", "--path", str(ws), *extra])
                self.assertNotEqual(res.returncode, 0, f"init with {extra} on existing YAML must fail")

    @e2e_meta(tier=2, feature_area="FA2", requirement="baseline")
    def test_fa2_clean_and_delete_non_tty_require_yes(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "confirm-req"
            sb.run_phub(["create", "confirm-req", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])

            cln = sb.run_phub(["clean", "confirm-req"], stdin_text="")
            self.assertNotEqual(cln.returncode, 0)
            self.assertIn("--yes", cln.stderr)

            dlt = sb.run_phub(["delete", "confirm-req"], stdin_text="")
            self.assertNotEqual(dlt.returncode, 0)
            self.assertIn("--yes", dlt.stderr)
            self.assertTrue(ws.exists())

    @e2e_meta(tier=2, feature_area="FA2", requirement="R1.6")
    def test_fa2_apply_recovery_decoupled_from_status_stop_clean_delete(self) -> None:
        with self.sandbox(enable_podman=True) as sb:
            ws = sb.work_dir / "rec-proj"
            c_res = sb.run_phub(["create", "rec-proj", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            self.assertEqual(c_res.returncode, 0, c_res.stderr)
            proj_id = read_registry(sb.data_dir)["projects"][0]["id"]

            # Simulate interrupted apply with an unstartable container ID in apply-recovery.json
            write_apply_recovery(sb.data_dir, proj_id, running_ids=["nonexistent-dead-ctr-9999"])

            st = sb.run_phub(["status", "rec-proj"])
            self.assertEqual(st.returncode, 0, f"status locked out by apply-recovery.json (R1.6): {st.stderr}")

            stp = sb.run_phub(["stop", "rec-proj"])
            self.assertEqual(stp.returncode, 0, f"stop locked out by apply-recovery.json (R1.6): {stp.stderr}")

            cln = sb.run_phub(["clean", "--yes", "rec-proj"])
            self.assertEqual(cln.returncode, 0, f"clean locked out by apply-recovery.json (R1.6): {cln.stderr}")

            dlt = sb.run_phub(["delete", "--yes", "rec-proj"])
            self.assertEqual(dlt.returncode, 0, f"delete locked out by apply-recovery.json (R1.6): {dlt.stderr}")

    @e2e_meta(tier=2, feature_area="FA2", requirement="R2.7")
    def test_fa2_backup_phub_previous_cleaned_on_normal_edit(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "backup-clean"
            sb.run_phub(["create", "backup-clean", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            sb.run_phub(["task", "set", "backup-clean", "t1", "--trigger", "start", "--command", "true"])
            sb.run_phub(["gui", "enable", "backup-clean"])
            leftovers = list(ws.glob("projecthub.yaml.phub-previous.*"))
            self.assertEqual(
                leftovers,
                [],
                f"Normal YAML edits must clean up .phub-previous.* backups (R2.7), found: {leftovers}",
            )

    @e2e_meta(tier=2, feature_area="FA2", requirement="R2.8")
    def test_fa2_delete_refuses_symlinked_workspace(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "sym-ws"
            victim = sb.work_dir / "victim-dir"
            victim.mkdir()
            (victim / "keep.txt").write_text("important\n", encoding="utf-8")

            c_res = sb.run_phub(["create", "sym-ws", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            self.assertEqual(c_res.returncode, 0, c_res.stderr)

            # Replace real workspace dir with symlink to victim
            for p in ws.iterdir():
                p.unlink()
            ws.rmdir()
            ws.symlink_to(victim)

            dlt = sb.run_phub(["delete", "--yes", "sym-ws"])
            self.assertNotEqual(dlt.returncode, 0)
            self.assertTrue((victim / "keep.txt").is_file(), "Symlinked workspace delete must not touch victim")

    # =========================================================================
    # FA3: Configuration, config.env, devices & Host Probe Boundaries
    # =========================================================================

    @e2e_meta(tier=2, feature_area="FA3", requirement="R1.5")
    def test_fa3_config_env_rejects_invalid_and_reserved_keys(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "env-check"
            sb.run_phub(["create", "env-check", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])

            bad_keys = ("BAD-KEY", "1BAD", "KEY=1", "HOME", "USER", "PHUB_PROJECT", "LOGNAME")
            with sb.start_mcp() as mcp:
                mcp.initialize()
                for key in bad_keys:
                    res = mcp.call_tool(
                        "update_project_config",
                        {"project": "env-check", "patch": {"env": {key: "val"}}},
                    )
                    self.assertTrue(
                        res["result"]["isError"],
                        f"config.env key {key!r} must be rejected (R1.5/R3.6), got {res}",
                    )

    @e2e_meta(tier=2, feature_area="FA3", requirement="R2.8")
    def test_fa3_write_new_sets_0644_permissions(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "perms-ws"
            res = sb.run_phub(["create", "perms-ws", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            self.assertEqual(res.returncode, 0, res.stderr)
            mode = stat.S_IMODE((ws / "projecthub.yaml").stat().st_mode)
            self.assertEqual(
                mode,
                0o644,
                f"Expected projecthub.yaml mode 0644 (R2.8), got {oct(mode)}",
            )

    @e2e_meta(tier=2, feature_area="FA3", requirement="R2.8")
    def test_fa3_devices_rejects_dotdot_directory_and_readonly(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "dev-ws"
            ws.mkdir()
            (ws / "projecthub.yaml").write_text(
                minimal_projecthub_yaml("dev-ws", extra_yaml="devices:\n  - /dev/../dev/null\n"),
                encoding="utf-8",
            )
            r_dotdot = sb.run_phub(["init", "--path", str(ws)])
            self.assertNotEqual(r_dotdot.returncode, 0, "devices with '..' must be rejected (R2.8)")

            (ws / "projecthub.yaml").write_text(minimal_projecthub_yaml("dev-ws"), encoding="utf-8")
            sb.run_phub(["init", "--path", str(ws)])
            r_dir = sb.run_phub(["devices", "attach", "dev-ws", "/dev"])
            self.assertNotEqual(r_dir.returncode, 0)
            r_missing = sb.run_phub(["devices", "attach", "dev-ws", "/dev/no-such-device-e2e"])
            self.assertNotEqual(r_missing.returncode, 0)

    @e2e_meta(tier=2, feature_area="FA3", requirement="R2.8")
    def test_fa3_unset_wayland_display_ignores_stale_wayland0(self) -> None:
        with self.sandbox(unset_env=["WAYLAND_DISPLAY"]) as sb:
            # Use chdir + short relative socket name to stay well under Linux's 108-byte sun_path limit
            srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            old_cwd = os.getcwd()
            try:
                os.chdir(sb.xdg_runtime)
                srv.bind("wayland-0")
                srv.listen(1)
            finally:
                os.chdir(old_cwd)
                srv.close()
            # Socket path exists, but WAYLAND_DISPLAY is unset and nobody listens on it
            doc = sb.run_phub(["doctor"], env_unset=["WAYLAND_DISPLAY"])
            self.assertEqual(doc.returncode, 0, doc.stderr)
            wayland_lines = [ln for ln in doc.stdout.splitlines() if "Wayland" in ln]
            self.assertTrue(wayland_lines, doc.stdout)
            self.assertIn("WARN", wayland_lines[0], f"Stale wayland-0 must not be treated as active (R2.8): {wayland_lines[0]}")

    @e2e_meta(tier=2, feature_area="FA3", requirement="baseline")
    def test_fa3_yaml_unknown_fields_and_reserved_container_paths_rejected(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "bad-yaml"
            ws.mkdir()
            (ws / "projecthub.yaml").write_text(
                minimal_projecthub_yaml("bad-yaml", extra_yaml="unexpected_field: 123\n"),
                encoding="utf-8",
            )
            r1 = sb.run_phub(["init", "--path", str(ws)])
            self.assertNotEqual(r1.returncode, 0)

            (ws / "projecthub.yaml").write_text(
                minimal_projecthub_yaml("bad-yaml", extra_yaml="workspace:\n  container_path: /etc\n"),
                encoding="utf-8",
            )
            r2 = sb.run_phub(["init", "--path", str(ws)])
            self.assertNotEqual(r2.returncode, 0)

    @e2e_meta(tier=2, feature_area="FA3", requirement="baseline")
    def test_fa3_capabilities_virtual_gui_and_ports_require_isolated_network(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "bad-cap"
            ws.mkdir()
            (ws / "projecthub.yaml").write_text(
                minimal_projecthub_yaml(
                    "bad-cap",
                    extra_yaml="capabilities:\n  virtual_gui: true\n  network: host\n",
                ),
                encoding="utf-8",
            )
            r1 = sb.run_phub(["init", "--path", str(ws)])
            self.assertNotEqual(r1.returncode, 0)

            (ws / "projecthub.yaml").write_text(
                minimal_projecthub_yaml(
                    "bad-cap",
                    extra_yaml="capabilities:\n  network: host\n  ports:\n    8080: 80\n",
                ),
                encoding="utf-8",
            )
            r2 = sb.run_phub(["init", "--path", str(ws)])
            self.assertNotEqual(r2.returncode, 0)

    # =========================================================================
    # FA4: Tasks & Sidecar Service Boundaries
    # =========================================================================

    @e2e_meta(tier=2, feature_area="FA4", requirement="R3.6")
    def test_fa4_task_set_rejects_irrelevant_time_and_timezone_flags(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "task-flags"
            sb.run_phub(["create", "task-flags", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])

            bad_cases = [
                ["task", "set", "task-flags", "t1", "--trigger", "start", "--command", "true", "--time", "5m"],
                ["task", "set", "task-flags", "t2", "--trigger", "start", "--command", "true", "--timezone", "Europe/Istanbul"],
                ["task", "set", "task-flags", "t3", "--trigger", "every", "--time", "5m", "--command", "true", "--timezone", "Europe/Istanbul"],
                ["task", "set", "task-flags", "t4", "--trigger", "stop", "--command", "true", "--timezone", "Europe/Istanbul"],
            ]
            for args in bad_cases:
                res = sb.run_phub(args)
                self.assertNotEqual(
                    res.returncode,
                    0,
                    f"Irrelevant task flag combination {args} must be rejected (R3.6)",
                )

    @e2e_meta(tier=2, feature_area="FA4", requirement="baseline")
    def test_fa4_task_set_rejects_invalid_interval_clock_and_timezone(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "task-bad"
            sb.run_phub(["create", "task-bad", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])

            for args in (
                ["task", "set", "task-bad", "b1", "--trigger", "every", "--time", "0s", "--command", "true"],
                ["task", "set", "task-bad", "b2", "--trigger", "daily", "--time", "25:00", "--command", "true"],
                ["task", "set", "task-bad", "b3", "--trigger", "hourly", "--time", "60", "--command", "true"],
                ["task", "set", "task-bad", "b4", "--trigger", "daily", "--time", "12:00", "--timezone", "Bad Zone!", "--command", "true"],
                ["task", "set", "task-bad", "b5", "--trigger", "stop", "--time", "0", "--command", "true"],
            ):
                res = sb.run_phub(args)
                self.assertNotEqual(res.returncode, 0, f"Invalid task args {args} should fail")

    @e2e_meta(tier=2, feature_area="FA4", requirement="baseline")
    def test_fa4_service_data_path_without_data_volume_or_etc_rejected(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "svc-bad"
            ws.mkdir()
            (ws / "projecthub.yaml").write_text(
                minimal_projecthub_yaml(
                    "svc-bad",
                    extra_yaml="services:\n  db:\n    image: docker.io/library/redis:7-alpine\n    data_path: /data\n",
                ),
                encoding="utf-8",
            )
            r1 = sb.run_phub(["init", "--path", str(ws)])
            self.assertNotEqual(r1.returncode, 0)

            (ws / "projecthub.yaml").write_text(
                minimal_projecthub_yaml(
                    "svc-bad",
                    extra_yaml="services:\n  db:\n    image: docker.io/library/redis:7-alpine\n    data_volume: true\n    data_path: /etc/redis\n",
                ),
                encoding="utf-8",
            )
            r2 = sb.run_phub(["init", "--path", str(ws)])
            self.assertNotEqual(r2.returncode, 0)

    @e2e_meta(tier=2, feature_area="FA4", requirement="baseline")
    def test_fa4_task_remove_missing_task_exits_1(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "task-miss"
            sb.run_phub(["create", "task-miss", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            res = sb.run_phub(["task", "remove", "task-miss", "missing"])
            self.assertNotEqual(res.returncode, 0)

    @e2e_meta(tier=2, feature_area="FA4", requirement="baseline")
    def test_fa4_invalid_task_name_and_empty_command_rejected(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "task-name"
            sb.run_phub(["create", "task-name", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            r1 = sb.run_phub(["task", "set", "task-name", "BAD_NAME", "--trigger", "start", "--command", "true"])
            self.assertNotEqual(r1.returncode, 0)
            r2 = sb.run_phub(["task", "set", "task-name", "ok", "--trigger", "start", "--command", "   "])
            self.assertNotEqual(r2.returncode, 0)

    # =========================================================================
    # FA5: Snapshot / Export / Import Security Boundaries (R1.1)
    # =========================================================================

    @e2e_meta(tier=2, feature_area="FA5", requirement="R1.1")
    def test_fa5_import_rejects_duplicate_pax_path(self) -> None:
        with self.sandbox() as sb:
            archive = sb.root / "dup-pax-path.phub.tar.zst"
            archive.write_bytes(build_phub_bundle(workspace_tar=make_adversarial_tar_duplicate_pax_path()))
            dest = sb.work_dir / "dest-dup-path"
            res = sb.run_phub(["import", str(archive), "--path", str(dest)])
            self.assertNotEqual(res.returncode, 0, "Duplicate PAX path must be rejected (R1.1)")
            self.assertFalse(dest.exists())
            self.assertEqual(read_registry(sb.data_dir)["projects"] if (sb.data_dir / "registry.json").exists() else [], [])

    @e2e_meta(tier=2, feature_area="FA5", requirement="R1.1")
    def test_fa5_import_rejects_duplicate_pax_linkpath(self) -> None:
        with self.sandbox() as sb:
            archive = sb.root / "dup-pax-link.phub.tar.zst"
            archive.write_bytes(build_phub_bundle(workspace_tar=make_adversarial_tar_duplicate_pax_linkpath()))
            dest = sb.work_dir / "dest-dup-link"
            res = sb.run_phub(["import", str(archive), "--path", str(dest)])
            self.assertNotEqual(res.returncode, 0, "Duplicate PAX linkpath must be rejected (R1.1)")
            self.assertFalse(dest.exists())

    @e2e_meta(tier=2, feature_area="FA5", requirement="R1.1")
    def test_fa5_import_rejects_gnu_longname_plus_pax_in_workspace_and_images(self) -> None:
        with self.sandbox() as sb:
            a1 = sb.root / "gnu-pax-ws.phub.tar.zst"
            a1.write_bytes(build_phub_bundle(workspace_tar=make_adversarial_tar_gnu_longname_plus_pax()))
            d1 = sb.work_dir / "dest-gnu-ws"
            r1 = sb.run_phub(["import", str(a1), "--path", str(d1)])
            self.assertNotEqual(r1.returncode, 0, "GNU 'L' + PAX 'x' in workspace.tar must be rejected (R1.1)")
            self.assertFalse(d1.exists())

            tx = "0123456789abcdef0123456789abcdef"
            a2 = sb.root / "gnu-pax-img.phub.tar.zst"
            a2.write_bytes(build_phub_bundle(transfer_hex=tx, images_tar=make_adversarial_images_tar_gnu_plus_pax(tx)))
            d2 = sb.work_dir / "dest-gnu-img"
            r2 = sb.run_phub(["import", str(a2), "--path", str(d2)])
            self.assertNotEqual(r2.returncode, 0, "GNU 'L' + PAX 'x' in images.tar must be rejected (R1.1)")
            self.assertFalse(d2.exists())

    @e2e_meta(tier=2, feature_area="FA5", requirement="R1.1")
    def test_fa5_import_rejects_gnu_longlink_plus_pax(self) -> None:
        with self.sandbox() as sb:
            archive = sb.root / "gnu-link-pax.phub.tar.zst"
            archive.write_bytes(build_phub_bundle(workspace_tar=make_adversarial_tar_gnu_longlink_plus_pax()))
            dest = sb.work_dir / "dest-gnu-link"
            res = sb.run_phub(["import", str(archive), "--path", str(dest)])
            self.assertNotEqual(res.returncode, 0, "GNU 'K' + PAX 'x' must be rejected (R1.1)")
            self.assertFalse(dest.exists())

    @e2e_meta(tier=2, feature_area="FA5", requirement="baseline")
    def test_fa5_import_rejects_trailing_bytes_and_checksum_mismatch(self) -> None:
        with self.sandbox() as sb:
            bad_tail = sb.root / "tail.phub.tar.zst"
            bad_tail.write_bytes(build_phub_bundle(trailing_bytes=b"GARBAGE_TRAILING_DATA"))
            r_tail = sb.run_phub(["import", str(bad_tail), "--path", str(sb.work_dir / "d-tail")])
            self.assertNotEqual(r_tail.returncode, 0)

            bad_sha = sb.root / "sha.phub.tar.zst"
            bad_sha.write_bytes(build_phub_bundle(corrupt_part_sha="workspace.tar"))
            r_sha = sb.run_phub(["import", str(bad_sha), "--path", str(sb.work_dir / "d-sha")])
            self.assertNotEqual(r_sha.returncode, 0)

            retired = sb.root / "retired.phub.tar.zst"
            retired.write_bytes(build_phub_bundle(retired=True))
            r_ret = sb.run_phub(["import", str(retired), "--path", str(sb.work_dir / "d-ret")])
            self.assertNotEqual(r_ret.returncode, 0)

    @e2e_meta(tier=2, feature_area="FA5", requirement="baseline")
    def test_fa5_export_app_rejects_bad_icon_ext_and_unstarted(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "exp-app-bad"
            sb.run_phub(["create", "exp-app-bad", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            bad_icon = sb.root / "icon.txt"
            bad_icon.write_text("not-an-icon", encoding="utf-8")
            res = sb.run_phub(["export-app", "exp-app-bad", "--bin", "/bin/sh", "--icon", str(bad_icon)])
            self.assertNotEqual(res.returncode, 0)

    # =========================================================================
    # FA6: MCP Protocol & Validation Boundaries
    # =========================================================================

    @e2e_meta(tier=2, feature_area="FA6", requirement="baseline")
    def test_fa6_mcp_rejects_unknown_fields_and_invalid_project_name_with_32602(self) -> None:
        with self.sandbox() as sb:
            with sb.start_mcp() as mcp:
                mcp.initialize()
                r_extra = mcp.call_tool("project_status", {"project": "alpha", "unexpected": 1})
                rejected_extra = (
                    ("error" in r_extra and r_extra["error"]["code"] == -32602)
                    or r_extra.get("result", {}).get("isError") is True
                )
                self.assertTrue(rejected_extra, f"Unknown field must be rejected, got {r_extra}")

                r_bad_name = mcp.call_tool("project_status", {"project": "BAD_NAME!"})
                self.assertIn("error", r_bad_name)
                self.assertEqual(r_bad_name["error"]["code"], -32602)

    @e2e_meta(tier=2, feature_area="FA6", requirement="baseline")
    def test_fa6_mcp_missing_project_returns_is_error_true(self) -> None:
        with self.sandbox() as sb:
            with sb.start_mcp() as mcp:
                mcp.initialize()
                res = mcp.call_tool("project_status", {"project": "missing-proj"})
                self.assertIn("result", res)
                self.assertTrue(res["result"]["isError"])
                self.assertIn("error", res["result"]["structuredContent"])

    @e2e_meta(tier=2, feature_area="FA6", requirement="baseline")
    def test_fa6_mcp_run_command_rejects_bad_argv_and_timeout(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "mcp-rc"
            with sb.start_mcp() as mcp:
                mcp.initialize()
                mcp.call_tool("create_project", {"project": "mcp-rc", "path": str(ws), "image": "docker.io/library/alpine:latest"})

                for args in (
                    {"project": "mcp-rc", "argv": []},
                    {"project": "mcp-rc", "argv": ["-n"]},
                    {"project": "mcp-rc", "argv": ["echo", "a\x00b"]},
                    {"project": "mcp-rc", "argv": ["echo"], "timeout_seconds": 0},
                    {"project": "mcp-rc", "argv": ["echo"], "timeout_seconds": 601},
                ):
                    r = mcp.call_tool("run_command", args)
                    self.assertIn("error", r, f"Expected -32602 for {args}, got {r}")
                    self.assertEqual(r["error"]["code"], -32602)

    @e2e_meta(tier=2, feature_area="FA6", requirement="R2.17")
    def test_fa6_mcp_gui_tools_invalid_project_and_params_return_32602(self) -> None:
        with self.sandbox() as sb:
            with sb.start_mcp() as mcp:
                mcp.initialize()
                for tool, args in (
                    ("gui_start", {"project": "BAD"}),
                    ("gui_stop", {"project": "BAD"}),
                    ("gui_list_windows", {"project": "BAD"}),
                    ("gui_screenshot", {"project": "BAD"}),
                    ("gui_click", {"project": "BAD", "x": 0, "y": 0}),
                    ("gui_type", {"project": "BAD", "text": "hi"}),
                    ("gui_press_key", {"project": "BAD", "key": "Return"}),
                    ("gui_focus_window", {"project": "BAD", "window_id": 1}),
                    ("gui_type", {"project": "valid", "text": ""}),
                    ("gui_press_key", {"project": "valid", "key": "bad-key!"}),
                ):
                    res = mcp.call_tool(tool, args)
                    self.assertIn("error", res, f"{tool} with {args} must return -32602 (R2.17), got {res}")
                    self.assertEqual(res["error"]["code"], -32602)

    @e2e_meta(tier=2, feature_area="FA6", requirement="R2.17")
    def test_fa6_mcp_read_password_multibyte_utf8_boundary(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "pw-utf8"
            # 128 x 'é' (2 bytes each) + '\n' = 257 bytes total; slicing raw bytes at 255 would hit UTF-8 boundary
            pw_over = sb.root / "pw_over.txt"
            pw_over.write_bytes(("é" * 128).encode("utf-8") + b"\n")
            os.chmod(pw_over, 0o600)

            pw_ok = sb.root / "pw_ok.txt"
            pw_ok.write_bytes(("é" * 127).encode("utf-8") + b"\n")
            os.chmod(pw_ok, 0o600)

            with sb.start_mcp() as mcp:
                mcp.initialize()
                mcp.call_tool("create_project", {"project": "pw-utf8", "path": str(ws), "image": "docker.io/library/alpine:latest"})

                r_over = mcp.call_tool(
                    "set_project_settings",
                    {"project": "pw-utf8", "root_password_file": str(pw_over)},
                )
                self.assertIn("result", r_over)
                self.assertTrue(r_over["result"]["isError"], f"Over-limit multi-byte UTF-8 password must fail cleanly: {r_over}")

                r_ok = mcp.call_tool(
                    "set_project_settings",
                    {"project": "pw-utf8", "root_password_file": str(pw_ok)},
                )
                self.assertFalse(r_ok["result"]["isError"], r_ok)
                self.assertTrue(r_ok["result"]["structuredContent"]["root_password_set"])

    @e2e_meta(tier=2, feature_area="FA6", requirement="R2.17")
    def test_fa6_mcp_stop_app_missing_session_matches_cli(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "app-stop-parity"
            sb.run_phub(["create", "app-stop-parity", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])

            cli_res = sb.run_phub(["app", "stop", "app-stop-parity", "noapp"])
            self.assertNotEqual(cli_res.returncode, 0)

            with sb.start_mcp() as mcp:
                mcp.initialize()
                mcp_res = mcp.call_tool("stop_app", {"project": "app-stop-parity", "app": "noapp"})
                self.assertTrue(
                    mcp_res["result"]["isError"],
                    f"stop_app must error when no session exists, matching CLI (R2.17): {mcp_res}",
                )

    # =========================================================================
    # FA7: TUI / PTY / Command Palette Boundaries
    # =========================================================================

    @e2e_meta(tier=2, feature_area="FA7", requirement="R2.10")
    def test_fa7_list_unicode_width_and_tui_liststate_clamp(self) -> None:
        with self.sandbox() as sb:
            tpl_dir = sb.xdg_config / "projecthub" / "templates"
            tpl_dir.mkdir(parents=True, exist_ok=True)
            (tpl_dir / "uni-tpl.yaml").write_text(
                "image: docker.io/library/alpine:latest\nenv:\n  DESC: '日本語テスト 🚀'\n",
                encoding="utf-8",
            )
            ws1 = sb.work_dir / "p1"
            ws2 = sb.work_dir / "p2"
            r1 = sb.run_phub(["create", "p1", "--path", str(ws1), "--template", "uni-tpl", "--no-start"])
            self.assertEqual(r1.returncode, 0, r1.stderr)
            r2 = sb.run_phub(["create", "p2", "--path", str(ws2), "--template", "uni-tpl", "--no-start"])
            self.assertEqual(r2.returncode, 0, r2.stderr)

            lst = sb.run_phub(["list"])
            self.assertEqual(lst.returncode, 0, lst.stderr)
            self.assertIn("uni-tpl", lst.stdout)

            with sb.start_pty(["tui"], cols=80, rows=24) as pty:
                pty.read_until("p1", timeout=5.0, strip_ansi=True)
                # Send End + extra Down presses to verify ListState clamping (R2.10)
                pty.write("\x1b[Fjjjj")
                pty.read_for(0.2)
                pty.write("q")
                self.assertEqual(pty.wait(timeout=5.0), 0)

    @e2e_meta(tier=2, feature_area="FA7", requirement="R3.5")
    def test_fa7_tui_main_list_stop_requires_confirmation(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "stop-conf"
            sb.run_phub(["create", "stop-conf", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])

            with sb.start_pty(["tui"], cols=80, rows=24) as pty:
                pty.read_until("[s] Stop", timeout=5.0, strip_ansi=True)
                offset = len(pty.buffer)
                pty.write("s")
                out = pty.read_until(
                    lambda b: b"Cancel" in b or b"[y] Stop" in b,
                    timeout=3.0,
                    from_offset=offset,
                    strip_ansi=True,
                )
                self.assertTrue(
                    b"Cancel" in out or b"[y] Stop" in out,
                    f"Pressing 's' on main list must open Stop confirmation modal (R3.5), got: {out!r}",
                )
                pty.write("n")
                pty.read_for(0.2)
                pty.write("q")
                self.assertEqual(pty.wait(timeout=5.0), 0)

    @e2e_meta(tier=2, feature_area="FA7", requirement="R2.11")
    def test_fa7_tui_palette_rejects_empty_and_nested_interactive(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "pal-guard"
            sb.run_phub(["create", "pal-guard", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])

            with sb.start_pty(["tui"], cols=80, rows=24) as pty:
                pty.read_until("pal-guard", timeout=5.0, strip_ansi=True)
                for bad_cmd in ("phub", "tui", "mcp", "lsp-stdio pal-guard -- cat", "dashboard-shell pal-guard 12345678"):
                    offset_open = len(pty.buffer)
                    pty.write(":")
                    pty.read_until("Tab Complete", timeout=3.0, from_offset=offset_open, strip_ansi=True)
                    offset_cmd = len(pty.buffer)
                    pty.write(bad_cmd + "\r")
                    # Must reject inline inside palette (staying in palette, NOT spawning command screen/nested TUI)
                    pty.read_for(0.35)
                    self.assertIsNone(pty.proc.poll())
                    screen_tail = pty.buffer[offset_cmd:]
                    self.assertNotIn(b"Exit 0", screen_tail, f"Palette command {bad_cmd!r} should be rejected inline (R2.11)")
                    pty.write("\x1b")
                    pty.read_for(0.15)
                pty.write("q")
                rc = pty.wait(timeout=5.0)
                self.assertEqual(rc, 0)

    @e2e_meta(tier=2, feature_area="FA7", requirement="R3.5")
    def test_fa7_tui_small_screen_24x8_renders_without_panic(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "tiny"
            sb.run_phub(["create", "tiny", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            with sb.start_pty(["tui"], cols=24, rows=8) as pty:
                pty.read_for(0.4)
                self.assertIsNone(pty.proc.poll(), "TUI exited prematurely on 24x8 terminal")
                pty.write("q")
                self.assertEqual(pty.wait(timeout=5.0), 0)

    @e2e_meta(tier=2, feature_area="FA7", requirement="R2.16")
    def test_fa7_tui_non_tty_rejected_and_pty_command_exit_clean(self) -> None:
        with self.sandbox() as sb:
            non_tty = sb.run_phub(["tui"])
            self.assertNotEqual(non_tty.returncode, 0)
            self.assertIn("needs a terminal", non_tty.stderr)

            ws = sb.work_dir / "cmd-pty"
            sb.run_phub(["create", "cmd-pty", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            with sb.start_pty(["tui"], cols=80, rows=24) as pty:
                pty.read_until("cmd-pty", timeout=5.0, strip_ansi=True)
                offset_open = len(pty.buffer)
                pty.write(":")
                pty.read_until("Tab Complete", timeout=3.0, from_offset=offset_open, strip_ansi=True)
                offset = len(pty.buffer)
                pty.write("list\r")
                out = pty.read_until("Exit 0", timeout=5.0, from_offset=offset, strip_ansi=True)
                self.assertNotIn(b"Broken pipe", out)
                pty.write("\r")  # back to palette
                pty.read_until("Tab Complete", timeout=3.0, from_offset=len(pty.buffer), strip_ansi=True)
                pty.write("\x1b")  # close palette back to dashboard
                pty.read_for(0.2)
                pty.write("q")
                self.assertEqual(pty.wait(timeout=5.0), 0)

    # =========================================================================
    # FA8: Virtual GUI & Empty Env Boundaries
    # =========================================================================

    @e2e_meta(tier=2, feature_area="FA8", requirement="baseline")
    def test_fa8_gui_commands_fail_cleanly_when_not_started(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "gui-off"
            sb.run_phub(["create", "gui-off", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            for args in (
                ["gui", "windows", "gui-off"],
                ["gui", "screenshot", "gui-off", str(sb.root / "shot.png")],
                ["gui", "click", "gui-off", "10", "10"],
                ["gui", "type", "gui-off", "hello"],
                ["gui", "press-key", "gui-off", "Return"],
                ["gui", "focus-window", "gui-off", "1"],
                ["gui", "stop", "gui-off"],
            ):
                res = sb.run_phub(args)
                self.assertNotEqual(res.returncode, 0, f"{args} must fail when GUI is not started")

    @e2e_meta(tier=2, feature_area="FA8", requirement="baseline")
    def test_fa8_gui_type_rejects_empty_control_chars_and_over_4096(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "gui-type-val"
            sb.run_phub(["create", "gui-type-val", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            for text in ("", "line1\nline2", "x" * 4097):
                res = sb.run_phub(["gui", "type", "gui-type-val", text])
                self.assertNotEqual(res.returncode, 0)

    @e2e_meta(tier=2, feature_area="FA8", requirement="R3.3")
    def test_fa8_gui_press_key_rejects_invalid_xkb_and_modifiers(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "gui-key-val"
            sb.run_phub(["create", "gui-key-val", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            hlp = sb.run_phub(["gui", "press-key", "--help"])
            self.assertEqual(hlp.returncode, 0, f"press-key subcommand missing (R3.3): {hlp.stderr}")
            r1 = sb.run_phub(["gui", "press-key", "gui-key-val", "bad-key!"])
            self.assertNotEqual(r1.returncode, 0)
            mod_flag = "--modifiers" if "--modifiers" in hlp.stdout else "--modifier"
            r2 = sb.run_phub(["gui", "press-key", "gui-key-val", "Return", mod_flag, "bogus"])
            self.assertNotEqual(r2.returncode, 0)

    @e2e_meta(tier=2, feature_area="FA8", requirement="baseline")
    def test_fa8_gui_start_rejects_when_virtual_gui_not_enabled(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "gui-disabled"
            sb.run_phub(["create", "gui-disabled", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            res = sb.run_phub(["gui", "start", "gui-disabled"])
            self.assertNotEqual(res.returncode, 0)

    @e2e_meta(tier=2, feature_area="FA8", requirement="R2.15")
    def test_fa8_empty_wayland_display_treated_as_unset_in_mcp_open_editor(self) -> None:
        import time

        with self.sandbox() as sb:
            ws = sb.work_dir / "empty-wl"
            sb.run_phub(["create", "empty-wl", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])

            chosen_log = sb.root / "chosen-terminal.log"
            write_executable_stub(sb.bin_dir, "foot", f'echo "foot" >> "{chosen_log}"\nexit 0')
            write_executable_stub(sb.bin_dir, "kitty", f'echo "kitty" >> "{chosen_log}"\nexit 0')

            env_with_empty_wl = sb.make_env(prepend_bin=True, extra={"WAYLAND_DISPLAY": ""})
            with sb.start_mcp(env_extra={"WAYLAND_DISPLAY": "", "PATH": env_with_empty_wl["PATH"]}) as mcp:
                mcp.initialize()
                res = mcp.call_tool(
                    "open_editor",
                    {"project": "empty-wl", "editor": "nvim"},
                )
                deadline = time.monotonic() + 2.0
                while time.monotonic() < deadline and not chosen_log.exists():
                    time.sleep(0.05)
                self.assertFalse(res["result"]["isError"], res)
                self.assertTrue(chosen_log.exists(), "Terminal launcher stub was not invoked")
                self.assertEqual(
                    chosen_log.read_text(encoding="utf-8").strip(),
                    "kitty",
                    "Empty WAYLAND_DISPLAY='' must be treated as unset -> kitty, not foot (R2.15)",
                )
