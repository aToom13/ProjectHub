"""Strict sandbox isolation, Podman/tmux teardown, MCP stdio client, and PTY helpers."""

from __future__ import annotations

import atexit
import dataclasses
import fcntl
import hashlib
import json
import os
import pty
import re
import select
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time
import unittest
from pathlib import Path
from typing import Any, Callable, Iterable


REPO_ROOT = Path(__file__).resolve().parents[2]
_HOST_GRAPHROOT_CACHE: str | None | bool = False
_ACTIVE_SANDBOXES: list["Sandbox"] = []
_SIGNALS_INSTALLED = False

EXPECTED_MCP_TOOLS: frozenset[str] = frozenset({
    "list_projects",
    "project_status",
    "runtime_activity",
    "doctor",
    "list_templates",
    "list_images",
    "environment_catalog",
    "scan_devices",
    "create_project",
    "register_project",
    "get_project_config",
    "update_project_config",
    "get_project_security",
    "update_project_security",
    "import_external_config",
    "get_project_settings",
    "set_project_settings",
    "list_tasks",
    "set_task",
    "remove_task",
    "attach_device",
    "detach_device",
    "gui_enable",
    "unexport_app",
    "start_project",
    "stop_project",
    "apply_project",
    "clean_project",
    "delete_project",
    "snapshot_project",
    "export_project",
    "import_project",
    "run_command",
    "open_http_port",
    "open_shell_session",
    "list_shell_sessions",
    "read_shell_session",
    "send_shell_input",
    "resize_shell_session",
    "close_shell_session",
    "export_app",
    "list_apps",
    "launch_app",
    "app_logs",
    "stop_app",
    "open_editor",
    "create_lsp_shim",
    "gui_start",
    "gui_stop",
    "gui_view",
    "gui_list_windows",
    "gui_screenshot",
    "gui_click",
    "gui_type",
    "gui_press_key",
    "gui_focus_window",
})


def e2e_meta(*, tier: int, feature_area: str, requirement: str = "baseline") -> Callable[[Any], Any]:
    """Attach structured tier, feature area, and requirement metadata to a test method."""
    def _decorator(fn: Any) -> Any:
        fn.e2e_tier = tier
        fn.e2e_feature_area = feature_area
        fn.e2e_requirement = requirement
        return fn
    return _decorator


class E2ETestCase(unittest.TestCase):
    """Base TestCase configured by `run.py` with binary paths and sandbox options."""

    binaries: BinaryPaths
    keep_on_fail: bool = False
    base_temp_dir: Path | None = None

    @classmethod
    def setUpClass(cls) -> None:
        super().setUpClass()
        if not hasattr(cls, "binaries") or cls.binaries is None:
            cls.binaries = discover_binaries()

    def sandbox(
        self,
        *,
        enable_podman: bool = False,
        create_data_dir: bool = True,
        extra_env: dict[str, str] | None = None,
        unset_env: Iterable[str] = (),
    ) -> "Sandbox":
        return Sandbox(
            self.binaries,
            enable_podman=enable_podman,
            create_data_dir=create_data_dir,
            keep_on_fail=self.keep_on_fail,
            extra_env=extra_env,
            unset_env=unset_env,
            base_temp_dir=self.base_temp_dir,
        )


@dataclasses.dataclass(frozen=True)
class BinaryPaths:
    phub: Path
    phub_mcp: Path


@dataclasses.dataclass(frozen=True)
class CmdResult:
    returncode: int
    stdout: str
    stderr: str
    duration: float
    timed_out: bool = False


