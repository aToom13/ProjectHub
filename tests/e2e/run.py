#!/usr/bin/env python3
"""Opaque-box 4-tier E2E test runner for ProjectHub v0.4.0."""

from __future__ import annotations

import argparse
import json
import sys
import time
import unittest
from pathlib import Path
from typing import Any

E2E_DIR = Path(__file__).resolve().parent
if str(E2E_DIR) not in sys.path:
    sys.path.insert(0, str(E2E_DIR))

from harness import E2ETestCase, discover_binaries  # noqa: E402
from tier1_features import Tier1FeatureTests  # noqa: E402
from tier2_boundaries import Tier2BoundaryTests  # noqa: E402
from tier3_combinations import Tier3CombinationTests  # noqa: E402
from tier4_scenarios import Tier4ScenarioTests  # noqa: E402

TIER_CLASSES: dict[str, type[E2ETestCase]] = {
    "1": Tier1FeatureTests,
    "2": Tier2BoundaryTests,
    "3": Tier3CombinationTests,
    "4": Tier4ScenarioTests,
}


class StructuredResult(unittest.TestResult):
    """Collect per-test results with tier, feature area, requirement tag, and timing."""

    def __init__(self, *, verbose: bool = False, stream: Any = None) -> None:
        super().__init__()
        self.verbose = verbose
        self.stream = stream or sys.stderr
        self.records: list[dict[str, Any]] = []
        self._starts: dict[str, float] = {}

    def _meta(self, test: unittest.TestCase) -> tuple[Any, str, str]:
        method_name = getattr(test, "_testMethodName", "")
        method = getattr(test, method_name, None)
        return (
            getattr(method, "e2e_tier", None),
            getattr(method, "e2e_feature_area", "unknown"),
            getattr(method, "e2e_requirement", "baseline"),
        )

    def startTest(self, test: unittest.TestCase) -> None:
        super().startTest(test)
        self._starts[test.id()] = time.monotonic()

    def _record(
        self,
        test: unittest.TestCase,
        status: str,
        detail: str | None = None,
    ) -> None:
        elapsed = time.monotonic() - self._starts.get(test.id(), time.monotonic())
        tier, fa, req = self._meta(test)
        rec: dict[str, Any] = {
            "id": test.id(),
            "name": getattr(test, "_testMethodName", test.id()),
            "tier": tier,
            "feature_area": fa,
            "requirement": req,
            "status": status,
            "duration_s": round(elapsed, 3),
        }
        if detail:
            rec["detail"] = detail
        self.records.append(rec)
        if self.verbose:
            tag = f"[T{tier}|{fa}|{req}]"
            print(f"{status.upper():7s} {tag:28s} {rec['name']} ({rec['duration_s']:.2f}s)", file=self.stream)
            if detail and status in ("fail", "error", "skip"):
                first_line = detail.strip().splitlines()[-1] if detail.strip() else ""
                print(f"        {first_line}", file=self.stream)

    def addSuccess(self, test: unittest.TestCase) -> None:
        super().addSuccess(test)
        self._record(test, "pass")

    def addFailure(self, test: unittest.TestCase, err: Any) -> None:
        super().addFailure(test, err)
        self._record(test, "fail", self._exc_info_to_string(err, test))

    def addError(self, test: unittest.TestCase, err: Any) -> None:
        super().addError(test, err)
        self._record(test, "error", self._exc_info_to_string(err, test))

    def addSkip(self, test: unittest.TestCase, reason: str) -> None:
        super().addSkip(test, reason)
        self._record(test, "skip", reason)


