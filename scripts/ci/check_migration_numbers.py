#!/usr/bin/env python3
"""Fail when a change adds a store migration numbered too low, or two files share a number.

    python scripts/ci/check_migration_numbers.py --base HEAD^1
    python scripts/ci/check_migration_numbers.py --base A --head B
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from collections import namedtuple
from pathlib import Path

DIR = "storage/postgres/migrations"
LEGACY_DIRS = ("services/store/migrations",)
_NAME = re.compile(r"^(\d{4})_[a-z0-9_]+\.sql$")

class GitError(RuntimeError):
    pass

Migration = namedtuple("Migration", "number path")
Below = namedtuple("Below", "path number highest")
Shared = namedtuple("Shared", "number paths")

def _git(repo: Path, *args: str, check: bool = True) -> str:
    proc = subprocess.run(
        ["git", *args], cwd=repo, capture_output=True, text=True,
        encoding="utf-8", errors="surrogateescape", stdin=subprocess.DEVNULL, timeout=60, check=False,
    )
    if check and proc.returncode != 0:
        raise GitError(f"git {' '.join(args)}: {proc.stderr.strip()}")
    return proc.stdout

def _commit(repo: Path, rev: str) -> str:
    got = _git(repo, "rev-parse", "--verify", "--quiet", f"{rev}^{{commit}}", check=False).strip()
    if not got:
        raise GitError(f"not a commit: {rev}")
    return got

def _list_migrations(repo: Path, commit: str, directory: str) -> tuple[Migration, ...]:
    out = _git(repo, "ls-tree", "-r", "--name-only", commit, "--", directory)
    return tuple(Migration(m.group(1), p) for p in out.splitlines() if (m := _NAME.fullmatch(p.rsplit("/", 1)[-1])))

def migrations_at(repo: Path, rev: str) -> tuple[Migration, ...]:
    commit = _commit(repo, rev)
    found = _list_migrations(repo, commit, DIR)
    if found:
        return found
    for legacy in LEGACY_DIRS:
        found = _list_migrations(repo, commit, legacy)
        if found:
            return found
    return ()

def _filename(path: str) -> str:
    return path.rsplit("/", 1)[-1]

def judge(base: tuple[Migration, ...], head: tuple[Migration, ...]) -> tuple[Below | Shared, ...]:
    base_names = {_filename(item.path) for item in base}
    highest = max((item.number for item in base), default=None)
    below = tuple(sorted(
        (Below(i.path, i.number, highest) for i in head if _filename(i.path) not in base_names and highest is not None and i.number <= highest),
        key=lambda item: item.path,
    ))
    by_number: dict[str, list[str]] = {}
    for item in head:
        by_number.setdefault(item.number, []).append(item.path)
    shared = tuple(Shared(num, tuple(sorted(paths))) for num, paths in sorted(by_number.items()) if len(paths) > 1)
    return below + shared

def render(finding: Below | Shared) -> str:
    if isinstance(finding, Below):
        return f"::error file={finding.path}::{finding.path} is numbered {finding.number}, at or below {finding.highest}; number it above {finding.highest}"
    return f"::error::{' and '.join(finding.paths)} share the number {finding.number}"

def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    parser.add_argument("--base", default="HEAD^1", help="base commit (default: HEAD^1)")
    parser.add_argument("--head", default="HEAD", help="head commit (default: HEAD)")
    parser.add_argument("--repo", type=Path, default=Path.cwd())
    args = parser.parse_args(argv)
    repo = args.repo.resolve()
    try:
        base, head = migrations_at(repo, args.base), migrations_at(repo, args.head)
    except GitError as exc:
        print(f"check_migration_numbers: {exc}", file=sys.stderr)
        return 2
    if findings := judge(base, head):
        print("\n".join(render(item) for item in findings))
        return 1
    highest = max((item.number for item in base), default="none")
    print(f"check_migration_numbers: added migrations are above {highest}")
    return 0

if __name__ == "__main__":
    sys.exit(main())