def discover_binaries(
    *,
    phub_bin: str | Path | None = None,
    phub_mcp_bin: str | Path | None = None,
    bin_dir: str | Path | None = None,
    build: bool = False,
) -> BinaryPaths:
    """Resolve `phub` and `phub-mcp` binaries without mutating repo unless `--build`."""
    if build:
        cmd = ["cargo", "build", "--locked", "--bin", "phub", "--bin", "phub-mcp"]
        proc = subprocess.run(cmd, cwd=REPO_ROOT, check=False)
        if proc.returncode != 0:
            raise RuntimeError(f"cargo build failed with exit code {proc.returncode}")

    env_phub = os.environ.get("PHUB_BIN")
    env_mcp = os.environ.get("PHUB_MCP_BIN")
    env_dir = os.environ.get("PHUB_BIN_DIR")

    resolved_dir = Path(bin_dir) if bin_dir else (Path(env_dir) if env_dir else REPO_ROOT / "target" / "debug")
    phub_path = Path(phub_bin) if phub_bin else (Path(env_phub) if env_phub else resolved_dir / "phub")
    mcp_path = Path(phub_mcp_bin) if phub_mcp_bin else (Path(env_mcp) if env_mcp else resolved_dir / "phub-mcp")

    phub_path = phub_path.resolve()
    mcp_path = mcp_path.resolve()
    if not (phub_path.is_file() and os.access(phub_path, os.X_OK)):
        raise FileNotFoundError(
            f"Executable phub binary not found at {phub_path}. Build first or pass --phub-bin / --build."
        )
    if not (mcp_path.is_file() and os.access(mcp_path, os.X_OK)):
        raise FileNotFoundError(
            f"Executable phub-mcp binary not found at {mcp_path}. Build first or pass --phub-mcp-bin / --build."
        )
    return BinaryPaths(phub=phub_path, phub_mcp=mcp_path)


def probe_host_graphroot() -> str | None:
    """Query host rootless Podman GraphRoot once before environment sanitization."""
    global _HOST_GRAPHROOT_CACHE
    if _HOST_GRAPHROOT_CACHE is not False:
        return _HOST_GRAPHROOT_CACHE  # type: ignore[return-value]
    if shutil.which("podman") is None:
        _HOST_GRAPHROOT_CACHE = None
        return None
    try:
        proc = subprocess.run(
            ["podman", "info", "--format", "{{.Store.GraphRoot}}"],
            capture_output=True,
            text=True,
            timeout=15,
            check=False,
        )
        if proc.returncode == 0:
            val = proc.stdout.strip()
            _HOST_GRAPHROOT_CACHE = val if val else None
        else:
            _HOST_GRAPHROOT_CACHE = None
    except (OSError, subprocess.SubprocessError):
        _HOST_GRAPHROOT_CACHE = None
    return _HOST_GRAPHROOT_CACHE  # type: ignore[return-value]


def podman_available() -> bool:
    return shutil.which("podman") is not None and probe_host_graphroot() is not None


def tmux_available() -> bool:
    return shutil.which("tmux") is not None


def host_has_image(image: str) -> bool:
    if not podman_available():
        return False
    try:
        proc = subprocess.run(
            ["podman", "image", "exists", image],
            capture_output=True,
            timeout=10,
            check=False,
        )
        return proc.returncode == 0
    except (OSError, subprocess.SubprocessError):
        return False


def _install_signal_handlers() -> None:
    global _SIGNALS_INSTALLED
    if _SIGNALS_INSTALLED:
        return
    _SIGNALS_INSTALLED = True

    def _cleanup_all(*_args: Any) -> None:
        for sb in list(_ACTIVE_SANDBOXES):
            try:
                sb.cleanup(force_remove=True)
            except Exception:
                pass

    atexit.register(_cleanup_all)

    def _signal_handler(signum: int, _frame: Any) -> None:
        _cleanup_all()
        raise KeyboardInterrupt(f"Interrupted by signal {signum}")

    for sig in (signal.SIGINT, signal.SIGTERM):
        try:
            signal.signal(sig, _signal_handler)
        except (OSError, ValueError):
            pass


def tmux_socket_name(data_dir: Path | str) -> str:
    digest = hashlib.sha256(os.fspath(data_dir).encode("utf-8")).hexdigest()
    return f"phub-{digest[:32]}"