def parse_tiers(raw: str) -> list[str]:
    if raw.strip().lower() == "all":
        return ["1", "2", "3", "4"]
    chosen: list[str] = []
    for part in raw.split(","):
        key = part.strip()
        if key not in TIER_CLASSES:
            raise ValueError(f"Invalid tier {key!r}; expected 1, 2, 3, 4, comma-separated, or all")
        if key not in chosen:
            chosen.append(key)
    if not chosen:
        raise ValueError("No tiers selected")
    return chosen


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run ProjectHub opaque-box E2E tests (Tiers 1-4).")
    parser.add_argument(
        "--tier",
        default="all",
        help="Tiers to run: 1, 2, 3, 4, comma-separated (e.g. 1,2), or all (default: all)",
    )
    parser.add_argument("--bin-dir", help="Directory containing phub and phub-mcp binaries")
    parser.add_argument("--phub-bin", help="Explicit path to phub binary")
    parser.add_argument("--phub-mcp-bin", help="Explicit path to phub-mcp binary")
    parser.add_argument(
        "--build",
        action="store_true",
        help="Run `cargo build --locked --bin phub --bin phub-mcp` before testing",
    )
    parser.add_argument("--filter", dest="pattern", help="Only run tests whose name contains this substring")
    parser.add_argument("--json", action="store_true", help="Print structured JSON summary report to stdout")
    parser.add_argument("--keep-on-fail", action="store_true", help="Preserve sandbox directory on failed tests")
    parser.add_argument("--temp-root", help="Base directory for per-test temporary sandboxes")
    parser.add_argument("--verbose", "-v", action="store_true", help="Stream per-test progress to stderr")

    try:
        args = parser.parse_args(argv)
        tiers = parse_tiers(args.tier)
    except (SystemExit, ValueError) as exc:
        if isinstance(exc, SystemExit):
            return exc.code if isinstance(exc.code, int) else 2
        print(f"Argument error: {exc}", file=sys.stderr)
        return 2

    try:
        binaries = discover_binaries(
            phub_bin=args.phub_bin,
            phub_mcp_bin=args.phub_mcp_bin,
            bin_dir=args.bin_dir,
            build=args.build,
        )
    except Exception as exc:
        print(f"Binary discovery error: {exc}", file=sys.stderr)
        return 2

    base_temp = Path(args.temp_root).resolve() if args.temp_root else None
    if base_temp is not None:
        base_temp.mkdir(parents=True, exist_ok=True)

    loader = unittest.TestLoader()
    suite = unittest.TestSuite()
    for t in tiers:
        cls = TIER_CLASSES[t]
        cls.binaries = binaries
        cls.keep_on_fail = args.keep_on_fail
        cls.base_temp_dir = base_temp
        for name in loader.getTestCaseNames(cls):
            if args.pattern and args.pattern not in name:
                continue
            suite.addTest(cls(name))

    total_selected = suite.countTestCases()
    if total_selected == 0:
        print("No tests matched the selected tiers/filter.", file=sys.stderr)
        return 2

    t0 = time.monotonic()
    result = StructuredResult(verbose=args.verbose or not args.json, stream=sys.stderr)
    suite.run(result)
    elapsed = round(time.monotonic() - t0, 3)

    counts = {
        "total": len(result.records),
        "passed": sum(1 for r in result.records if r["status"] == "pass"),
        "failed": sum(1 for r in result.records if r["status"] == "fail"),
        "errors": sum(1 for r in result.records if r["status"] == "error"),
        "skipped": sum(1 for r in result.records if r["status"] == "skip"),
    }

    by_tier: dict[str, dict[str, int]] = {}
    for rec in result.records:
        tk = f"tier{rec['tier']}"
        bucket = by_tier.setdefault(tk, {"total": 0, "passed": 0, "failed": 0, "errors": 0, "skipped": 0})
        bucket["total"] += 1
        if rec["status"] == "pass":
            bucket["passed"] += 1
        elif rec["status"] == "fail":
            bucket["failed"] += 1
        elif rec["status"] == "error":
            bucket["errors"] += 1
        elif rec["status"] == "skip":
            bucket["skipped"] += 1

    baseline_failures = [
        r for r in result.records if r["status"] in ("fail", "error") and r["requirement"] == "baseline"
    ]
    v033_gap_failures = [
        r for r in result.records if r["status"] in ("fail", "error") and r["requirement"] != "baseline"
    ]

    report = {
        "binaries": {"phub": str(binaries.phub), "phub_mcp": str(binaries.phub_mcp)},
        "tiers": [int(t) for t in tiers],
        "duration_s": elapsed,
        "summary": counts,
        "by_tier": by_tier,
        "baseline_failures": len(baseline_failures),
        "v033_requirement_failures": len(v033_gap_failures),
        "tests": result.records,
    }

    if args.json:
        print(json.dumps(report, indent=2))
    else:
        print("\n=== ProjectHub E2E Summary ===")
        print(f"Binaries : phub={binaries.phub}, phub-mcp={binaries.phub_mcp}")
        print(f"Duration : {elapsed:.2f}s")
        print(
            f"Total    : {counts['total']} | Passed: {counts['passed']} | "
            f"Failed: {counts['failed']} | Errors: {counts['errors']} | Skipped: {counts['skipped']}"
        )
        print(
            f"Breakdown: baseline_failures={len(baseline_failures)}, "
            f"v033_requirement_failures={len(v033_gap_failures)}"
        )
        for tk, bucket in sorted(by_tier.items()):
            print(
                f"  {tk}: {bucket['passed']}/{bucket['total']} passed "
                f"(fail={bucket['failed']}, err={bucket['errors']}, skip={bucket['skipped']})"
            )
        if counts["failed"] or counts["errors"]:
            print("\nFailures/Errors:")
            for r in result.records:
                if r["status"] in ("fail", "error"):
                    print(f"  - [{r['requirement']}] {r['name']} ({r['feature_area']}):")
                    tail = (r.get("detail") or "").strip().splitlines()[-3:]
                    for ln in tail:
                        print(f"      {ln}")

    return 0 if (counts["failed"] == 0 and counts["errors"] == 0) else 1


if __name__ == "__main__":
    raise SystemExit(main())
