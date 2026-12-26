#!/usr/bin/env python3
"""Plan and optionally run local verification checks for changed repository surfaces.

Reuses scripts/ci/classify_changes.py as the single source of truth for lane classification.

    python3 scripts/dev/verify_plan.py [--base origin/HEAD] [--files a b ...] [--run]
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import shlex
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Any

_REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(_REPO_ROOT / "scripts"))
from trunk import default_ref


def _load_classify_changes():
    path = _REPO_ROOT / "scripts" / "ci" / "classify_changes.py"
    spec = importlib.util.spec_from_file_location("lina_classify_changes", path)
    if spec is None or spec.loader is None:
        raise ImportError(f"Unable to load {path}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


_CLASSIFY_MOD = _load_classify_changes()
classify = _CLASSIFY_MOD.classify
platform_lane = _CLASSIFY_MOD.platform_lane


@dataclass(frozen=True)
class CheckSpec:
    id: str
    lane: str
    command: tuple[str, ...]
    cwd: str = "."
    safe: bool = True

    def to_dict(self) -> dict[str, Any]:
        return {
            "id": self.id,
            "lane": self.lane,
            "command": list(self.command),
            "cwd": self.cwd,
            "safe": self.safe,
        }


@dataclass(frozen=True)
class VerifyPlan:
    base: str
    changed_files: tuple[str, ...]
    affected_surfaces: tuple[str, ...]
    runnable_commands: tuple[dict[str, Any], ...]

    def to_dict(self) -> dict[str, Any]:
        return {
            "base": self.base,
            "changed_files": list(self.changed_files),
            "affected_surfaces": list(self.affected_surfaces),
            "runnable_commands": list(self.runnable_commands),
        }


ALWAYS_CHECKS: tuple[CheckSpec, ...] = (
    CheckSpec(id="lint-ruff", lane="lint", command=("ruff", "check", "."), cwd=".", safe=True),
    CheckSpec(
        id="lint-agent-text",
        lane="lint",
        command=("bash", "scripts/ci/check_agent_text.sh"),
        cwd=".",
        safe=True,
    ),
    CheckSpec(
        id="lint-skill-homes",
        lane="lint",
        command=("python3", "scripts/ci/check_skill_homes.py"),
        cwd=".",
        safe=True,
    ),
)

SURFACE_CHECKS: dict[str, tuple[CheckSpec, ...]] = {
    "ci_scripts": (
        CheckSpec(
            id="ci-scripts-pytest",
            lane="ci_scripts",
            command=("python3", "-m", "pytest", "tests/ci"),
            cwd=".",
            safe=True,
        ),
    ),
    "app": (
        CheckSpec(id="app-test", lane="app", command=("npm", "test"), cwd="apps", safe=True),
    ),
    "core": (
        CheckSpec(id="core-fmt", lane="core", command=("python3", "scripts/ci/check_rust_fmt.py"), cwd=".", safe=True),
        CheckSpec(
            id="core-clippy",
            lane="core",
            command=("cargo", "clippy", "--workspace", "--", "-D", "warnings"),
            cwd=".",
            safe=True,
        ),
    ),
    "helper": (
        CheckSpec(id="helper-test", lane="helper", command=("make", "test"), cwd="services/helper/macos", safe=True),
    ),
    "library": (
        CheckSpec(
            id="library-tests-check",
            lane="library",
            command=("python3", "scripts/ci/check_library_tests.py"),
            cwd=".",
            safe=True,
        ),
    ),
    "engine": (
        CheckSpec(id="engine-check-ts", lane="engine", command=("bun", "run", "check:ts"), cwd="agent-runtime", safe=True),
    ),
}

_SURFACE_ORDER: tuple[str, ...] = ("ci_scripts", "app", "core", "helper", "library", "engine")


def _normalize_paths(paths: list[str]) -> tuple[str, ...]:
    cleaned: set[str] = set()
    for raw in paths:
        item = raw.strip()
        if not item:
            continue
        while item.startswith("./"):
            item = item[2:]
        if item:
            cleaned.add(item)
    return tuple(sorted(cleaned))


def _parse_porcelain_z(raw: str) -> list[str]:
    entries = raw.split("\0")
    paths: list[str] = []
    idx = 0
    while idx < len(entries):
        entry = entries[idx]
        idx += 1
        if len(entry) < 4:
            continue
        status = entry[:2]
        path = entry[3:]
        if path:
            paths.append(path)
        if ("R" in status or "C" in status) and idx < len(entries):
            # The entry after a rename or copy is its source path. A rename leaves
            # that path, so the surface it leaves needs its checks too; a copy
            # leaves its source untouched.
            source = entries[idx]
            idx += 1
            if "R" in status and source:
                paths.append(source)
    return paths


def collect_git_changed_files(base: str, repo_root: Path = _REPO_ROOT) -> tuple[str, ...]:
    diff_proc = subprocess.run(
        ["git", "diff", "--name-only", "--no-renames", "-z", f"{base}...HEAD"],
        cwd=repo_root,
        check=False,
        capture_output=True,
        text=True,
    )
    if diff_proc.returncode != 0:
        err = diff_proc.stderr.strip() or f"git diff failed for base {base!r}"
        raise RuntimeError(err)

    status_proc = subprocess.run(
        ["git", "status", "--porcelain", "-z", "-uall"],
        cwd=repo_root,
        check=False,
        capture_output=True,
        text=True,
    )
    if status_proc.returncode != 0:
        err = status_proc.stderr.strip() or "git status failed"
        raise RuntimeError(err)

    diff_files = [p for p in diff_proc.stdout.split("\0") if p]
    status_files = _parse_porcelain_z(status_proc.stdout)
    return _normalize_paths([*diff_files, *status_files])


def build_plan(files: list[str], *, base: str = "origin/HEAD") -> VerifyPlan:
    normalized = _normalize_paths(files)
    file_list = list(normalized)
    lanes = classify(file_list)
    lanes["macos"] = lanes["arm64"] = platform_lane(file_list)

    affected = tuple(sorted(lane for lane, active in lanes.items() if active))

    checks: list[CheckSpec] = list(ALWAYS_CHECKS)
    for surface in _SURFACE_ORDER:
        if lanes.get(surface):
            checks.extend(SURFACE_CHECKS[surface])

    return VerifyPlan(
        base=base,
        changed_files=normalized,
        affected_surfaces=affected,
        runnable_commands=tuple(spec.to_dict() for spec in checks),
    )


def run_plan(plan: VerifyPlan, *, repo_root: Path = _REPO_ROOT) -> int:
    total = len(plan.runnable_commands)
    passed = 0
    first_failure = 0

    for spec in plan.runnable_commands:
        cmd = [str(part) for part in spec["command"]]
        rel_cwd = str(spec.get("cwd", "."))
        cwd = repo_root if rel_cwd in ("", ".") else repo_root / rel_cwd
        cmd_str = shlex.join(cmd)
        check_id = str(spec["id"])

        try:
            proc = subprocess.run(cmd, cwd=cwd, check=False)
            rc = proc.returncode
        except OSError as exc:
            print(f"[FAIL] {check_id} (exec error: {exc}): {cmd_str}", file=sys.stderr)
            rc = 127

        if rc == 0:
            passed += 1
            print(f"[PASS] {check_id}: {cmd_str}")
        else:
            if first_failure == 0:
                first_failure = rc
            print(f"[FAIL] {check_id} (exit {rc}): {cmd_str}", file=sys.stderr)

    print(f"Summary: {passed}/{total} checks passed")
    return first_failure


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Plan or run safe local verification checks for changed repository surfaces.",
    )
    parser.add_argument(
        "--base",
        help="Git base ref for diffing when --files is omitted (default: origin/HEAD).",
    )
    parser.add_argument(
        "--files",
        nargs="*",
        default=None,
        help="Explicit list of repository-relative changed files (skips git inspection).",
    )
    parser.add_argument(
        "--run",
        action="store_true",
        help="Execute each planned check sequentially and exit non-zero on failure.",
    )
    args = parser.parse_args(argv)

    if args.files is not None:
        changed_files = args.files
        base = args.base or "origin/HEAD"
    else:
        base = args.base or default_ref(_REPO_ROOT)
        try:
            changed_files = list(collect_git_changed_files(base))
        except RuntimeError as exc:
            print(f"verify_plan: {exc}", file=sys.stderr)
            return 2

    plan = build_plan(changed_files, base=base)
    if args.run:
        return run_plan(plan)

    print(json.dumps(plan.to_dict(), indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