class PtySession:
    """Interactive PTY wrapper with winsize control, non-blocking read, and teardown."""

    def __init__(
        self,
        argv: list[str],
        *,
        env: dict[str, str],
        cwd: Path,
        cols: int = 80,
        rows: int = 24,
    ) -> None:
        self.argv = list(argv)
        self.master_fd, slave_fd = pty.openpty()
        self.set_winsize(cols, rows)
        try:
            def _preexec() -> None:
                os.setsid()
                fcntl.ioctl(0, termios.TIOCSCTTY, 0)

            self.proc = subprocess.Popen(
                self.argv,
                stdin=slave_fd,
                stdout=slave_fd,
                stderr=slave_fd,
                cwd=str(cwd),
                env=env,
                preexec_fn=_preexec,
                close_fds=True,
            )
        finally:
            os.close(slave_fd)

        flags = fcntl.fcntl(self.master_fd, fcntl.F_GETFL)
        fcntl.fcntl(self.master_fd, fcntl.F_SETFL, flags | os.O_NONBLOCK)
        self.buffer = bytearray()

    def set_winsize(self, cols: int, rows: int) -> None:
        winsize = struct.pack("HHHH", rows, cols, 0, 0)
        fcntl.ioctl(self.master_fd, termios.TIOCSWINSZ, winsize)
        if hasattr(self, "proc") and self.proc.poll() is None:
            try:
                os.killpg(os.getpgid(self.proc.pid), signal.SIGWINCH)
            except OSError:
                pass

    def write(self, data: bytes | str) -> None:
        payload = data.encode("utf-8") if isinstance(data, str) else data
        view = memoryview(payload)
        sent = 0
        deadline = time.monotonic() + 5.0
        while sent < len(payload):
            try:
                n = os.write(self.master_fd, view[sent:])
                sent += n
            except BlockingIOError:
                if time.monotonic() >= deadline:
                    raise TimeoutError("Timed out writing to PTY")
                select.select([], [self.master_fd], [], 0.05)

    def _read_available(self, timeout: float = 0.05) -> bytes:
        chunks: list[bytes] = []
        rlist, _, _ = select.select([self.master_fd], [], [], max(0.0, timeout))
        if not rlist:
            return b""
        while True:
            try:
                data = os.read(self.master_fd, 4096)
                if not data:
                    break
                chunks.append(data)
                self.buffer.extend(data)
            except (BlockingIOError, OSError):
                break
        return b"".join(chunks)

    def read_for(self, duration: float = 0.3) -> bytes:
        deadline = time.monotonic() + duration
        out = bytearray()
        while time.monotonic() < deadline:
            chunk = self._read_available(timeout=min(0.05, max(0.0, deadline - time.monotonic())))
            if chunk:
                out.extend(chunk)
        return bytes(out)

    def read_until(
        self,
        predicate: Callable[[bytes], bool] | bytes | str,
        *,
        timeout: float = 10.0,
        from_offset: int = 0,
        strip_ansi: bool = False,
    ) -> bytes:
        def _normalize(raw: bytes) -> bytes:
            if not strip_ansi:
                return raw
            # Replace cursor positioning/forward moves with a space so Ratatui split words stay readable
            cleaned = re.sub(rb"\x1b\[[0-9;]*[HfC]", b" ", raw)
            cleaned = re.sub(rb"\x1b\[[0-9;?]*[ -/]*[@-~]", b"", cleaned)
            cleaned = re.sub(rb"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)", b"", cleaned)
            return cleaned

        if isinstance(predicate, str):
            needle = predicate.encode("utf-8")
            check = lambda buf: needle in _normalize(buf[from_offset:])
        elif isinstance(predicate, bytes):
            needle = predicate
            check = lambda buf: needle in _normalize(buf[from_offset:])
        else:
            check = lambda buf: predicate(_normalize(bytes(buf[from_offset:])))

        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if check(self.buffer):
                return _normalize(bytes(self.buffer[from_offset:])) if strip_ansi else bytes(self.buffer)
            if self.proc.poll() is not None:
                self._read_available(timeout=0.05)
                if check(self.buffer):
                    return _normalize(bytes(self.buffer[from_offset:])) if strip_ansi else bytes(self.buffer)
                break
            self._read_available(timeout=0.05)
        if check(self.buffer):
            return _normalize(bytes(self.buffer[from_offset:])) if strip_ansi else bytes(self.buffer)
        raise TimeoutError(
            f"PTY condition not met within {timeout}s (exit={self.proc.poll()}). "
            f"Tail output: {bytes(self.buffer[-1500:])!r}"
        )

    def wait(self, timeout: float = 10.0) -> int:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            self._read_available(timeout=0.05)
            rc = self.proc.poll()
            if rc is not None:
                self._read_available(timeout=0.05)
                return rc
        raise TimeoutError(
            f"PTY process did not exit within {timeout}s. Tail output: {bytes(self.buffer[-1500:])!r}"
        )

    def text(self) -> str:
        return bytes(self.buffer).decode("utf-8", errors="replace")

    def close(self) -> None:
        try:
            if self.proc.poll() is None:
                try:
                    os.killpg(os.getpgid(self.proc.pid), signal.SIGTERM)
                except OSError:
                    self.proc.terminate()
                try:
                    self.proc.wait(timeout=2.0)
                except subprocess.TimeoutExpired:
                    try:
                        os.killpg(os.getpgid(self.proc.pid), signal.SIGKILL)
                    except OSError:
                        self.proc.kill()
                    self.proc.wait(timeout=2.0)
        finally:
            try:
                os.close(self.master_fd)
            except OSError:
                pass

    def __enter__(self) -> "PtySession":
        return self

    def __exit__(self, *_exc: Any) -> None:
        self.close()


