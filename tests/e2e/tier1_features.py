"""Tier 1: Feature Coverage (>=5 tests per Feature Area FA1-FA8, >=40 total)."""

from __future__ import annotations

import json
import os
import stat
import subprocess
from pathlib import Path

from fixtures import minimal_projecthub_yaml, read_registry
from harness import (
    EXPECTED_MCP_TOOLS,
    REPO_ROOT,
    E2ETestCase,
    e2e_meta,
    host_has_image,
    podman_available,
)

ALPINE_IMAGE = "docker.io/library/alpine:latest"


class Tier1FeatureTests(E2ETestCase):
    """Tier 1 happy-path opaque-box feature tests across FA1-FA8."""

    # =========================================================================
    # FA1: CLI Entrypoint, Help/Version, --update/--remove, run, doctor, etc.
    # =========================================================================

    @e2e_meta(tier=1, feature_area="FA1", requirement="R3.2")
    def test_fa1_phub_version_and_short_flags(self) -> None:
        with self.sandbox() as sb:
            for flag in ("--version", "-v", "-V"):
                res = sb.run_phub([flag])
                self.assertEqual(res.returncode, 0, res.stderr)
                self.assertEqual(res.stdout.strip(), "phub 0.4.1")

    @e2e_meta(tier=1, feature_area="FA1", requirement="baseline")
    def test_fa1_phub_non_tty_no_args_prints_help(self) -> None:
        with self.sandbox() as sb:
            res = sb.run_phub([])
            self.assertEqual(res.returncode, 0, res.stderr)
            self.assertIn("Manage isolated Linux project environments", res.stdout)
            self.assertIn("create", res.stdout)
            self.assertIn("doctor", res.stdout)

    @e2e_meta(tier=1, feature_area="FA1", requirement="R1.3")
    def test_fa1_phub_mcp_version_help_and_rejected_maintenance(self) -> None:
        with self.sandbox() as sb:
            ver = sb.run_phub_mcp_cli(["--version"])
            self.assertEqual(ver.returncode, 0, ver.stderr)
            self.assertEqual(ver.stdout.strip(), "phub 0.4.1")

            hlp = sb.run_phub_mcp_cli(["--help"])
            self.assertEqual(hlp.returncode, 0, hlp.stderr)

            for bad_flag in ("--update", "update", "--remove", "remove"):
                res = sb.run_phub_mcp_cli([bad_flag])
                self.assertNotEqual(
                    res.returncode,
                    0,
                    f"phub-mcp {bad_flag} must be rejected (R1.3), got stdout={res.stdout!r}",
                )

    @e2e_meta(tier=1, feature_area="FA1", requirement="baseline")
    def test_fa1_templates_and_custom_user_template(self) -> None:
        with self.sandbox() as sb:
            tpl_dir = sb.xdg_config / "projecthub" / "templates"
            tpl_dir.mkdir(parents=True, exist_ok=True)
            (tpl_dir / "custom-e2e.yaml").write_text(
                "image: docker.io/library/alpine:latest\n"
                "env:\n"
                "  CUSTOM_TPL: '1'\n",
                encoding="utf-8",
            )
            res = sb.run_phub(["templates"])
            self.assertEqual(res.returncode, 0, res.stderr)
            self.assertIn("ubuntu", res.stdout)
            self.assertIn("custom-e2e", res.stdout)
            self.assertIn("docker.io/library/alpine:latest", res.stdout)
            self.assertNotIn("custom-e2e  invalid", res.stdout)

    @e2e_meta(tier=1, feature_area="FA1", requirement="baseline")
    def test_fa1_catalog_all_and_os_filter(self) -> None:
        with self.sandbox() as sb:
            all_res = sb.run_phub(["catalog"])
            self.assertEqual(all_res.returncode, 0, all_res.stderr)
            self.assertIn("ubuntu-24.04", all_res.stdout)
            self.assertIn("alpine-3.23", all_res.stdout)

            os_res = sb.run_phub(["catalog", "--os", "ubuntu-24.04"])
            self.assertEqual(os_res.returncode, 0, os_res.stderr)
            self.assertIn("node-22", os_res.stdout)
            self.assertIn("python-3.12", os_res.stdout)

    @e2e_meta(tier=1, feature_area="FA1", requirement="R3.6")
    def test_fa1_doctor_and_images_diagnostics(self) -> None:
        with self.sandbox(enable_podman=True) as sb:
            doc = sb.run_phub(["doctor"])
            self.assertEqual(doc.returncode, 0, doc.stderr)
            for check_name in ("Podman", "Rootless", "OCI runtime", "subuid", "subgid", "X11", "Wayland"):
                self.assertIn(check_name, doc.stdout)
            if podman_available():
                imgs = sb.run_phub(["images"])
                self.assertEqual(imgs.returncode, 0, imgs.stderr)
                if host_has_image("docker.io/library/alpine:latest"):
                    self.assertIn("alpine", imgs.stdout)

    # =========================================================================
    # FA2: Project Lifecycle, Registry, Workspace Identity & Recovery
    # =========================================================================

    @e2e_meta(tier=1, feature_area="FA2", requirement="baseline")
    def test_fa2_create_no_start_creates_yaml_and_registry(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "alpha"
            res = sb.run_phub(["create", "alpha", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            self.assertEqual(res.returncode, 0, res.stderr)
            self.assertIn("Created alpha at", res.stdout)
            self.assertTrue((ws / "projecthub.yaml").is_file())
            reg = read_registry(sb.data_dir)
            self.assertEqual(len(reg["projects"]), 1)
            self.assertEqual(reg["projects"][0]["name"], "alpha")
            self.assertEqual(reg["projects"][0]["workspace_path"], str(ws.resolve()))

    @e2e_meta(tier=1, feature_area="FA2", requirement="baseline")
    def test_fa2_list_empty_table_and_json(self) -> None:
        with self.sandbox() as sb:
            empty_txt = sb.run_phub(["list"])
            self.assertEqual(empty_txt.returncode, 0, empty_txt.stderr)
            self.assertIn("No registered projects", empty_txt.stdout)

            empty_json = sb.run_phub(["list", "--json"])
            self.assertEqual(empty_json.returncode, 0, empty_json.stderr)
            self.assertEqual(json.loads(empty_json.stdout), [])

            ws = sb.work_dir / "beta"
            c_res = sb.run_phub(["create", "beta", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            self.assertEqual(c_res.returncode, 0, c_res.stderr)

            tbl = sb.run_phub(["list"])
            self.assertEqual(tbl.returncode, 0, tbl.stderr)
            self.assertIn("NAME", tbl.stdout)
            self.assertIn("beta", tbl.stdout)

            js = sb.run_phub(["list", "--json"])
            self.assertEqual(js.returncode, 0, js.stderr)
            items = json.loads(js.stdout)
            self.assertEqual(len(items), 1)
            self.assertEqual(items[0]["name"], "beta")
            self.assertEqual(items[0]["state"], "not-created")

    @e2e_meta(tier=1, feature_area="FA2", requirement="baseline")
    def test_fa2_status_unstarted_project(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "gamma"
            sb.run_phub(["create", "gamma", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            st = sb.run_phub(["status", "gamma"])
            self.assertEqual(st.returncode, 0, st.stderr)
            self.assertIn("Project", st.stdout)
            self.assertIn("gamma", st.stdout)
            self.assertIn("not-created", st.stdout)

    @e2e_meta(tier=1, feature_area="FA2", requirement="baseline")
    def test_fa2_init_existing_dir_and_subdir_resolution(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "delta"
            sub = ws / "nested" / "dir"
            sub.mkdir(parents=True)
            (ws / "projecthub.yaml").write_text(minimal_projecthub_yaml("delta"), encoding="utf-8")

            init_res = sb.run_phub(["init", "--path", str(ws)])
            self.assertEqual(init_res.returncode, 0, init_res.stderr)
            self.assertIn("Registered delta at", init_res.stdout)

            st = sb.run_phub(["status"], cwd=sub)
            self.assertEqual(st.returncode, 0, st.stderr)
            self.assertIn("delta", st.stdout)

    @e2e_meta(tier=1, feature_area="FA2", requirement="R2.6")
    def test_fa2_init_refresh_identity_rebinds_recreated_workspace(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "rebind"
            c_res = sb.run_phub(["create", "rebind", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            self.assertEqual(c_res.returncode, 0, c_res.stderr)
            old_identity = read_registry(sb.data_dir)["projects"][0]["workspace_identity"]

            yaml_text = (ws / "projecthub.yaml").read_text(encoding="utf-8")
            backup = sb.work_dir / "rebind-old"
            ws.rename(backup)
            ws.mkdir()
            (ws / "projecthub.yaml").write_text(yaml_text, encoding="utf-8")

            # Without --refresh-identity, identity change is detected
            st_fail = sb.run_phub(["status", "rebind"])
            self.assertNotEqual(st_fail.returncode, 0)

            # With --refresh-identity in non-TTY without --yes, confirmation fails cleanly
            ref_no_yes = sb.run_phub(["init", "--path", str(ws), "--refresh-identity"])
            self.assertNotEqual(ref_no_yes.returncode, 0)

            # With --refresh-identity --yes, identity updates cleanly
            ref_res = sb.run_phub(["init", "--path", str(ws), "--refresh-identity", "--yes"])
            self.assertEqual(ref_res.returncode, 0, ref_res.stderr)
            new_identity = read_registry(sb.data_dir)["projects"][0]["workspace_identity"]
            self.assertNotEqual(old_identity, new_identity)

            st_ok = sb.run_phub(["status", "rebind"])
            self.assertEqual(st_ok.returncode, 0, st_ok.stderr)

    @e2e_meta(tier=1, feature_area="FA2", requirement="baseline")
    def test_fa2_clean_and_delete_with_yes(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "ephemeral"
            sb.run_phub(["create", "ephemeral", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            (ws / "code.txt").write_text("keep-on-clean\n", encoding="utf-8")

            cln = sb.run_phub(["clean", "--yes", "ephemeral"])
            self.assertEqual(cln.returncode, 0, cln.stderr)
            self.assertIn("Cleaned ephemeral", cln.stdout)
            self.assertTrue((ws / "code.txt").is_file())

            dlt = sb.run_phub(["delete", "--yes", "ephemeral"])
            self.assertEqual(dlt.returncode, 0, dlt.stderr)
            self.assertIn("Deleted ephemeral", dlt.stdout)
            self.assertFalse(ws.exists())
            self.assertEqual(read_registry(sb.data_dir)["projects"], [])

    # =========================================================================
    # FA3: Configuration, config.env, settings, devices & Provisioning
    # =========================================================================

    @e2e_meta(tier=1, feature_area="FA3", requirement="baseline")
    def test_fa3_settings_view_and_update_terminal_shell(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "cfg-proj"
            sb.run_phub(["create", "cfg-proj", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])

            upd = sb.run_phub(["settings", "cfg-proj", "--terminal", "kitty", "--shell", "fish"])
            self.assertEqual(upd.returncode, 0, upd.stderr)
            self.assertIn("kitty", upd.stdout)
            self.assertIn("fish", upd.stdout)

            view = sb.run_phub(["settings", "cfg-proj"])
            self.assertEqual(view.returncode, 0, view.stderr)
            self.assertIn("kitty", view.stdout)
            self.assertIn("fish", view.stdout)
            self.assertIn("Disabled", view.stdout)

    @e2e_meta(tier=1, feature_area="FA3", requirement="baseline")
    def test_fa3_settings_root_password_file_and_clear(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "pw-proj"
            pw_file = sb.root / "secret.pw"
            pw_file.write_text("s3cr3t-pass\n", encoding="utf-8")
            os.chmod(pw_file, 0o600)

            with sb.start_mcp() as mcp:
                mcp.initialize()
                c = mcp.call_tool(
                    "create_project",
                    {"project": "pw-proj", "path": str(ws), "image": "docker.io/library/alpine:latest"},
                )
                self.assertFalse(c["result"]["isError"], c)

                s = mcp.call_tool(
                    "set_project_settings",
                    {"project": "pw-proj", "root_password_file": str(pw_file)},
                )
                self.assertFalse(s["result"]["isError"], s)
                self.assertTrue(s["result"]["structuredContent"]["root_password_set"])

            clr = sb.run_phub(["settings", "pw-proj", "--clear-root-password"])
            self.assertEqual(clr.returncode, 0, clr.stderr)
            self.assertIn("Disabled", clr.stdout)

    @e2e_meta(tier=1, feature_area="FA3", requirement="baseline")
    def test_fa3_devices_scan_runs_cleanly(self) -> None:
        with self.sandbox() as sb:
            res = sb.run_phub(["devices", "scan"])
            self.assertEqual(res.returncode, 0, res.stderr)
            self.assertTrue(
                "No supported devices found." in res.stdout or "/dev/" in res.stdout,
                res.stdout,
            )

    @e2e_meta(tier=1, feature_area="FA3", requirement="baseline")
    def test_fa3_config_valid_env_workspace_and_setup_loads(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "valid-cfg"
            ws.mkdir()
            (ws / "projecthub.yaml").write_text(
                minimal_projecthub_yaml(
                    "valid-cfg",
                    extra_yaml=(
                        "workspace:\n"
                        "  container_path: /app/work\n"
                        "env:\n"
                        "  MY_FLAG: '1'\n"
                        "  _UNDER_SCORE: ok\n"
                        "setup:\n"
                        "  - echo ready\n"
                    ),
                ),
                encoding="utf-8",
            )
            init_res = sb.run_phub(["init", "--path", str(ws)])
            self.assertEqual(init_res.returncode, 0, init_res.stderr)
            st = sb.run_phub(["status", "valid-cfg"])
            self.assertEqual(st.returncode, 0, st.stderr)
            self.assertIn("valid-cfg", st.stdout)

    @e2e_meta(tier=1, feature_area="FA3", requirement="baseline")
    def test_fa3_create_with_os_packages_and_access_no_start(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "prov-cfg"
            res = sb.run_phub([
                "create",
                "prov-cfg",
                "--path",
                str(ws),
                "--os",
                "alpine-3.23",
                "--package",
                "python-3.12",
                "--skip-package",
                "nano",
                "--access",
                "isolated",
                "--no-start",
            ])
            self.assertEqual(res.returncode, 0, res.stderr)
            yaml_content = (ws / "projecthub.yaml").read_text(encoding="utf-8")
            self.assertIn("alpine-3.23", yaml_content)
            self.assertIn("python-3.12", yaml_content)
            self.assertIn("isolated", yaml_content)

    # =========================================================================
    # FA4: Tasks, Sidecars, Isolated Networking & Runtime Activity
    # =========================================================================

    @e2e_meta(tier=1, feature_area="FA4", requirement="baseline")
    def test_fa4_task_set_start_and_list(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "task-p"
            sb.run_phub(["create", "task-p", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])

            empty = sb.run_phub(["task", "list", "task-p"])
            self.assertEqual(empty.returncode, 0, empty.stderr)
            self.assertIn("No tasks configured", empty.stdout)

            add = sb.run_phub(["task", "set", "task-p", "boot", "--trigger", "start", "--command", "echo booted"])
            self.assertEqual(add.returncode, 0, add.stderr)
            self.assertIn("Saved boot", add.stdout)

            lst = sb.run_phub(["task", "list", "task-p"])
            self.assertEqual(lst.returncode, 0, lst.stderr)
            self.assertIn("boot", lst.stdout)
            self.assertIn("On start", lst.stdout)
            self.assertIn("echo booted", lst.stdout)

    @e2e_meta(tier=1, feature_area="FA4", requirement="baseline")
    def test_fa4_task_set_all_five_triggers(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "task-all"
            sb.run_phub(["create", "task-all", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])

            cases = [
                ["task", "set", "task-all", "t-start", "--trigger", "start", "--command", "true"],
                ["task", "set", "task-all", "t-every", "--trigger", "every", "--time", "15m", "--command", "true"],
                ["task", "set", "task-all", "t-daily", "--trigger", "daily", "--time", "04:30", "--timezone", "UTC", "--command", "true"],
                ["task", "set", "task-all", "t-hourly", "--trigger", "hourly", "--time", "05", "--timezone", "UTC", "--command", "true"],
                ["task", "set", "task-all", "t-stop", "--trigger", "stop", "--time", "10", "--command", "true"],
            ]
            for cmd in cases:
                r = sb.run_phub(cmd)
                self.assertEqual(r.returncode, 0, f"{cmd}: {r.stderr}")

            lst = sb.run_phub(["task", "list", "task-all"])
            self.assertEqual(lst.returncode, 0, lst.stderr)
            for name in ("t-start", "t-every", "t-daily", "t-hourly", "t-stop"):
                self.assertIn(name, lst.stdout)

    @e2e_meta(tier=1, feature_area="FA4", requirement="baseline")
    def test_fa4_task_remove(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "task-rm"
            sb.run_phub(["create", "task-rm", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            sb.run_phub(["task", "set", "task-rm", "worker", "--trigger", "start", "--command", "sleep 1"])
            rm = sb.run_phub(["task", "remove", "task-rm", "worker"])
            self.assertEqual(rm.returncode, 0, rm.stderr)
            self.assertIn("Removed worker", rm.stdout)
            lst = sb.run_phub(["task", "list", "task-rm"])
            self.assertIn("No tasks configured", lst.stdout)

    @e2e_meta(tier=1, feature_area="FA4", requirement="R2.2")
    def test_fa4_sidecar_service_isolated_ports_config_valid(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "sidecar-cfg"
            ws.mkdir()
            (ws / "projecthub.yaml").write_text(
                minimal_projecthub_yaml(
                    "sidecar-cfg",
                    extra_yaml=(
                        "capabilities:\n"
                        "  network: isolated\n"
                        "  ports:\n"
                        "    16379: 6379\n"
                        "services:\n"
                        "  redis:\n"
                        "    image: docker.io/library/redis:7-alpine\n"
                    ),
                ),
                encoding="utf-8",
            )
            init_res = sb.run_phub(["init", "--path", str(ws)])
            self.assertEqual(init_res.returncode, 0, init_res.stderr)
            with sb.start_mcp() as mcp:
                mcp.initialize()
                cfg = mcp.call_tool("get_project_config", {"project": "sidecar-cfg"})
                self.assertFalse(cfg["result"]["isError"], cfg)
                sc = cfg["result"]["structuredContent"]["config"]
                self.assertEqual(sc["capabilities"]["network"], "isolated")
                self.assertIn("redis", sc["services"])

    @e2e_meta(tier=1, feature_area="FA4", requirement="baseline")
    def test_fa4_mcp_runtime_activity_unstarted(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "act-p"
            sb.run_phub(["create", "act-p", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            with sb.start_mcp() as mcp:
                mcp.initialize()
                res = mcp.call_tool("runtime_activity", {"project": "act-p"})
                self.assertFalse(res["result"]["isError"], res)
                sc = res["result"]["structuredContent"]
                self.assertEqual(sc["project"], "act-p")
                self.assertEqual(sc["state"], "not-created")

    # =========================================================================
    # FA5: Snapshots, Export/Import & Desktop App Export
    # =========================================================================

    @e2e_meta(tier=1, feature_area="FA5", requirement="baseline")
    def test_fa5_exported_apps_and_unexport_missing(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "apps-p"
            sb.run_phub(["create", "apps-p", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])

            ea = sb.run_phub(["exported-apps", "apps-p"])
            self.assertEqual(ea.returncode, 0, ea.stderr)
            self.assertIn("No exported apps for apps-p", ea.stdout)

            un = sb.run_phub(["unexport-app", "apps-p", "ghost"])
            self.assertEqual(un.returncode, 0, un.stderr)
            self.assertIn("No launcher named ghost", un.stdout)

    @e2e_meta(tier=1, feature_area="FA5", requirement="baseline")
    def test_fa5_mcp_list_apps_empty(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "mcp-apps"
            sb.run_phub(["create", "mcp-apps", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            with sb.start_mcp() as mcp:
                mcp.initialize()
                res = mcp.call_tool("list_apps", {"project": "mcp-apps"})
                self.assertFalse(res["result"]["isError"], res)
                self.assertEqual(res["result"]["structuredContent"]["apps"], [])

    @e2e_meta(tier=1, feature_area="FA5", requirement="baseline")
    def test_fa5_mcp_unexport_app_missing_returns_removed_false(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "unexp-p"
            sb.run_phub(["create", "unexp-p", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            with sb.start_mcp() as mcp:
                mcp.initialize()
                res = mcp.call_tool("unexport_app", {"project": "unexp-p", "app": "nope"})
                self.assertFalse(res["result"]["isError"], res)
                self.assertFalse(res["result"]["structuredContent"]["removed"])

    @e2e_meta(tier=1, feature_area="FA5", requirement="baseline")
    def test_fa5_export_unstarted_project_errors_cleanly(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "exp-unstarted"
            out = sb.root / "out.phub.tar.zst"
            out.write_bytes(b"already-exists")
            sb.run_phub(["create", "exp-unstarted", "--path", str(ws), "--image", "localhost/nonexistent-e2e:missing", "--no-start"])
            res = sb.run_phub(["export", "exp-unstarted", "--output", str(out)])
            self.assertNotEqual(res.returncode, 0)
            self.assertEqual(out.read_bytes(), b"already-exists")

    @e2e_meta(tier=1, feature_area="FA5", requirement="baseline")
    def test_fa5_snapshot_unstarted_project_errors_cleanly(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "snap-unstarted"
            sb.run_phub(["create", "snap-unstarted", "--path", str(ws), "--image", "localhost/nonexistent-e2e:missing", "--no-start"])
            res = sb.run_phub(["snapshot", "snap-unstarted", "--tag", "bad tag!"])
            self.assertNotEqual(res.returncode, 0)

    # =========================================================================
    # FA6: MCP JSON-RPC 2.0 Server & All 56 Tools
    # =========================================================================

    @e2e_meta(tier=1, feature_area="FA6", requirement="R3.2")
    def test_fa6_mcp_initialize_and_all_56_tools_list(self) -> None:
        with self.sandbox() as sb:
            with sb.start_mcp() as mcp:
                init_res = mcp.initialize()
                self.assertEqual(init_res["protocolVersion"], "2025-11-25")
                self.assertEqual(init_res["serverInfo"]["name"], "projecthub")
                self.assertEqual(init_res["serverInfo"]["version"], "0.4.1")

                tools = mcp.list_tools()
                names = {t["name"] for t in tools}
                self.assertEqual(len(tools), 56, f"Expected 56 MCP tools, got {len(tools)}")
                self.assertEqual(names, EXPECTED_MCP_TOOLS)

    @e2e_meta(tier=1, feature_area="FA6", requirement="baseline")
    def test_fa6_phub_mcp_subcommand_matches_standalone(self) -> None:
        with self.sandbox() as sb:
            with sb.start_mcp(use_phub_subcommand=True) as mcp:
                init_res = mcp.initialize()
                self.assertEqual(init_res["serverInfo"]["name"], "projecthub")
                tools = mcp.list_tools()
                self.assertEqual({t["name"] for t in tools}, EXPECTED_MCP_TOOLS)

    @e2e_meta(tier=1, feature_area="FA6", requirement="baseline")
    def test_fa6_mcp_read_only_tools_call(self) -> None:
        with self.sandbox(enable_podman=True) as sb:
            with sb.start_mcp() as mcp:
                mcp.initialize()
                lp = mcp.call_tool("list_projects")
                self.assertFalse(lp["result"]["isError"], lp)
                self.assertEqual(lp["result"]["structuredContent"]["projects"], [])

                lt = mcp.call_tool("list_templates")
                self.assertFalse(lt["result"]["isError"], lt)
                self.assertTrue(len(lt["result"]["structuredContent"]["templates"]) >= 1)

                cat = mcp.call_tool("environment_catalog", {"os": "alpine-3.23"})
                self.assertFalse(cat["result"]["isError"], cat)
                self.assertEqual(cat["result"]["structuredContent"]["selected_os"], "alpine-3.23")

                dev = mcp.call_tool("scan_devices")
                self.assertFalse(dev["result"]["isError"], dev)
                self.assertIn("devices", dev["result"]["structuredContent"])

                doc = mcp.call_tool("doctor")
                self.assertFalse(doc["result"]["isError"], doc)
                self.assertTrue(len(doc["result"]["structuredContent"]["checks"]) >= 8)

                if podman_available():
                    imgs = mcp.call_tool("list_images")
                    self.assertFalse(imgs["result"]["isError"], imgs)
                    self.assertIn("images", imgs["result"]["structuredContent"])

    @e2e_meta(tier=1, feature_area="FA6", requirement="baseline")
    def test_fa6_mcp_project_metadata_crud_tools(self) -> None:
        with self.sandbox() as sb:
            ws1 = sb.work_dir / "mcp-c"
            ws2 = sb.work_dir / "mcp-r"
            ws2.mkdir()
            (ws2 / "projecthub.yaml").write_text(minimal_projecthub_yaml("mcp-r"), encoding="utf-8")

            with sb.start_mcp() as mcp:
                mcp.initialize()
                c = mcp.call_tool(
                    "create_project",
                    {"project": "mcp-c", "path": str(ws1), "image": "docker.io/library/alpine:latest"},
                )
                self.assertFalse(c["result"]["isError"], c)

                r = mcp.call_tool("register_project", {"path": str(ws2)})
                self.assertFalse(r["result"]["isError"], r)

                cfg = mcp.call_tool("get_project_config", {"project": "mcp-c"})
                self.assertFalse(cfg["result"]["isError"], cfg)

                upd = mcp.call_tool(
                    "update_project_config",
                    {"project": "mcp-c", "patch": {"env": {"E2E_VAR": "yes"}}},
                )
                self.assertFalse(upd["result"]["isError"], upd)
                self.assertTrue(upd["result"]["structuredContent"]["saved"])

                gs = mcp.call_tool("get_project_settings", {"project": "mcp-c"})
                self.assertFalse(gs["result"]["isError"], gs)
                ss = mcp.call_tool(
                    "set_project_settings",
                    {"project": "mcp-c", "emulator": "kitty", "shell": "bash"},
                )
                self.assertFalse(ss["result"]["isError"], ss)
                self.assertEqual(ss["result"]["structuredContent"]["terminal"]["emulator"], "kitty")

                cln = mcp.call_tool("clean_project", {"project": "mcp-c", "confirm": "mcp-c"})
                self.assertFalse(cln["result"]["isError"], cln)
                dlt = mcp.call_tool("delete_project", {"project": "mcp-c", "confirm": "mcp-c"})
                self.assertFalse(dlt["result"]["isError"], dlt)

    @e2e_meta(tier=1, feature_area="FA6", requirement="baseline")
    def test_fa6_mcp_task_and_gui_enable_tools(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "mcp-tasks"
            with sb.start_mcp() as mcp:
                mcp.initialize()
                mcp.call_tool(
                    "create_project",
                    {"project": "mcp-tasks", "path": str(ws), "image": "docker.io/library/alpine:latest"},
                )
                st = mcp.call_tool(
                    "set_task",
                    {
                        "project": "mcp-tasks",
                        "name": "ping",
                        "task": {"trigger": "start", "command": "echo ok"},
                    },
                )
                self.assertFalse(st["result"]["isError"], st)

                lt = mcp.call_tool("list_tasks", {"project": "mcp-tasks"})
                self.assertFalse(lt["result"]["isError"], lt)
                self.assertIn("ping", lt["result"]["structuredContent"]["tasks"])

                rt = mcp.call_tool("remove_task", {"project": "mcp-tasks", "name": "ping"})
                self.assertFalse(rt["result"]["isError"], rt)

                ge = mcp.call_tool("gui_enable", {"project": "mcp-tasks"})
                self.assertFalse(ge["result"]["isError"], ge)
                cfg = mcp.call_tool("get_project_config", {"project": "mcp-tasks"})
                self.assertTrue(cfg["result"]["structuredContent"]["config"]["capabilities"]["virtual_gui"])

    @e2e_meta(tier=1, feature_area="FA6", requirement="baseline")
    def test_fa6_mcp_empty_path_startup(self) -> None:
        with self.sandbox() as sb:
            with sb.start_mcp(env_extra={"PATH": ""}) as mcp:
                mcp.initialize()
                tools = mcp.list_tools()
                self.assertEqual(len(tools), 56)
                lt = mcp.call_tool("list_templates")
                self.assertFalse(lt["result"]["isError"], lt)

    # =========================================================================
    # FA7: Terminal PTY, TUI, tmux, OSC 777 & LSP
    # =========================================================================

    @e2e_meta(tier=1, feature_area="FA7", requirement="baseline")
    def test_fa7_tui_launches_and_exits_on_q(self) -> None:
        with self.sandbox() as sb:
            with sb.start_pty(["tui"], cols=80, rows=24) as pty:
                pty.read_until("ProjectHub", timeout=5.0)
                pty.write("q")
                rc = pty.wait(timeout=5.0)
                self.assertEqual(rc, 0)

    @e2e_meta(tier=1, feature_area="FA7", requirement="baseline")
    def test_fa7_tui_empty_state_renders_cleanly(self) -> None:
        with self.sandbox() as sb:
            with sb.start_pty([], cols=80, rows=24) as pty:
                out = pty.read_until("ProjectHub", timeout=5.0)
                self.assertIn(b"ProjectHub", out)
                pty.write("\x1b")  # Esc
                rc = pty.wait(timeout=5.0)
                self.assertEqual(rc, 0)

    @e2e_meta(tier=1, feature_area="FA7", requirement="baseline")
    def test_fa7_tui_command_palette_opens_and_closes(self) -> None:
        with self.sandbox() as sb:
            with sb.start_pty(["tui"], cols=80, rows=24) as pty:
                pty.read_until("ProjectHub", timeout=5.0, strip_ansi=True)
                offset = len(pty.buffer)
                pty.write(":")
                pty.read_until("Tab Complete", timeout=5.0, from_offset=offset, strip_ansi=True)
                pty.write("\x1b")  # close palette
                pty.read_for(0.2)
                pty.write("q")
                rc = pty.wait(timeout=5.0)
                self.assertEqual(rc, 0)

    @e2e_meta(tier=1, feature_area="FA7", requirement="R3.5")
    def test_fa7_tui_project_flag_nonexistent_errors_cleanly(self) -> None:
        with self.sandbox() as sb:
            with sb.start_pty(["tui", "--project", "nonexistent"], cols=80, rows=24) as pty:
                rc = pty.wait(timeout=5.0)
                self.assertNotEqual(rc, 0)

    @e2e_meta(tier=1, feature_area="FA7", requirement="R3.6")
    def test_fa7_lsp_shim_help_and_run_direct_command_parsing(self) -> None:
        with self.sandbox() as sb:
            hlp = sb.run_phub(["lsp-shim", "--help"])
            self.assertEqual(hlp.returncode, 0, hlp.stderr)
            self.assertIn("--map-uris", hlp.stdout)

            ws = sb.work_dir / "runparse"
            sb.run_phub(["create", "runparse", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            # Must NOT treat `grep` as a missing project name when inside workspace (R3.6)
            res = sb.run_phub(["run", "grep", "--", "-n"], cwd=ws)
            self.assertNotEqual(res.returncode, 0)
            self.assertNotIn('Project "grep" is not registered', res.stderr)

    # =========================================================================
    # FA8: Virtual GUI Parity & Repo Release Metadata
    # =========================================================================

    @e2e_meta(tier=1, feature_area="FA8", requirement="R3.3")
    def test_fa8_gui_enable_command_and_subcommands_in_help(self) -> None:
        with self.sandbox() as sb:
            hlp = sb.run_phub(["gui", "--help"])
            self.assertEqual(hlp.returncode, 0, hlp.stderr)
            for sub in ("enable", "start", "stop", "view", "windows", "screenshot", "click", "type", "press-key", "focus-window"):
                self.assertIn(sub, hlp.stdout, f"Missing gui subcommand {sub!r} in help")

            ws = sb.work_dir / "gui-proj"
            sb.run_phub(["create", "gui-proj", "--path", str(ws), "--image", "docker.io/library/alpine:latest", "--no-start"])
            en = sb.run_phub(["gui", "enable", "gui-proj"])
            self.assertEqual(en.returncode, 0, en.stderr)
            self.assertIn("Private GUI enabled", en.stdout)
            yaml_text = (ws / "projecthub.yaml").read_text(encoding="utf-8")
            self.assertIn("virtual_gui: true", yaml_text)
            self.assertIn("network: isolated", yaml_text)

    @e2e_meta(tier=1, feature_area="FA8", requirement="R3.3")
    def test_fa8_gui_press_key_and_focus_window_help(self) -> None:
        with self.sandbox() as sb:
            pk = sb.run_phub(["gui", "press-key", "--help"])
            self.assertEqual(pk.returncode, 0, pk.stderr)
            fw = sb.run_phub(["gui", "focus-window", "--help"])
            self.assertEqual(fw.returncode, 0, fw.stderr)

    @e2e_meta(tier=1, feature_area="FA8", requirement="R3.3")
    def test_fa8_mcp_gui_tools_present_with_schemas(self) -> None:
        with self.sandbox() as sb:
            with sb.start_mcp() as mcp:
                mcp.initialize()
                tools = {t["name"]: t for t in mcp.list_tools()}
                expected_gui = (
                    "gui_enable",
                    "gui_start",
                    "gui_stop",
                    "gui_view",
                    "gui_list_windows",
                    "gui_screenshot",
                    "gui_click",
                    "gui_type",
                    "gui_press_key",
                    "gui_focus_window",
                )
                for name in expected_gui:
                    self.assertIn(name, tools)
                    self.assertIn("project", tools[name]["inputSchema"]["properties"])

    @e2e_meta(tier=1, feature_area="FA8", requirement="R3.1")
    def test_fa8_root_mit_license_and_cargo_manifests(self) -> None:
        lic = REPO_ROOT / "LICENSE"
        self.assertTrue(lic.is_file(), "Root LICENSE file must exist (R3.1)")
        lic_text = lic.read_text(encoding="utf-8")
        self.assertIn("MIT License", lic_text)
        self.assertIn("Permission is hereby granted, free of charge", lic_text)

        for manifest in (
            REPO_ROOT / "Cargo.toml",
            REPO_ROOT / "crates" / "projecthub-core" / "Cargo.toml",
            REPO_ROOT / "crates" / "phub-cli" / "Cargo.toml",
            REPO_ROOT / "MCP" / "Cargo.toml",
        ):
            text = manifest.read_text(encoding="utf-8")
            self.assertRegex(text, r'license(?:\.workspace\s*=\s*true|\s*=\s*"MIT")', str(manifest))

    @e2e_meta(tier=1, feature_area="FA8", requirement="R3.2")
    def test_fa8_version_0_4_0_across_cargo_and_docs(self) -> None:
        root_toml = (REPO_ROOT / "Cargo.toml").read_text(encoding="utf-8")
        self.assertIn('version = "0.4.1"', root_toml)

        arch = (REPO_ROOT / "ARCHITECTURE.md").read_text(encoding="utf-8")
        self.assertIn("0.4.1", arch)

        audit = (REPO_ROOT / "docs" / "current-state-audit.tr.md").read_text(encoding="utf-8")
        self.assertIn("0.4.1", audit)

    @e2e_meta(tier=1, feature_area="FA8", requirement="R3.3")
    def test_fa8_architecture_doc_reflects_mit_and_submodules(self) -> None:
        arch = (REPO_ROOT / "ARCHITECTURE.md").read_text(encoding="utf-8")
        self.assertIn("MIT", arch)
        self.assertIn("lifecycle/", arch)
        self.assertIn("snapshot/", arch)

    @e2e_meta(tier=1, feature_area="FA3", requirement="v0.4-security")
    def test_fa3_default_isolated_and_phub_security_cli_updates(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "sec-ws"
            res = sb.run_phub(["create", "sec-proj", "--path", str(ws), "--image", ALPINE_IMAGE, "--no-start"])
            self.assertEqual(res.returncode, 0, res.stderr)

            sec = sb.run_phub(["security", "sec-proj", "--json"])
            self.assertEqual(sec.returncode, 0, sec.stderr)
            payload = json.loads(sec.stdout)
            self.assertEqual(payload["preset"], "isolated")
            self.assertEqual(payload["capabilities"]["network"], "isolated")
            self.assertEqual(payload["capabilities"]["ipc"], "private")
            self.assertFalse(payload["capabilities"]["gpu"])
            self.assertFalse(payload["capabilities"]["gui"])
            self.assertFalse(payload["capabilities"].get("keep_groups", False))
            self.assertFalse(payload["capabilities"].get("selinux_confinement", False))

            upd = sb.run_phub([
                "security",
                "sec-proj",
                "--network",
                "host",
                "--gpu",
                "--selinux-confinement",
                "--json",
            ])
            self.assertEqual(upd.returncode, 0, upd.stderr)
            updated = json.loads(upd.stdout)
            self.assertEqual(updated["preset"], "custom")
            self.assertEqual(updated["capabilities"]["network"], "host")
            self.assertTrue(updated["capabilities"]["gpu"])
            self.assertTrue(updated["capabilities"]["selinux_confinement"])

            # Switching back via --access isolated resets toggles cleanly
            rst = sb.run_phub(["security", "sec-proj", "--access", "isolated", "--json"])
            self.assertEqual(rst.returncode, 0, rst.stderr)
            reset = json.loads(rst.stdout)
            self.assertEqual(reset["preset"], "isolated")
            self.assertFalse(reset["capabilities"]["gpu"])

    @e2e_meta(tier=1, feature_area="FA3", requirement="v0.4-import")
    def test_fa3_init_from_compose_and_devcontainer(self) -> None:
        with self.sandbox() as sb:
            ws_compose = sb.work_dir / "compose-ws"
            ws_compose.mkdir()
            (ws_compose / "compose.yaml").write_text(
                "name: ComposeDemo\n"
                "services:\n"
                "  app:\n"
                f"    image: {ALPINE_IMAGE}\n"
                "    working_dir: /workspace\n"
                "    ports:\n"
                "      - '18080:8080'\n"
                "  redis:\n"
                "    image: docker.io/library/redis:7-alpine\n",
                encoding="utf-8",
            )
            rc = sb.run_phub(["init", "--path", str(ws_compose), "--from-compose", "--name", "comp-app"])
            self.assertEqual(rc.returncode, 0, rc.stderr)
            sec = json.loads(sb.run_phub(["security", "comp-app", "--json"]).stdout)
            self.assertEqual(sec["capabilities"]["network"], "isolated")
            self.assertEqual(sec["capabilities"]["ports"], {"18080": 8080})
            yaml_text = (ws_compose / "projecthub.yaml").read_text(encoding="utf-8")
            self.assertIn("redis:", yaml_text)

            ws_dc = sb.work_dir / "dc-ws"
            (ws_dc / ".devcontainer").mkdir(parents=True)
            (ws_dc / ".devcontainer" / "devcontainer.json").write_text(
                "// JSONC comment\n"
                "{\n"
                '  "name": "DevCont",\n'
                f'  "image": "{ALPINE_IMAGE}",\n'
                '  "forwardPorts": [13000],\n'
                '  "containerEnv": { "DC_ENV": "yes" },\n'
                '  "postCreateCommand": "echo setup",\n'
                "}\n",
                encoding="utf-8",
            )
            rd = sb.run_phub([
                "init",
                "--path",
                str(ws_dc),
                "--from-devcontainer",
                "--name",
                "dc-app",
                "--gpu",
            ])
            self.assertEqual(rd.returncode, 0, rd.stderr)
            sec_dc = json.loads(sb.run_phub(["security", "dc-app", "--json"]).stdout)
            self.assertTrue(sec_dc["capabilities"]["gpu"])
            self.assertEqual(sec_dc["capabilities"]["network"], "isolated")
            self.assertEqual(sec_dc["capabilities"]["ports"], {"13000": 13000})
            dc_yaml = (ws_dc / "projecthub.yaml").read_text(encoding="utf-8")
            self.assertIn("DC_ENV", dc_yaml)
            self.assertIn("echo setup", dc_yaml)

    @e2e_meta(tier=1, feature_area="FA6", requirement="v0.4-mcp-profiles")
    def test_fa6_mcp_profiles_tools_and_security_import_tools(self) -> None:
        with self.sandbox() as sb:
            with sb.start_mcp(extra_args=["--profile", "core"]) as mcp_core:
                mcp_core.initialize()
                tools = mcp_core.list_tools()
                self.assertEqual(len(tools), 12, f"Expected 12 core tools: {tools}")

            with sb.start_mcp(use_phub_subcommand=True, extra_args=["--profile", "agent"]) as mcp_agent:
                mcp_agent.initialize()
                self.assertEqual(len(mcp_agent.list_tools()), 19)

            with sb.start_mcp(env_extra={"PROJECTHUB_MCP_PROFILE": "core"}) as mcp_env:
                mcp_env.initialize()
                self.assertEqual(len(mcp_env.list_tools()), 12)

            with sb.start_mcp(extra_args=["--tools", "list_projects,get_project_security"]) as mcp_only:
                mcp_only.initialize()
                names = [t["name"] for t in mcp_only.list_tools()]
                self.assertEqual(names, ["get_project_security", "list_projects"])

            ws_imp = sb.work_dir / "mcp-imp"
            ws_imp.mkdir()
            (ws_imp / "compose.yaml").write_text(
                f"services:\n  api:\n    image: {ALPINE_IMAGE}\n",
                encoding="utf-8",
            )
            with sb.start_mcp(extra_args=["--profile", "agent"]) as mcp:
                mcp.initialize()
                imp = mcp.call_tool("import_external_config", {"path": str(ws_imp), "name": "mcp-comp"})
                self.assertFalse(imp["result"]["isError"], imp)
                self.assertEqual(imp["result"]["structuredContent"]["project"], "mcp-comp")
                sec = mcp.call_tool("get_project_security", {"project": "mcp-comp"})
                self.assertEqual(sec["result"]["structuredContent"]["preset"], "isolated")
                # Escalation to host is blocked by default in MCP mode
                blocked = mcp.call_tool("update_project_security", {"project": "mcp-comp", "access": "host"})
                self.assertTrue(blocked["result"]["isError"], blocked)
                # Tightening confinement is still allowed without --allow-security-escalation
                tight = mcp.call_tool(
                    "update_project_security",
                    {
                        "project": "mcp-comp",
                        "selinux_confinement": True,
                        "drop_capabilities": True,
                        "no_root": True,
                    },
                )
                self.assertFalse(tight["result"]["isError"], tight)
                self.assertTrue(tight["result"]["structuredContent"]["capabilities"]["drop_capabilities"])
                self.assertTrue(tight["result"]["structuredContent"]["capabilities"]["no_root"])

            with sb.start_mcp(extra_args=["--profile", "agent", "--allow-security-escalation"]) as mcp_esc:
                mcp_esc.initialize()
                upd = mcp_esc.call_tool("update_project_security", {"project": "mcp-comp", "access": "host"})
                self.assertFalse(upd["result"]["isError"], upd)
                self.assertEqual(upd["result"]["structuredContent"]["preset"], "host")

            phub_mcp_help = sb.run_phub_mcp_cli(["--help"])
            self.assertEqual(phub_mcp_help.returncode, 0, phub_mcp_help.stderr)
            self.assertIn("--allow-security-escalation", phub_mcp_help.stdout)
            self.assertIn("--profile", phub_mcp_help.stdout)

    @e2e_meta(tier=1, feature_area="FA7", requirement="v0.4-tui-security")
    def test_fa7_tui_security_modal_updates_yaml(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "tui-sec"
            self.assertEqual(
                sb.run_phub(["create", "tui-sec", "--path", str(ws), "--image", ALPINE_IMAGE, "--no-start"]).returncode,
                0,
            )
            with sb.start_pty(["tui"], cols=90, rows=28) as pty:
                pty.read_until("tui-sec", timeout=5.0, strip_ansi=True)
                offset = len(pty.buffer)
                pty.write("x")
                pty.read_until("Security & isolation", timeout=3.0, from_offset=offset, strip_ansi=True)
                # Switch preset to Host (3) and press Enter to save
                pty.write("3")
                pty.read_for(0.1)
                offset2 = len(pty.buffer)
                pty.write("\r")
                pty.read_until("Saved host security", timeout=3.0, from_offset=offset2, strip_ansi=True)
                pty.write("q")
                self.assertEqual(pty.wait(timeout=5.0), 0)

            sec = json.loads(sb.run_phub(["security", "tui-sec", "--json"]).stdout)
            self.assertEqual(sec["preset"], "host")
            self.assertTrue(sec["capabilities"]["gui"])

    @e2e_meta(tier=1, feature_area="FA8", requirement="v0.4-packaging")
    def test_fa8_packaging_and_installer_scripts(self) -> None:
        setup_help = subprocess.run(
            ["bash", str(REPO_ROOT / "setup.sh"), "--help"],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(setup_help.returncode, 0, setup_help.stderr)
        for flag in ("--static", "--with-gui", "--skip-deps", "--no-modify-path", "--no-codex", "--mcp-profile"):
            self.assertIn(flag, setup_help.stdout)

        mcp_help = subprocess.run(
            ["bash", str(REPO_ROOT / "MCP" / "install.sh"), "--help"],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(mcp_help.returncode, 0, mcp_help.stderr)
        for flag in ("--static", "--profile"):
            self.assertIn(flag, mcp_help.stdout)

        for rel in (
            "packaging/arch/PKGBUILD",
            "packaging/deb/build-deb.sh",
            "packaging/rpm/projecthub.spec",
        ):
            self.assertTrue((REPO_ROOT / rel).is_file(), f"Missing packaging asset {rel}")
