#!/usr/bin/env python3
"""Fail when a store migration shipped in a release tag was modified, deleted, or renamed.

The baseline is the previous release tag, never a branch: the audit runs on a candidate that is
already on main, so origin/main would compare the candidate with itself. Against that same tag it
also runs check_migration_numbers.py and check_migration_data.py on the migrations the release
interval added.

    python3 scripts/ci/check_release_migrations.py
    python3 scripts/ci/check_release_migrations.py --tag v0.0.1-alpha.1.1 --head HEAD
"""

from __future__ import annotations

import argparse
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Literal

import check_migration_data
import check_migration_numbers
from check_migration_numbers import DIR, LEGACY_DIRS, GitError, _NAME, _commit, _git


@dataclass(frozen=True)
class Blob:
    path: str
    oid: str


@dataclass(frozen=True)
class Violation:
    kind: Literal["modified", "deleted"]
    path: str
    tag: str


def _blobs_in(repo: Path, commit: str, directory: str) -> tuple[Blob, ...]:
    out = _git(repo, "ls-tree", "-r", "-z", commit, "--", directory)
    blobs: list[Blob] = []
    for entry in out.split("\0"):
        if not entry:
            continue
        meta, sep, path = entry.partition("\t")
        if not sep:
            continue
        parts = meta.split()
        if len(parts) != 3 or parts[1] != "blob":
            continue
        if _NAME.fullmatch(path.rsplit("/", 1)[-1]):
            blobs.append(Blob(path=path, oid=parts[2]))
    return tuple(blobs)


def blobs_at(repo: Path, rev: str, *, allow_legacy: bool = False) -> tuple[Blob, ...]:
    commit = _commit(repo, rev)
    blobs = _blobs_in(repo, commit, DIR)
    if blobs or not allow_legacy:
        return blobs
    for legacy in LEGACY_DIRS:
        blobs = _blobs_in(repo, commit, legacy)
        if blobs:
            return blobs
    return ()


def latest_release_tag(repo: Path, head_commit: str) -> str | None:
    out = _git(repo, "-c", "versionsort.suffix=-", "tag", "--list", "v*", "--sort=-v:refname")
    for raw in out.splitlines():
        tag = raw.strip()
        if not tag:
            continue
        tag_commit = _git(repo, "rev-parse", "--verify", "--quiet", f"{tag}^{{commit}}", check=False).strip()
        if not tag_commit or tag_commit == head_commit:
            continue
        return tag
    return None


def judge(tag: str, released: tuple[Blob, ...], current: tuple[Blob, ...]) -> tuple[Violation, ...]:
    current_by_name = {blob.path.rsplit("/", 1)[-1]: blob for blob in current}
    violations: list[Violation] = []
    for blob in sorted(released, key=lambda item: item.path):
        name = blob.path.rsplit("/", 1)[-1]
        match = current_by_name.get(name)
        if match is None:
            violations.append(Violation("deleted", blob.path, tag))
        elif match.oid != blob.oid:
            violations.append(Violation("modified", match.path, tag))
    return tuple(violations)


def render(violation: Violation) -> str:
    action = "was deleted or renamed" if violation.kind == "deleted" else "was modified"
    return (
        f"::error file={violation.path}::{violation.path} was shipped in {violation.tag} "
        f"and {action}; released migrations are immutable (add a new migration instead)"
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    parser.add_argument("--tag", default=None, help="release tag to compare against (default: latest v* tag before --head)")
    parser.add_argument("--head", default="HEAD", help="head commit (default: HEAD)")
    parser.add_argument("--repo", type=Path, default=Path.cwd())
    parser.add_argument(
        "--allow-missing-tag",
        action="store_true",
        help="exit 0 instead of 2 when no prior v* release tag exists",
    )
    args = parser.parse_args(argv)
    repo = args.repo.resolve()
    try:
        head_commit = _commit(repo, args.head)
        tag = args.tag if args.tag is not None else latest_release_tag(repo, head_commit)
        if tag is None:
            if args.allow_missing_tag:
                print("check_release_migrations: no prior v* release tag found; skipped (--allow-missing-tag)")
                return 0
            print(
                "check_release_migrations: no prior v* release tag found (pass --tag <tag> or --allow-missing-tag)",
                file=sys.stderr,
            )
            return 2
        released = blobs_at(repo, tag, allow_legacy=True)
        current = blobs_at(repo, head_commit, allow_legacy=False)
    except GitError as exc:
        print(f"check_release_migrations: {exc}", file=sys.stderr)
        return 2
    rc = 0
    if violations := judge(tag, released, current):
        print("\n".join(render(item) for item in violations))
        print(
            f"check_release_migrations: {len(violations)} released migration(s) changed since {tag}",
            file=sys.stderr,
        )
        rc = 1
    else:
        added = len(current) - len(released)
        print(f"check_release_migrations: all {len(released)} migration(s) from {tag} are unchanged ({added} added)")
    interval = ["--base", tag, "--head", head_commit, "--repo", str(repo)]
    for check in (check_migration_numbers, check_migration_data):
        rc = max(rc, check.main(interval))
    return rc


if __name__ == "__main__":
    sys.exit(main())