class McpClient:
    """Line-delimited JSON-RPC 2.0 stdio client for `phub-mcp` / `phub mcp`."""

    def __init__(
        self,
        argv: list[str],
        *,
        env: dict[str, str],
        cwd: Path,
    ) -> None:
        self.argv = list(argv)
        self.proc = subprocess.Popen(
            self.argv,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            cwd=str(cwd),
            env=env,
            text=False,
            close_fds=True,
        )
        self._next_id = 1
        self._stderr_buf = bytearray()
        if self.proc.stdout is not None:
            flags = fcntl.fcntl(self.proc.stdout.fileno(), fcntl.F_GETFL)
            fcntl.fcntl(self.proc.stdout.fileno(), fcntl.F_SETFL, flags | os.O_NONBLOCK)
        if self.proc.stderr is not None:
            flags = fcntl.fcntl(self.proc.stderr.fileno(), fcntl.F_GETFL)
            fcntl.fcntl(self.proc.stderr.fileno(), fcntl.F_SETFL, flags | os.O_NONBLOCK)
        self._stdout_buf = bytearray()

    def _drain_stderr(self) -> None:
        if self.proc.stderr is None:
            return
        while True:
            try:
                chunk = os.read(self.proc.stderr.fileno(), 4096)
                if not chunk:
                    break
                self._stderr_buf.extend(chunk)
            except (BlockingIOError, OSError):
                break

    def stderr_text(self) -> str:
        self._drain_stderr()
        return self._stderr_buf.decode("utf-8", errors="replace")

    def notify(self, method: str, params: dict[str, Any] | None = None) -> None:
        msg: dict[str, Any] = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            msg["params"] = params
        assert self.proc.stdin is not None
        self.proc.stdin.write((json.dumps(msg) + "\n").encode("utf-8"))
        self.proc.stdin.flush()

    def request(
        self,
        method: str,
        params: dict[str, Any] | None = None,
        *,
        timeout: float = 30.0,
    ) -> dict[str, Any]:
        req_id = self._next_id
        self._next_id += 1
        msg: dict[str, Any] = {"jsonrpc": "2.0", "id": req_id, "method": method}
        if params is not None:
            msg["params"] = params
        assert self.proc.stdin is not None
        assert self.proc.stdout is not None
        self.proc.stdin.write((json.dumps(msg) + "\n").encode("utf-8"))
        self.proc.stdin.flush()

        deadline = time.monotonic() + timeout
        stdout_fd = self.proc.stdout.fileno()
        while time.monotonic() < deadline:
            self._drain_stderr()
            newline_idx = self._stdout_buf.find(b"\n")
            if newline_idx != -1:
                line = bytes(self._stdout_buf[:newline_idx]).decode("utf-8", errors="replace").strip()
                del self._stdout_buf[: newline_idx + 1]
                if not line:
                    continue
                payload = json.loads(line)
                if payload.get("id") == req_id:
                    return payload
                continue

            remaining = max(0.01, deadline - time.monotonic())
            rlist, _, _ = select.select([stdout_fd], [], [], min(0.2, remaining))
            if rlist:
                try:
                    chunk = os.read(stdout_fd, 65536)
                except BlockingIOError:
                    continue
                if not chunk:
                    self._drain_stderr()
                    raise EOFError(
                        f"MCP server closed stdout unexpectedly (rc={self.proc.poll()}). "
                        f"stderr={self.stderr_text()!r}"
                    )
                self._stdout_buf.extend(chunk)

        self._drain_stderr()
        raise TimeoutError(
            f"Timed out waiting for MCP response to {method} ({timeout}s). stderr={self.stderr_text()!r}"
        )

    def initialize(self, *, timeout: float = 15.0) -> dict[str, Any]:
        resp = self.request(
            "initialize",
            {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "phub-e2e", "version": "0.4.0"},
            },
            timeout=timeout,
        )
        if "error" in resp:
            raise AssertionError(f"initialize failed: {resp}")
        self.notify("notifications/initialized")
        return resp["result"]

    def list_tools(self, *, timeout: float = 15.0) -> list[dict[str, Any]]:
        resp = self.request("tools/list", {}, timeout=timeout)
        if "error" in resp:
            raise AssertionError(f"tools/list failed: {resp}")
        return resp["result"]["tools"]

    def call_tool(
        self,
        name: str,
        arguments: dict[str, Any] | None = None,
        *,
        timeout: float = 60.0,
    ) -> dict[str, Any]:
        return self.request(
            "tools/call",
            {"name": name, "arguments": arguments if arguments is not None else {}},
            timeout=timeout,
        )

    def close(self) -> int:
        try:
            if self.proc.stdin is not None and not self.proc.stdin.closed:
                try:
                    self.proc.stdin.close()
                except OSError:
                    pass
            if self.proc.poll() is None:
                try:
                    return self.proc.wait(timeout=3.0)
                except subprocess.TimeoutExpired:
                    self.proc.terminate()
                    try:
                        return self.proc.wait(timeout=2.0)
                    except subprocess.TimeoutExpired:
                        self.proc.kill()
                        return self.proc.wait(timeout=2.0)
            return self.proc.returncode or 0
        finally:
            for stream in (self.proc.stdout, self.proc.stderr):
                if stream is not None and not stream.closed:
                    try:
                        stream.close()
                    except OSError:
                        pass

    def __enter__(self) -> "McpClient":
        return self

    def __exit__(self, *_exc: Any) -> None:
        self.close()


