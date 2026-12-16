# ProjectHub Opaque-Box E2E Test Suite (`tests/e2e/`)

Pure Python 3 standard library (`Python 3.10+`, zero external `pip`/`pytest`/`expect` dependencies) end-to-end test suite verifying `phub` and `phub-mcp` against ProjectHub v0.4.0 requirements (`R1.1`–`R3.6`) and baseline contracts.

## Directory Layout

- `run.py` — CLI test runner, binary resolver, tier/filter selector, human & `--json` reporter.
- `harness.py` — Strictly isolated `Sandbox` manager (`0700` temp root, sanitized env allowlist, isolated `CONTAINERS_STORAGE_CONF`, deterministic `tmux -L phub-<sha256_32>` & `podman` teardown, `McpClient`, `PtySession`).
- `fixtures.py` — Raw USTAR/PAX/GNU `.phub.tar.zst` archive builders, YAML/registry/recovery helpers, LSP frame helpers, and PATH tool stubs.
- `tier1_features.py` — **Tier 1** (44 happy-path feature coverage tests across FA1–FA8).
- `tier2_boundaries.py` — **Tier 2** (44 boundary, negative, and security regression tests across FA1–FA8).
- `tier3_combinations.py` — **Tier 3** (10 pairwise cross-feature CLI/MCP/PTY/tmux/LSP/Podman tests).
- `tier4_scenarios.py` — **Tier 4** (6 realistic multi-step Podman/tmux/MCP scenarios S1–S6).

## Running Tests

```bash
# Run all tiers against prebuilt target/debug/{phub,phub-mcp}
python3 tests/e2e/run.py --tier all

# Build locked binaries first, then run all tiers with JSON report
python3 tests/e2e/run.py --build --tier all --json

# Run specific tiers or filter by test name
python3 tests/e2e/run.py --tier 1,2 --verbose
python3 tests/e2e/run.py --tier 4 --filter test_s2

# Point at custom binaries
python3 tests/e2e/run.py --bin-dir /path/to/bin --tier all
```

### Exit Codes
- `0`: All non-skipped tests passed.
- `1`: One or more tests failed or errored.
- `2`: Invalid runner arguments or missing binaries.

## Isolation Guarantees

Every test creates an isolated temporary root (`0700`) with:
- Sanitized environment allowlist (`PATH`, `LANG`, `LC_ALL`, `TERM`), stripped of host `HOME`, `XDG_*`, `DISPLAY`, `WAYLAND_DISPLAY`, `XAUTHORITY`, `TMUX`, and `LD_*`.
- Dedicated `HOME`, `PROJECTHUB_DATA_DIR` (`0700`), `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `XDG_RUNTIME_DIR` (`0700`), and `TMPDIR`.
- Isolated `CONTAINERS_STORAGE_CONF` (`graphroot`, `runroot`, and read-only `additionalimagestores` pointing to the host image store) plus `CONTAINERS_CONF=/dev/null`, so cached images work offline without mutating host containers, pods, or storage.
- Deterministic `try/finally` + `SIGINT`/`SIGTERM` cleanup: closes child processes, runs `TMUX_TMPDIR=/tmp tmux -L phub-<sha256_32> kill-server`, removes isolated Podman pods/containers, and removes the sandbox root (with `podman unshare rm -rf` fallback).
