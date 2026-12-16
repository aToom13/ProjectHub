"""Tier 3: Pairwise Cross-Feature Combination Tests (>=8 tests across CLI/MCP/PTY/tmux/LSP/Podman)."""

from __future__ import annotations

import json
import os
import stat
import subprocess
import time
from pathlib import Path

from fixtures import lsp_frame, parse_lsp_frames, read_registry, write_apply_recovery
from harness import (
    E2ETestCase,
    e2e_meta,
    host_has_image,
    podman_available,
    tmux_available,
)

ALPINE_IMAGE = "docker.io/library/alpine:latest"


class Tier3CombinationTests(E2ETestCase):
    """Tier 3 pairwise combinations across CLI, MCP, PTY/TUI, tmux, LSP, and Podman."""

    @e2e_meta(tier=3, feature_area="FA2+FA3+FA4+FA5", requirement="R2.7+R2.8")
    def test_c1_cli_metadata_lifecycle_and_backup_cleanup(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "combo-meta"
            self.assertEqual(
                sb.run_phub(["create", "combo-meta", "--path", str(ws), "--image", ALPINE_IMAGE, "--no-start"]).returncode,
                0,
            )
            mode = stat.S_IMODE((ws / "projecthub.yaml").stat().st_mode)
            self.assertEqual(mode, 0o644)

            self.assertEqual(
                sb.run_phub(["task", "set", "combo-meta", "boot", "--trigger", "start", "--command", "echo hi"]).returncode,
                0,
            )
            self.assertEqual(sb.run_phub(["gui", "enable", "combo-meta"]).returncode, 0)
            self.assertEqual(sb.run_phub(["settings", "combo-meta", "--terminal", "kitty", "--shell", "sh"]).returncode, 0)
            self.assertEqual(sb.run_phub(["task", "remove", "combo-meta", "boot"]).returncode, 0)

            self.assertEqual(list(ws.glob("projecthub.yaml.phub-previous.*")), [])
            self.assertEqual(sb.run_phub(["clean", "--yes", "combo-meta"]).returncode, 0)
            self.assertEqual(sb.run_phub(["delete", "--yes", "combo-meta"]).returncode, 0)
            self.assertFalse(ws.exists())

    @e2e_meta(tier=3, feature_area="FA1+FA2+FA6", requirement="baseline")
    def test_c2_cli_create_and_mcp_mutate_cross_interop(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "cross-1"
            self.assertEqual(
                sb.run_phub(["create", "cross-1", "--path", str(ws), "--image", ALPINE_IMAGE, "--no-start"]).returncode,
                0,
            )
            with sb.start_mcp() as mcp:
                mcp.initialize()
                u = mcp.call_tool("update_project_config", {"project": "cross-1", "patch": {"env": {"PAIR_KEY": "val42"}}})
                self.assertFalse(u["result"]["isError"], u)
                t = mcp.call_tool(
                    "set_task",
                    {"project": "cross-1", "name": "cron1", "task": {"trigger": "every", "interval": "10m", "command": "true"}},
                )
                self.assertFalse(t["result"]["isError"], t)

            st = sb.run_phub(["status", "cross-1"])
            self.assertEqual(st.returncode, 0, st.stderr)
            tl = sb.run_phub(["task", "list", "cross-1"])
            self.assertEqual(tl.returncode, 0, tl.stderr)
            self.assertIn("cron1", tl.stdout)
            self.assertIn("Every 10m", tl.stdout)
            self.assertIn("PAIR_KEY", (ws / "projecthub.yaml").read_text(encoding="utf-8"))

    @e2e_meta(tier=3, feature_area="FA2+FA6", requirement="R2.6")
    def test_c3_mcp_create_and_cli_identity_refresh_delete(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "cross-id"
            with sb.start_mcp() as mcp:
                mcp.initialize()
                c = mcp.call_tool("create_project", {"project": "cross-id", "path": str(ws), "image": ALPINE_IMAGE})
                self.assertFalse(c["result"]["isError"], c)

            yaml_text = (ws / "projecthub.yaml").read_text(encoding="utf-8")
            moved = sb.work_dir / "cross-id-old"
            ws.rename(moved)
            ws.mkdir()
            (ws / "projecthub.yaml").write_text(yaml_text, encoding="utf-8")

            ref = sb.run_phub(["init", "--path", str(ws), "--refresh-identity", "--yes"])
            self.assertEqual(ref.returncode, 0, ref.stderr)
            dlt = sb.run_phub(["delete", "--yes", "cross-id"])
            self.assertEqual(dlt.returncode, 0, dlt.stderr)
            self.assertEqual(read_registry(sb.data_dir)["projects"], [])

    @e2e_meta(tier=3, feature_area="FA2+FA7", requirement="R2.16+R3.5")
    def test_c4_pty_tui_palette_command_and_stop_confirm(self) -> None:
        with self.sandbox() as sb:
            ws = sb.work_dir / "tui-combo"
            self.assertEqual(
                sb.run_phub(["create", "tui-combo", "--path", str(ws), "--image", ALPINE_IMAGE, "--no-start"]).returncode,
                0,
            )
            with sb.start_pty(["tui"], cols=90, rows=28) as pty:
                pty.read_until("tui-combo", timeout=5.0, strip_ansi=True)

                # Run status via command palette and check clean Exit 0 without BrokenPipe (R2.16)
                offset_open = len(pty.buffer)
                pty.write(":")
                pty.read_until("Tab Complete", timeout=3.0, from_offset=offset_open, strip_ansi=True)
                offset = len(pty.buffer)
                pty.write("status tui-combo\r")
                out = pty.read_until("Exit 0", timeout=5.0, from_offset=offset, strip_ansi=True)
                self.assertNotIn(b"Broken pipe", out)
                pty.write("\r")  # back to palette
                pty.read_until("Tab Complete", timeout=3.0, from_offset=len(pty.buffer), strip_ansi=True)
                offset_esc = len(pty.buffer)
                pty.write("\x1b")  # close palette back to dashboard
                pty.read_until("[s] Stop", timeout=3.0, from_offset=offset_esc, strip_ansi=True)

                # Press 's' on main list and verify Stop confirmation modal (R3.5)
                offset2 = len(pty.buffer)
                pty.write("s")
                conf = pty.read_until(
                    lambda b: b"Cancel" in b or b"[y] Stop" in b,
                    timeout=3.0,
                    from_offset=offset2,
                    strip_ansi=True,
                )
                self.assertTrue(b"Cancel" in conf or b"[y] Stop" in conf, conf)
                pty.write("n")
                pty.read_for(0.2)
                pty.write("q")
                self.assertEqual(pty.wait(timeout=5.0), 0)

    @e2e_meta(tier=3, feature_area="FA6+FA7", requirement="R2.9+R2.15+R2.17")
    def test_c5_tmux_shell_session_exact_rows_and_non_utf8_read(self) -> None:
        if not (podman_available() and tmux_available() and host_has_image(ALPINE_IMAGE)):
            self.skipTest("Requires Podman, tmux, and alpine:latest")
        with self.sandbox(enable_podman=True) as sb:
            ws = sb.work_dir / "tmux-rows"
            with sb.start_mcp() as mcp:
                mcp.initialize()
                c = mcp.call_tool(
                    "create_project",
                    {"project": "tmux-rows", "path": str(ws), "image": ALPINE_IMAGE, "options": {"start": True}},
                    timeout=90.0,
                )
                self.assertFalse(c["result"]["isError"], c)

                sh = mcp.call_tool("open_shell_session", {"project": "tmux-rows", "columns": 90, "rows": 28}, timeout=30.0)
                self.assertFalse(sh["result"]["isError"], sh)
                sess_id = sh["result"]["structuredContent"]["session"]

                # Wait for shell prompt (allowing first-run fastfetch install to finish), then query exact PTY size and emit invalid UTF-8 bytes
                ready_deadline = time.monotonic() + 20.0
                while time.monotonic() < ready_deadline:
                    rd_ready = mcp.call_tool("read_shell_session", {"project": "tmux-rows", "session": sess_id})
                    self.assertFalse(rd_ready["result"]["isError"], rd_ready)
                    if "/workspace $" in rd_ready["result"]["structuredContent"]["output"]:
                        break
                    time.sleep(0.3)
                inp = mcp.call_tool(
                    "send_shell_input",
                    {
                        "project": "tmux-rows",
                        "session": sess_id,
                        "text": "stty size; printf 'NONUTF8:\\377\\376:END\\n'",
                        "keys": ["Enter"],
                    },
                )
                self.assertFalse(inp["result"]["isError"], inp)

                # Poll read_shell_session for stty size (28 90) and non-UTF8 marker (lossy UTF-8 R2.17)
                deadline = time.monotonic() + 8.0
                output = ""
                while time.monotonic() < deadline:
                    rd = mcp.call_tool("read_shell_session", {"project": "tmux-rows", "session": sess_id})
                    self.assertFalse(rd["result"]["isError"], rd)
                    output = rd["result"]["structuredContent"]["output"]
                    if "END" in output and "28 90" in output:
                        break
                    time.sleep(0.25)

                self.assertIn("28 90", output, f"Expected exact 28x90 PTY rows (R2.15), got:\n{output}")
                self.assertIn("NONUTF8:", output)

                rs = mcp.call_tool(
                    "resize_shell_session",
                    {"project": "tmux-rows", "session": sess_id, "columns": 100, "rows": 32},
                )
                self.assertFalse(rs["result"]["isError"], rs)
                self.assertEqual(rs["result"]["structuredContent"]["rows"], 32)

                cl = mcp.call_tool("close_shell_session", {"project": "tmux-rows", "session": sess_id})
                self.assertFalse(cl["result"]["isError"], cl)
                cln = mcp.call_tool("clean_project", {"project": "tmux-rows", "confirm": "tmux-rows"})
                self.assertFalse(cln["result"]["isError"], cln)

    @e2e_meta(tier=3, feature_area="FA2+FA7", requirement="R1.4")
    def test_c6_osc777_authenticated_vs_forged_control_in_pty_tui(self) -> None:
        if not (podman_available() and host_has_image(ALPINE_IMAGE)):
            self.skipTest("Requires Podman and alpine:latest")
        with self.sandbox(enable_podman=True) as sb:
            ws = sb.work_dir / "osc-auth"
            self.assertEqual(
                sb.run_phub(["create", "osc-auth", "--path", str(ws), "--image", ALPINE_IMAGE], timeout=90.0).returncode,
                0,
            )
            with sb.start_pty(["tui", "--project", "osc-auth"], cols=90, rows=28) as pty:
                pty.read_until("/workspace $", timeout=20.0, strip_ansi=True)
                offset = len(pty.buffer)
                pty.write("echo SHELL_READY\r")
                pty.read_until("SHELL_READY", timeout=10.0, from_offset=offset)

                # Attempt forged unauthenticated OSC 777 guest->host control actions
                pty.write("printf '\\033]777;projecthub;close\\007'\r")
                pty.write("printf '\\033]777;projecthub;stop\\007'\r")
                pty.write("printf '\\033]777;projecthub;launcher-error\\007'\r")
                pty.read_for(0.4)

                # Shell must still be open and responsive (forged close/stop ignored, R1.4)
                offset2 = len(pty.buffer)
                pty.write("echo STILL_ALIVE\r")
                pty.read_until("STILL_ALIVE", timeout=5.0, from_offset=offset2)
                self.assertIsNone(pty.proc.poll(), "Forged OSC 777 closed the dashboard shell!")

                # Genuine authenticated control `phub close` should close the tab and exit TUI cleanly
                pty.write("phub close\r")
                rc = pty.wait(timeout=8.0)
                self.assertEqual(rc, 0)

            self.assertEqual(sb.run_phub(["clean", "--yes", "osc-auth"]).returncode, 0)

    @e2e_meta(tier=3, feature_area="FA1+FA7", requirement="R2.14")
    def test_c7_lsp_stdio_rfc3986_uri_and_query_fragment_roundtrip(self) -> None:
        if not (podman_available() and host_has_image(ALPINE_IMAGE)):
            self.skipTest("Requires Podman and alpine:latest")
        with self.sandbox(enable_podman=True) as sb:
            ws = sb.work_dir / "lsp-ws"
            self.assertEqual(
                sb.run_phub(["create", "lsp-ws", "--path", str(ws), "--image", ALPINE_IMAGE], timeout=90.0).returncode,
                0,
            )
            host_uri = f"file://{ws.resolve()}/dir/a+b@c:d=e.py?query=1&k=v#L10"
            expected_guest_uri = "file:///workspace/dir/a+b@c:d=e.py?query=1&k=v#L10"
            msg = {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "textDocument/definition",
                "params": {"textDocument": {"uri": host_uri}},
            }
            payload = lsp_frame(msg)

            proc = subprocess.run(
                [
                    str(self.binaries.phub),
                    "lsp-stdio",
                    "lsp-ws",
                    "--",
                    "sh",
                    "-c",
                    "tee /tmp/lsp_guest.bin",
                ],
                cwd=str(ws),
                env=sb.env,
                input=payload,
                capture_output=True,
                timeout=30.0,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr.decode("utf-8", errors="replace"))

            host_frames = parse_lsp_frames(proc.stdout)
            self.assertEqual(len(host_frames), 1)
            self.assertEqual(
                host_frames[0]["params"]["textDocument"]["uri"],
                host_uri,
                f"Round-trip URI failed to preserve RFC 3986 / query / fragment (R2.14): {host_frames}",
            )

            guest_raw = subprocess.run(
                [str(self.binaries.phub), "run", "lsp-ws", "--", "cat", "/tmp/lsp_guest.bin"],
                cwd=str(ws),
                env=sb.env,
                capture_output=True,
                timeout=20.0,
                check=False,
            )
            self.assertEqual(guest_raw.returncode, 0)
            guest_frames = parse_lsp_frames(guest_raw.stdout)
            self.assertEqual(
                guest_frames[0]["params"]["textDocument"]["uri"],
                expected_guest_uri,
                f"Guest URI translation dropped chars/query/fragment (R2.14): {guest_frames}",
            )

            self.assertEqual(sb.run_phub(["clean", "--yes", "lsp-ws"]).returncode, 0)

    @e2e_meta(tier=3, feature_area="FA5+FA6+FA7", requirement="R2.17")
    def test_c8_export_app_launch_logs_and_stop_parity(self) -> None:
        if not (podman_available() and tmux_available() and host_has_image(ALPINE_IMAGE)):
            self.skipTest("Requires Podman, tmux, and alpine:latest")
        with self.sandbox(enable_podman=True) as sb:
            ws = sb.work_dir / "app-combo"
            with sb.start_mcp() as mcp:
                mcp.initialize()
                c = mcp.call_tool(
                    "create_project",
                    {"project": "app-combo", "path": str(ws), "image": ALPINE_IMAGE, "options": {"start": True}},
                    timeout=90.0,
                )
                self.assertFalse(c["result"]["isError"], c)

                ex = mcp.call_tool(
                    "export_app",
                    {
                        "project": "app-combo",
                        "program": "/bin/sh",
                        "id": "tick",
                        "argv": ["-c", "echo APP_HELLO; sleep 10"],
                    },
                )
                self.assertFalse(ex["result"]["isError"], ex)

                # Before launch, app is Ready -> stop_app must fail like CLI (R2.17)
                st_early = mcp.call_tool("stop_app", {"project": "app-combo", "app": "tick"})
                self.assertTrue(st_early["result"]["isError"], f"stop_app before launch must error: {st_early}")

                ln = mcp.call_tool("launch_app", {"project": "app-combo", "app": "tick"})
                self.assertFalse(ln["result"]["isError"], ln)
                self.assertTrue(ln["result"]["structuredContent"]["launched"])

                deadline = time.monotonic() + 8.0
                log_text = ""
                while time.monotonic() < deadline:
                    lg = mcp.call_tool("app_logs", {"project": "app-combo", "app": "tick"})
                    if not lg["result"]["isError"]:
                        log_text = lg["result"]["structuredContent"]["log"]
                        if "APP_HELLO" in log_text:
                            break
                    time.sleep(0.3)
                self.assertIn("APP_HELLO", log_text)

                st_ok = mcp.call_tool("stop_app", {"project": "app-combo", "app": "tick"})
                self.assertFalse(st_ok["result"]["isError"], st_ok)

                un = mcp.call_tool("unexport_app", {"project": "app-combo", "app": "tick"})
                self.assertFalse(un["result"]["isError"], un)
                cln = mcp.call_tool("clean_project", {"project": "app-combo", "confirm": "app-combo"})
                self.assertFalse(cln["result"]["isError"], cln)

    @e2e_meta(tier=3, feature_area="FA2+FA6", requirement="R1.6")
    def test_c9_apply_recovery_simulation_across_mcp_and_cli(self) -> None:
        if not (podman_available() and host_has_image(ALPINE_IMAGE)):
            self.skipTest("Requires Podman and alpine:latest")
        with self.sandbox(enable_podman=True) as sb:
            ws = sb.work_dir / "rec-live"
            self.assertEqual(
                sb.run_phub(["create", "rec-live", "--path", str(ws), "--image", ALPINE_IMAGE], timeout=90.0).returncode,
                0,
            )
            proj_id = read_registry(sb.data_dir)["projects"][0]["id"]
            write_apply_recovery(sb.data_dir, proj_id, running_ids=["dead-container-id-e2e"])

            with sb.start_mcp() as mcp:
                mcp.initialize()
                ps = mcp.call_tool("project_status", {"project": "rec-live"})
                self.assertFalse(ps["result"]["isError"], f"MCP project_status locked out by recovery (R1.6): {ps}")
                sp = mcp.call_tool("stop_project", {"project": "rec-live"})
                self.assertFalse(sp["result"]["isError"], f"MCP stop_project locked out by recovery (R1.6): {sp}")

            self.assertEqual(sb.run_phub(["clean", "--yes", "rec-live"]).returncode, 0)
            self.assertEqual(sb.run_phub(["delete", "--yes", "rec-live"]).returncode, 0)

    @e2e_meta(tier=3, feature_area="FA3+FA4", requirement="R1.5")
    def test_c10_root_setup_env_sanitization_and_valid_project_env_live(self) -> None:
        if not (podman_available() and host_has_image(ALPINE_IMAGE)):
            self.skipTest("Requires Podman and alpine:latest")
        with self.sandbox(enable_podman=True) as sb:
            ws = sb.work_dir / "env-live"
            ws.mkdir()
            (ws / "projecthub.yaml").write_text(
                "version: 1\n"
                "name: env-live\n"
                "template: null\n"
                f"image: {ALPINE_IMAGE}\n"
                "env:\n"
                "  APP_MODE: test\n"
                "setup:\n"
                "  - 'env > /tmp/setup_env.txt'\n",
                encoding="utf-8",
            )
            self.assertEqual(sb.run_phub(["init", "--path", str(ws)]).returncode, 0)
            # Inject dangerous loader vars into host env when starting
            st = sb.run_phub(
                ["start", "env-live"],
                env_extra={
                    "HOSTALIASES": "/etc/hosts",
                    "LOCPATH": "/tmp",
                    "RES_OPTIONS": "debug",
                },
                timeout=90.0,
            )
            self.assertEqual(st.returncode, 0, st.stderr)

            r_env = sb.run_phub(["run", "env-live", "--", "sh", "-c", "echo APP_MODE=$APP_MODE"])
            self.assertEqual(r_env.returncode, 0, r_env.stderr)
            self.assertIn("APP_MODE=test", r_env.stdout)

            setup_dump = sb.run_phub(["run", "env-live", "--", "cat", "/tmp/setup_env.txt"]).stdout
            for forbidden in ("LD_DEBUG=", "HOSTALIASES=", "LOCPATH=", "RES_OPTIONS=", "LD_PRELOAD="):
                self.assertNotIn(forbidden, setup_dump, f"Setup env leaked {forbidden} (R1.5)")

            self.assertEqual(sb.run_phub(["clean", "--yes", "env-live"]).returncode, 0)