class Sandbox:
    """Strictly isolated E2E test sandbox with deterministic resource cleanup."""

    def __init__(
        self,
        binaries: BinaryPaths,
        *,
        enable_podman: bool = False,
        create_data_dir: bool = True,
        keep_on_fail: bool = False,
        extra_env: dict[str, str] | None = None,
        unset_env: Iterable[str] = (),
        base_temp_dir: str | Path | None = None,
    ) -> None:
        _install_signal_handlers()
        self.binaries = binaries
        self.enable_podman = enable_podman
        self.keep_on_fail = keep_on_fail
        self._test_failed = False
        self._cleaned = False

        self.root = Path(
            tempfile.mkdtemp(
                prefix="phub-e2e-",
                dir=str(base_temp_dir) if base_temp_dir else None,
            )
        ).resolve()
        os.chmod(self.root, 0o700)

        self.home = self.root / "home"
        self.data_dir = self.root / "data"
        self.xdg_config = self.root / "xdg_config"
        self.xdg_data = self.root / "xdg_data"
        self.xdg_state = self.root / "xdg_state"
        self.xdg_runtime = self.root / "xdg_runtime"
        self.tmp_dir = self.root / "tmp"
        self.work_dir = self.root / "work"
        self.bin_dir = self.root / "bin"

        for d, mode in (
            (self.home, 0o700),
            (self.xdg_config, 0o700),
            (self.xdg_data, 0o700),
            (self.xdg_state, 0o700),
            (self.xdg_runtime, 0o700),
            (self.tmp_dir, 0o700),
            (self.work_dir, 0o755),
            (self.bin_dir, 0o755),
        ):
            d.mkdir(parents=True, exist_ok=True)
            os.chmod(d, mode)

        if create_data_dir:
            self.data_dir.mkdir(parents=True, exist_ok=True)
            os.chmod(self.data_dir, 0o700)

        # Build sanitized allowlist environment
        env: dict[str, str] = {
            "PATH": os.environ.get("PATH", "/usr/local/bin:/usr/bin:/bin"),
            "LANG": os.environ.get("LANG", "C.UTF-8"),
            "LC_ALL": "C.UTF-8",
            "TERM": "xterm-256color",
            "HOME": str(self.home),
            "PROJECTHUB_DATA_DIR": str(self.data_dir),
            "XDG_CONFIG_HOME": str(self.xdg_config),
            "XDG_DATA_HOME": str(self.xdg_data),
            "XDG_STATE_HOME": str(self.xdg_state),
            "XDG_RUNTIME_DIR": str(self.xdg_runtime),
            "TMPDIR": str(self.tmp_dir),
            "CONTAINERS_CONF": "/dev/null",
        }

        self.c_graph = self.root / "c_graph"
        self.c_run = self.root / "c_run"
        self.storage_conf = self.root / "storage.conf"

        # Always provide a valid isolated storage.conf so `phub list` / `tui` / `runtime_activity`
        # querying `podman ps` never touch host storage or fail on a missing storage.conf.
        self.c_graph.mkdir(mode=0o700, exist_ok=True)
        self.c_run.mkdir(mode=0o700, exist_ok=True)
        os.chmod(self.c_graph, 0o700)
        os.chmod(self.c_run, 0o700)
        host_graphroot = probe_host_graphroot() if enable_podman else None
        extra_stores = (
            f'additionalimagestores = [\n  "{host_graphroot}"\n]\n'
            if host_graphroot
            else ""
        )
        self.storage_conf.write_text(
            f'[storage]\n'
            f'driver = "overlay"\n'
            f'runroot = "{self.c_run}"\n'
            f'graphroot = "{self.c_graph}"\n\n'
            f'[storage.options]\n'
            f'{extra_stores}',
            encoding="utf-8",
        )
        env["CONTAINERS_STORAGE_CONF"] = str(self.storage_conf)

        if extra_env:
            env.update(extra_env)
        for key in unset_env:
            env.pop(key, None)

        self.env = env
        self.tmux_socket = tmux_socket_name(self.data_dir)
        self._children: list[subprocess.Popen[Any]] = []
        self._mcp_clients: list[McpClient] = []
        self._pty_sessions: list[PtySession] = []

    def mark_failed(self) -> None:
        self._test_failed = True

    def make_env(
        self,
        *,
        prepend_bin: bool = False,
        extra: dict[str, str] | None = None,
        unset: Iterable[str] = (),
    ) -> dict[str, str]:
        env = dict(self.env)
        if prepend_bin:
            env["PATH"] = f"{self.bin_dir}:{env.get('PATH', '')}"
        if extra:
            env.update(extra)
        for key in unset:
            env.pop(key, None)
        return env

    def run_cmd(
        self,
        argv: list[str],
        *,
        cwd: Path | None = None,
        env: dict[str, str] | None = None,
        stdin_text: str | None = None,
        timeout: float = 60.0,
    ) -> CmdResult:
        start = time.monotonic()
        try:
            kwargs: dict[str, Any] = {
                "cwd": str(cwd or self.work_dir),
                "env": env if env is not None else self.env,
                "capture_output": True,
                "text": True,
                "timeout": timeout,
                "check": False,
            }
            if stdin_text is None:
                kwargs["stdin"] = subprocess.DEVNULL
            else:
                kwargs["input"] = stdin_text
            proc = subprocess.run(argv, **kwargs)
            return CmdResult(
                returncode=proc.returncode,
                stdout=proc.stdout,
                stderr=proc.stderr,
                duration=time.monotonic() - start,
                timed_out=False,
            )
        except subprocess.TimeoutExpired as exc:
            stdout = exc.stdout.decode("utf-8", errors="replace") if isinstance(exc.stdout, bytes) else (exc.stdout or "")
            stderr = exc.stderr.decode("utf-8", errors="replace") if isinstance(exc.stderr, bytes) else (exc.stderr or "")
            return CmdResult(
                returncode=-1,
                stdout=stdout,
                stderr=stderr,
                duration=time.monotonic() - start,
                timed_out=True,
            )

    def run_phub(
        self,
        args: list[str],
        *,
        cwd: Path | None = None,
        env_extra: dict[str, str] | None = None,
        env_unset: Iterable[str] = (),
        prepend_bin: bool = False,
        stdin_text: str | None = None,
        timeout: float = 60.0,
    ) -> CmdResult:
        env = self.make_env(prepend_bin=prepend_bin, extra=env_extra, unset=env_unset)
        return self.run_cmd(
            [str(self.binaries.phub), *args],
            cwd=cwd,
            env=env,
            stdin_text=stdin_text,
            timeout=timeout,
        )

    def run_phub_mcp_cli(
        self,
        args: list[str],
        *,
        cwd: Path | None = None,
        env_extra: dict[str, str] | None = None,
        env_unset: Iterable[str] = (),
        stdin_text: str | None = None,
        timeout: float = 30.0,
    ) -> CmdResult:
        env = self.make_env(extra=env_extra, unset=env_unset)
        return self.run_cmd(
            [str(self.binaries.phub_mcp), *args],
            cwd=cwd,
            env=env,
            stdin_text=stdin_text,
            timeout=timeout,
        )

    def start_mcp(
        self,
        *,
        use_phub_subcommand: bool = False,
        extra_args: Iterable[str] = (),
        env_extra: dict[str, str] | None = None,
        env_unset: Iterable[str] = (),
        cwd: Path | None = None,
    ) -> McpClient:
        env = self.make_env(extra=env_extra, unset=env_unset)
        argv = [str(self.binaries.phub), "mcp"] if use_phub_subcommand else [str(self.binaries.phub_mcp)]
        argv.extend(extra_args)
        client = McpClient(argv, env=env, cwd=cwd or self.work_dir)
        self._mcp_clients.append(client)
        return client

    def start_pty(
        self,
        args: list[str],
        *,
        cols: int = 80,
        rows: int = 24,
        cwd: Path | None = None,
        env_extra: dict[str, str] | None = None,
        env_unset: Iterable[str] = (),
    ) -> PtySession:
        env = self.make_env(extra=env_extra, unset=env_unset)
        session = PtySession(
            [str(self.binaries.phub), *args],
            env=env,
            cwd=cwd or self.work_dir,
            cols=cols,
            rows=rows,
        )
        self._pty_sessions.append(session)
        return session

    def run_podman(self, args: list[str], *, timeout: float = 30.0) -> CmdResult:
        return self.run_cmd(["podman", *args], env=self.env, timeout=timeout)

    def run_tmux(self, args: list[str], *, timeout: float = 15.0) -> CmdResult:
        env = dict(self.env)
        env.pop("TMUX", None)
        env["TMUX_TMPDIR"] = "/tmp"
        return self.run_cmd(
            ["tmux", "-L", self.tmux_socket, "-f", "/dev/null", *args],
            env=env,
            timeout=timeout,
        )

    def __enter__(self) -> "Sandbox":
        _ACTIVE_SANDBOXES.append(self)
        return self

    def __exit__(self, exc_type: Any, _exc_val: Any, _exc_tb: Any) -> None:
        if exc_type is not None:
            self._test_failed = True
        self.cleanup()

    def cleanup(self, *, force_remove: bool = False) -> None:
        if self._cleaned:
            return
        self._cleaned = True
        if self in _ACTIVE_SANDBOXES:
            _ACTIVE_SANDBOXES.remove(self)

        # 1. Close tracked PTY sessions and MCP clients
        for pty_sess in self._pty_sessions:
            try:
                pty_sess.close()
            except Exception:
                pass
        for client in self._mcp_clients:
            try:
                client.close()
            except Exception:
                pass
        for proc in self._children:
            try:
                if proc.poll() is None:
                    proc.terminate()
                    proc.wait(timeout=2.0)
            except Exception:
                try:
                    proc.kill()
                except Exception:
                    pass

        # 2. Kill isolated tmux server (workspace.rs always uses TMUX_TMPDIR=/tmp)
        if tmux_available():
            try:
                tmux_env = {"PATH": self.env.get("PATH", "/usr/bin:/bin"), "TMUX_TMPDIR": "/tmp"}
                subprocess.run(
                    ["tmux", "-L", self.tmux_socket, "kill-server"],
                    env=tmux_env,
                    capture_output=True,
                    timeout=5,
                    check=False,
                )
            except Exception:
                pass

        # 3. Remove isolated Podman pods and containers (never touching host store)
        if self.enable_podman and podman_available():
            try:
                pods = self.run_podman(["pod", "ps", "-aq"], timeout=15)
                pod_ids = [line.strip() for line in pods.stdout.splitlines() if line.strip()]
                if pod_ids:
                    self.run_podman(["pod", "rm", "-f", *pod_ids], timeout=30)
            except Exception:
                pass
            try:
                ctrs = self.run_podman(["ps", "-aq"], timeout=15)
                ctr_ids = [line.strip() for line in ctrs.stdout.splitlines() if line.strip()]
                if ctr_ids:
                    self.run_podman(["rm", "-f", *ctr_ids], timeout=30)
            except Exception:
                pass

        # 4. Remove sandbox directory
        if self.keep_on_fail and self._test_failed and not force_remove:
            print(f"[keep-on-fail] Preserved sandbox at {self.root}", file=sys.stderr)
            return

        if not self.root.exists():
            return

        def _onerror(_func: Any, path: str, _exc_info: Any) -> None:
            try:
                os.chmod(path, 0o700)
            except OSError:
                pass

        try:
            shutil.rmtree(self.root, onerror=_onerror)
        except OSError:
            pass

        if self.root.exists() and self.enable_podman and podman_available():
            try:
                subprocess.run(
                    ["podman", "unshare", "rm", "-rf", str(self.root)],
                    env=self.env,
                    capture_output=True,
                    timeout=30,
                    check=False,
                )
            except Exception:
                pass
        if self.root.exists():
            shutil.rmtree(self.root, ignore_errors=True)
