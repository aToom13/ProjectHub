"""Tier 4: Real-World End-to-End Scenarios (S1-S6 using live rootless Podman & tmux)."""

from __future__ import annotations

import os
import struct
import time
from pathlib import Path

from fixtures import read_registry, write_apply_recovery
from harness import (
    E2ETestCase,
    e2e_meta,
    host_has_image,
    podman_available,
    tmux_available,
)

ALPINE_IMAGE = "docker.io/library/alpine:latest"
UBUNTU_IMAGE = "docker.io/library/ubuntu:24.04"
REDIS_IMAGE = "docker.io/library/redis:7-alpine"


class Tier4ScenarioTests(E2ETestCase):
    """Tier 4 full user & AI-agent workflows in isolated Podman + tmux sandboxes."""

    @e2e_meta(tier=4, feature_area="FA1+FA2+FA4+FA5", requirement="R1.2+R2.4+R2.5")
    def test_s1_alpine_dev_lifecycle_tasks_zombies_and_export_app(self) -> None:
        if not (podman_available() and host_has_image(ALPINE_IMAGE)):
            self.skipTest("Requires Podman and docker.io/library/alpine:latest")

        with self.sandbox(enable_podman=True) as sb:
            ws = sb.work_dir / "alpine-dev"
            self.assertEqual(
                sb.run_phub(["create", "alpine-dev", "--path", str(ws), "--image", ALPINE_IMAGE, "--no-start"]).returncode,
                0,
            )

            # Configure 2 fast-exiting start tasks and 1 stop task
            self.assertEqual(
                sb.run_phub(["task", "set", "alpine-dev", "init-one", "--trigger", "start", "--command", "echo one > /tmp/t1"]).returncode,
                0,
            )
            self.assertEqual(
                sb.run_phub(["task", "set", "alpine-dev", "init-two", "--trigger", "start", "--command", "echo two > /tmp/t2"]).returncode,
                0,
            )
            self.assertEqual(
                sb.run_phub(["task", "set", "alpine-dev", "on-stop", "--trigger", "stop", "--command", "touch /workspace/.stop_hook_ran"]).returncode,
                0,
            )

            st = sb.run_phub(["start", "alpine-dev"], timeout=90.0)
            self.assertEqual(st.returncode, 0, st.stderr)

            # Allow start tasks to finish and supervisor to reap them
            time.sleep(1.5)

            # Verify R1.2: non-root status read + newline-separated task statuses
            with sb.start_mcp() as mcp:
                mcp.initialize()
                act = mcp.call_tool("runtime_activity", {"project": "alpine-dev"})
                self.assertFalse(act["result"]["isError"], act)
                tasks = act["result"]["structuredContent"]["activity"]["tasks"]
                by_name = {t["name"]: t["state"] for t in tasks}
                self.assertEqual(by_name.get("init-one"), "exited (0)", f"Merged/bad task status (R1.2): {tasks}")
                self.assertEqual(by_name.get("init-two"), "exited (0)", f"Merged/bad task status (R1.2): {tasks}")
                self.assertEqual(by_name.get("on-stop"), "on stop", tasks)

            # Verify R2.5: no zombie processes from finished start tasks
            ps_res = sb.run_phub(["run", "alpine-dev", "--", "ps", "-eo", "pid,stat,comm"])
            self.assertEqual(ps_res.returncode, 0, ps_res.stderr)
            for line in ps_res.stdout.splitlines()[1:]:
                cols = line.split()
                if len(cols) >= 2:
                    self.assertFalse(
                        cols[1].startswith("Z"),
                        f"Zombie process detected (R2.5): {line}\nFull ps:\n{ps_res.stdout}",
                    )

            # Verify R2.4: Alpine BusyBox find works without -quit error & >8 MiB container icon rejected
            exp_ok = sb.run_phub(["export-app", "alpine-dev", "--bin", "/bin/sh", "--id", "shapp", "--label", "Alpine Shell"])
            self.assertEqual(exp_ok.returncode, 0, f"Alpine export-app failed (R2.4): {exp_ok.stderr}")
            self.assertEqual(sb.run_phub(["unexport-app", "alpine-dev", "shapp"]).returncode, 0)

            mk_big = sb.run_phub([
                "run",
                "alpine-dev",
                "--",
                "dd",
                "if=/dev/zero",
                "of=/tmp/huge-icon.png",
                "bs=1M",
                "count=9",
            ])
            self.assertEqual(mk_big.returncode, 0, mk_big.stderr)
            exp_big = sb.run_phub([
                "export-app",
                "alpine-dev",
                "--bin",
                "/bin/sh",
                "--id",
                "hugeapp",
                "--container-icon",
                "/tmp/huge-icon.png",
            ])
            self.assertNotEqual(exp_big.returncode, 0, "Icon > 8 MiB must be rejected (R2.4)")

            # Stop and verify stop task ran
            stp = sb.run_phub(["stop", "alpine-dev"], timeout=30.0)
            self.assertEqual(stp.returncode, 0, stp.stderr)
            self.assertTrue((ws / ".stop_hook_ran").is_file(), "Stop task hook did not execute on shutdown (R2.5)")

            self.assertEqual(sb.run_phub(["clean", "--yes", "alpine-dev"]).returncode, 0)

    @e2e_meta(tier=4, feature_area="FA2+FA3+FA4+FA6", requirement="R2.1+R2.2")
    def test_s2_isolated_sidecar_pod_networking_and_ports(self) -> None:
        if not (podman_available() and host_has_image(ALPINE_IMAGE) and host_has_image(REDIS_IMAGE)):
            self.skipTest("Requires Podman, alpine:latest, and redis:7-alpine")

        with self.sandbox(enable_podman=True) as sb:
            ws1 = sb.work_dir / "iso-stack"
            ws1.mkdir()
            (ws1 / "projecthub.yaml").write_text(
                "version: 1\n"
                "name: iso-stack\n"
                "template: null\n"
                f"image: {ALPINE_IMAGE}\n"
                "capabilities:\n"
                "  network: isolated\n"
                "  ports:\n"
                "    16379: 6379\n"
                "services:\n"
                "  redis:\n"
                f"    image: {REDIS_IMAGE}\n",
                encoding="utf-8",
            )
            self.assertEqual(sb.run_phub(["init", "--path", str(ws1)]).returncode, 0)
            st1 = sb.run_phub(["start", "iso-stack"], timeout=120.0)
            self.assertEqual(st1.returncode, 0, st1.stderr)

            # Verify main container reaches redis sidecar over 127.0.0.1 inside the pod
            deadline = time.monotonic() + 10.0
            pong = ""
            while time.monotonic() < deadline:
                ping_res = sb.run_phub([
                    "run",
                    "iso-stack",
                    "--",
                    "sh",
                    "-c",
                    "printf 'PING\\r\\nQUIT\\r\\n' | nc 127.0.0.1 6379",
                ])
                if "+PONG" in ping_res.stdout:
                    pong = ping_res.stdout
                    break
                time.sleep(0.3)
            self.assertIn("+PONG", pong, "Main container could not talk to Redis sidecar on 127.0.0.1:6379")

            # Verify pod uses pasta / private network (R2.2) and runtime_activity reports published port (R2.1)
            pod_inspect = sb.run_podman(["pod", "inspect", "--format", "{{.InfraConfig.HostNetwork}}"])
            pods_ls = sb.run_podman(["pod", "ps", "--format", "{{.Name}}"])
            pod_name = pods_ls.stdout.strip().splitlines()[0]
            net_mode = sb.run_podman(["pod", "inspect", pod_name, "--format", "{{.InfraConfig.Networks}}"])
            self.assertNotIn("bridge", net_mode.stdout.lower(), f"Pod must use private/pasta network, not bridge (R2.2): {net_mode.stdout}")

            with sb.start_mcp() as mcp:
                mcp.initialize()
                act = mcp.call_tool("runtime_activity", {"project": "iso-stack"})
                self.assertFalse(act["result"]["isError"], act)
                sc = act["result"]["structuredContent"]["activity"]
                self.assertFalse(sc["host_network"])
                published = sc["published"]
                self.assertTrue(
                    any(str(p.get("host", "")).endswith(":16379") and p.get("guest") == 6379 for p in published),
                    f"Expected 16379->6379 in runtime_activity.published (R2.1), got {published}",
                )

            # Verify host-network sidecar detection (R2.1)
            ws2 = sb.work_dir / "host-stack"
            ws2.mkdir()
            (ws2 / "projecthub.yaml").write_text(
                "version: 1\n"
                "name: host-stack\n"
                "template: null\n"
                f"image: {ALPINE_IMAGE}\n"
                "capabilities:\n"
                "  network: host\n"
                "services:\n"
                "  worker:\n"
                f"    image: {ALPINE_IMAGE}\n"
                "    command: ['sleep', '300']\n",
                encoding="utf-8",
            )
            self.assertEqual(sb.run_phub(["init", "--path", str(ws2)]).returncode, 0)
            st2 = sb.run_phub(["start", "host-stack"], timeout=90.0)
            self.assertEqual(st2.returncode, 0, st2.stderr)

            with sb.start_mcp() as mcp:
                mcp.initialize()
                act2 = mcp.call_tool("runtime_activity", {"project": "host-stack"})
                self.assertFalse(act2["result"]["isError"], act2)
                self.assertTrue(
                    act2["result"]["structuredContent"]["activity"]["host_network"],
                    f"Host-network sidecar pod must report host_network=true (R2.1): {act2}",
                )

            self.assertEqual(sb.run_phub(["clean", "--yes", "iso-stack"]).returncode, 0)
            self.assertEqual(sb.run_phub(["clean", "--yes", "host-stack"]).returncode, 0)

    @e2e_meta(tier=4, feature_area="FA2+FA4+FA5", requirement="baseline")
    def test_s3_portable_migration_export_delete_import_run(self) -> None:
        if not (podman_available() and host_has_image(ALPINE_IMAGE)):
            self.skipTest("Requires Podman and docker.io/library/alpine:latest")

        with self.sandbox(enable_podman=True) as sb:
            src_ws = sb.work_dir / "mig-src"
            src_ws.mkdir()
            (src_ws / "projecthub.yaml").write_text(
                "version: 1\n"
                "name: mig-proj\n"
                "template: null\n"
                f"image: {ALPINE_IMAGE}\n"
                "env:\n"
                "  MIG_TOKEN: carried-over\n",
                encoding="utf-8",
            )
            (src_ws / "payload.txt").write_text("workspace-file-ok\n", encoding="utf-8")

            self.assertEqual(sb.run_phub(["init", "--path", str(src_ws), "--start"], timeout=90.0).returncode, 0)
            self.assertEqual(
                sb.run_phub(["run", "mig-proj", "--", "sh", "-c", 'echo "home-data-ok" > "$HOME/.mig_marker"']).returncode,
                0,
            )
            self.assertEqual(sb.run_phub(["stop", "mig-proj"]).returncode, 0)

            bundle = sb.root / "mig-proj.phub.tar.zst"
            exp = sb.run_phub(["export", "mig-proj", "--output", str(bundle)], timeout=90.0)
            self.assertEqual(exp.returncode, 0, exp.stderr)
            self.assertTrue(bundle.is_file())

            self.assertEqual(sb.run_phub(["delete", "--yes", "mig-proj"]).returncode, 0)
            self.assertFalse(src_ws.exists())

            dst_ws = sb.work_dir / "mig-restored"
            imp = sb.run_phub(["import", str(bundle), "--path", str(dst_ws)], timeout=90.0)
            self.assertEqual(imp.returncode, 0, imp.stderr)
            self.assertTrue((dst_ws / "payload.txt").is_file())

            self.assertEqual(sb.run_phub(["start", "mig-proj"], timeout=90.0).returncode, 0)
            chk = sb.run_phub([
                "run",
                "mig-proj",
                "--",
                "sh",
                "-c",
                'cat /workspace/payload.txt "$HOME/.mig_marker"; echo "ENV=$MIG_TOKEN"',
            ])
            self.assertEqual(chk.returncode, 0, chk.stderr)
            self.assertIn("workspace-file-ok", chk.stdout)
            self.assertIn("home-data-ok", chk.stdout)
            self.assertIn("ENV=carried-over", chk.stdout)

            self.assertEqual(sb.run_phub(["clean", "--yes", "mig-proj"]).returncode, 0)
            self.assertEqual(sb.run_phub(["delete", "--yes", "mig-proj"]).returncode, 0)

    @e2e_meta(tier=4, feature_area="FA2+FA6+FA7", requirement="R2.12+R2.15")
    def test_s4_ai_agent_mcp_developer_workflow(self) -> None:
        base_img = UBUNTU_IMAGE if host_has_image(UBUNTU_IMAGE) else ALPINE_IMAGE
        if not (podman_available() and tmux_available() and host_has_image(base_img)):
            self.skipTest("Requires Podman, tmux, and ubuntu:24.04 or alpine:latest")

        with self.sandbox(enable_podman=True) as sb:
            ws = sb.work_dir / "agent-ws"
            with sb.start_mcp() as mcp:
                mcp.initialize()

                c = mcp.call_tool(
                    "create_project",
                    {"project": "agent-p", "path": str(ws), "image": base_img, "options": {"start": True}},
                    timeout=120.0,
                )
                self.assertFalse(c["result"]["isError"], c)

                # 1. Normal run_command
                ok = mcp.call_tool("run_command", {"project": "agent-p", "argv": ["uname", "-s"]})
                self.assertFalse(ok["result"]["isError"], ok)
                self.assertEqual(ok["result"]["structuredContent"]["exit_code"], 0)
                self.assertFalse(ok["result"]["structuredContent"]["timed_out"])

                # 2. Timeout kills guest subprocesses & marks timed_out=true (R2.12)
                to = mcp.call_tool(
                    "run_command",
                    {"project": "agent-p", "argv": ["sh", "-c", "sleep 25 & wait"], "timeout_seconds": 1},
                    timeout=20.0,
                )
                self.assertTrue(to["result"]["isError"], to)
                self.assertTrue(to["result"]["structuredContent"]["timed_out"], to)

                time.sleep(0.3)
                ps = mcp.call_tool("run_command", {"project": "agent-p", "argv": ["ps", "-eo", "comm,args"]})
                self.assertNotIn("sleep 25", ps["result"]["structuredContent"]["stdout"], "Orphan sleep survived timeout (R2.12)")

                # 3. SIGTERM exit must NOT be misclassified as timed_out=true (R2.12)
                sig = mcp.call_tool(
                    "run_command",
                    {"project": "agent-p", "argv": ["sh", "-c", "kill -TERM $$"], "timeout_seconds": 10},
                )
                self.assertTrue(sig["result"]["isError"], sig)
                sc_sig = sig["result"]["structuredContent"]
                self.assertEqual(sc_sig["exit_code"], 143, sc_sig)
                self.assertFalse(sc_sig["timed_out"], f"SIGTERM misclassified as timeout (R2.12): {sc_sig}")

                # 4. Interactive tmux shell session with exact 26 rows (R2.15)
                sh = mcp.call_tool("open_shell_session", {"project": "agent-p", "columns": 88, "rows": 26}, timeout=30.0)
                self.assertFalse(sh["result"]["isError"], sh)
                sess = sh["result"]["structuredContent"]["session"]
                ready_deadline = time.monotonic() + 45.0
                while time.monotonic() < ready_deadline:
                    rd_ready = mcp.call_tool("read_shell_session", {"project": "agent-p", "session": sess})
                    self.assertFalse(rd_ready["result"]["isError"], rd_ready)
                    ready_out = rd_ready["result"]["structuredContent"]["output"]
                    if "/workspace" in ready_out and "$" in ready_out:
                        time.sleep(0.2)
                        break
                    time.sleep(0.3)
                else:
                    self.fail(f"Shell prompt did not become ready in time:\n{ready_out}")

                mcp.call_tool(
                    "send_shell_input",
                    {"project": "agent-p", "session": sess, "text": "stty size; echo MCP_SHELL_OK", "keys": ["Enter"]},
                )
                deadline = time.monotonic() + 8.0
                out = ""
                while time.monotonic() < deadline:
                    rd = mcp.call_tool("read_shell_session", {"project": "agent-p", "session": sess})
                    out = rd["result"]["structuredContent"]["output"]
                    if "MCP_SHELL_OK" in out and "26 88" in out:
                        break
                    time.sleep(0.25)
                self.assertIn("26 88", out, f"Expected exact 26x88 rows (R2.15), got:\n{out}")

                self.assertFalse(mcp.call_tool("close_shell_session", {"project": "agent-p", "session": sess})["result"]["isError"])
                self.assertFalse(mcp.call_tool("clean_project", {"project": "agent-p", "confirm": "agent-p"})["result"]["isError"])
                self.assertFalse(mcp.call_tool("delete_project", {"project": "agent-p", "confirm": "agent-p"})["result"]["isError"])

    @e2e_meta(tier=4, feature_area="FA1+FA2+FA3", requirement="R1.6+R2.6")
    def test_s5_recovery_identity_refresh_and_cleanup_workflow(self) -> None:
        if not (podman_available() and host_has_image(ALPINE_IMAGE)):
            self.skipTest("Requires Podman and docker.io/library/alpine:latest")

        with self.sandbox(enable_podman=True) as sb:
            ws = sb.work_dir / "rec-id-ws"
            self.assertEqual(
                sb.run_phub(["create", "rec-id", "--path", str(ws), "--image", ALPINE_IMAGE], timeout=90.0).returncode,
                0,
            )
            self.assertEqual(sb.run_phub(["stop", "rec-id"]).returncode, 0)

            proj_id = read_registry(sb.data_dir)["projects"][0]["id"]
            write_apply_recovery(sb.data_dir, proj_id, running_ids=["nonexistent-apply-ctr"])

            # R1.6: status & stop succeed even with failed apply-recovery.json
            self.assertEqual(sb.run_phub(["status", "rec-id"]).returncode, 0)
            self.assertEqual(sb.run_phub(["stop", "rec-id"]).returncode, 0)

            # Recreate workspace dir and refresh identity (R2.6)
            yaml_text = (ws / "projecthub.yaml").read_text(encoding="utf-8")
            old_dir = sb.work_dir / "rec-id-old"
            ws.rename(old_dir)
            ws.mkdir()
            (ws / "projecthub.yaml").write_text(yaml_text, encoding="utf-8")

            self.assertEqual(sb.run_phub(["init", "--path", str(ws), "--refresh-identity", "--yes"]).returncode, 0)
            self.assertEqual(sb.run_phub(["start", "rec-id"], timeout=90.0).returncode, 0)
            self.assertEqual(sb.run_phub(["clean", "--yes", "rec-id"]).returncode, 0)
            self.assertEqual(sb.run_phub(["delete", "--yes", "rec-id"]).returncode, 0)

    @e2e_meta(tier=4, feature_area="FA3+FA7+FA8", requirement="R2.3")
    def test_s6_conditional_xauthority_warm_start_refresh(self) -> None:
        if not (podman_available() and host_has_image(ALPINE_IMAGE) and Path("/tmp/.X11-unix").is_dir()):
            self.skipTest("Requires Podman, alpine:latest, and /tmp/.X11-unix")

        host_bytes = Path("/proc/sys/kernel/hostname").read_bytes().strip()

        def _xauth_record(cookie: bytes) -> bytes:
            fields = (host_bytes, b"1", b"MIT-MAGIC-COOKIE-1", cookie)
            return struct.pack(">H", 0x0100) + b"".join(struct.pack(">H", len(f)) + f for f in fields)

        with self.sandbox(enable_podman=True) as sb:
            xauth = sb.home / ".Xauthority"
            xauth.write_bytes(_xauth_record(b"COOKIE_V1_______"))
            os.chmod(xauth, 0o600)

            ws = sb.work_dir / "xauth-ws"
            ws.mkdir()
            (ws / "projecthub.yaml").write_text(
                "version: 1\n"
                "name: xauth-p\n"
                "template: null\n"
                f"image: {ALPINE_IMAGE}\n"
                "capabilities:\n"
                "  gui: true\n",
                encoding="utf-8",
            )
            env_x11 = {"DISPLAY": ":1", "XAUTHORITY": str(xauth)}
            self.assertEqual(sb.run_phub(["init", "--path", str(ws)], env_extra=env_x11).returncode, 0)
            st1 = sb.run_phub(["start", "xauth-p"], env_extra=env_x11, timeout=90.0)
            self.assertEqual(st1.returncode, 0, st1.stderr)

            r1 = sb.run_phub(["run", "xauth-p", "--", "sh", "-c", 'cat "$XAUTHORITY"'], env_extra=env_x11)
            self.assertEqual(r1.returncode, 0, r1.stderr)
            self.assertIn("COOKIE_V1", r1.stdout)

            # Stop, atomically replace XAUTHORITY (new inode), warm-start, verify refreshed cookie (R2.3)
            self.assertEqual(sb.run_phub(["stop", "xauth-p"], env_extra=env_x11).returncode, 0)
            xauth_new = sb.home / ".Xauthority.new"
            xauth_new.write_bytes(_xauth_record(b"COOKIE_V2_______"))
            os.chmod(xauth_new, 0o600)
            xauth_new.replace(xauth)

            self.assertEqual(sb.run_phub(["start", "xauth-p"], env_extra=env_x11, timeout=90.0).returncode, 0)
            r2 = sb.run_phub(["run", "xauth-p", "--", "sh", "-c", 'cat "$XAUTHORITY"'], env_extra=env_x11)
            self.assertEqual(r2.returncode, 0, r2.stderr)
            self.assertIn("COOKIE_V2", r2.stdout, f"Stale XAUTHORITY inode after warm start (R2.3): {r2.stdout!r}")

            self.assertEqual(sb.run_phub(["clean", "--yes", "xauth-p"], env_extra=env_x11).returncode, 0)
