#!/usr/bin/env python3
"""Fail when a change adds a store migration numbered too low, or two files share a number.

Judged on the trees of two commits, not the working tree:

* a file under ``services/store/migrations`` that the head adds, whose number is at or below
  the highest number on the base;
* two files on the head with one number.

Only names matching ``NNNN_<name>.sql`` (four digits, then a lowercase word) count.

    python scripts/ci/check_migration_numbers.py --base HEAD^1
    python scripts/ci/check_migration_numbers.py --base A --head B

Exit codes: 0 = ok, 1 = a number is too low or shared, 2 = git or usage error.
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path

DIR = "services/store/migrations"
_NAME = re.compile(r"^(\d{4})_[a-z0-9_]+\.sql$")


class GitError(RuntimeError):
    pass


@dataclass(frozen=True)
class Migration:
    number: str
    path: str


@dataclass(frozen=True)
class Below:
    path: str
    number: str
    highest: str


@dataclass(frozen=True)
class Shared:
    number: str
    paths: tuple[str, ...]


def _git(repo: Path, *args: str, check: bool = True) -> str:
    proc = subprocess.run(
        ["git", *args],
        cwd=repo,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="surrogateescape",
        stdin=subprocess.DEVNULL,
        timeout=60,
        check=False,
    )
    if check and proc.returncode != 0:
        raise GitError(f"git {' '.join(args)}: {proc.stderr.strip()}")
    return proc.stdout


def _commit(repo: Path, rev: str) -> str:
    got = _git(
        repo, "rev-parse", "--verify", "--quiet", f"{rev}^{{commit}}", check=False
    ).strip()
    if not got:
        raise GitError(f"not a commit: {rev}")
    return got


def migrations_at(repo: Path, rev: str) -> tuple[Migration, ...]:
    """A missing directory is an empty tree."""
    commit = _commit(repo, rev)
    out = _git(repo, "ls-tree", "-r", "--name-only", commit, "--", DIR)
    found = []
    for path in out.splitlines():
        match = _NAME.fullmatch(path.rsplit("/", 1)[-1])
        if match:
            found.append(Migration(match.group(1), path))
    return tuple(found)


def judge(
    base: tuple[Migration, ...], head: tuple[Migration, ...]
) -> tuple[Below | Shared, ...]:
    base_paths = {item.path for item in base}
    highest = max((item.number for item in base), default=None)
    added = [item for item in head if item.path not in base_paths]
    below = tuple(
        sorted(
            (
                Below(item.path, item.number, highest)
                for item in added
                if highest is not None and item.number <= highest
            ),
            key=lambda item: item.path,
        )
    )
    by_number: dict[str, list[str]] = {}
    for item in head:
        by_number.setdefault(item.number, []).append(item.path)
    shared = tuple(
        Shared(number, tuple(sorted(paths)))
        for number, paths in sorted(by_number.items())
        if len(paths) > 1
    )
    return below + shared


def render(finding: Below | Shared) -> str:
    if isinstance(finding, Below):
        return (
            f"::error file={finding.path}::{finding.path} is numbered {finding.number}, "
            f"at or below {finding.highest}; number it above {finding.highest}"
        )
    names = " and ".join(finding.paths)
    return f"::error::{names} share the number {finding.number}"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    parser.add_argument(
        "--base", default="HEAD^1", help="base commit (default: HEAD^1)"
    )
    parser.add_argument("--head", default="HEAD", help="head commit (default: HEAD)")
    parser.add_argument("--repo", type=Path, default=Path.cwd())
    args = parser.parse_args(argv)
    repo = args.repo.resolve()
    try:
        base = migrations_at(repo, args.base)
        head = migrations_at(repo, args.head)
    except GitError as exc:
        print(f"check_migration_numbers: {exc}", file=sys.stderr)
        return 2
    findings = judge(base, head)
    if findings:
        print("\n".join(render(item) for item in findings))
        return 1
    highest = max((item.number for item in base), default="none")
    print(f"check_migration_numbers: added migrations are above {highest}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
