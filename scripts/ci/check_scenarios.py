#!/usr/bin/env python3
"""Fail when a change breaks the identity of an official scenario (toolbox/scenarios/README.md).

    python3 scripts/ci/check_scenarios.py [--base HEAD^1] [--head HEAD]

Compared with the base commit, a removed ID must be in retired.txt, a retired ID stays there and names no
definition again, and a changed definition has a higher version. A file the build would leave out, such as a
definition named .yml, is refused. What else one tree alone can show, such as a duplicate ID or an unknown kit, is
refused by the loader and its tests (core/src/platform/assets/scenarios.rs), which also hold that a file is named by
its ID.
"""

from __future__ import annotations

import argparse
import re
import sys
from dataclasses import dataclass
from pathlib import Path

from check_migration_numbers import GitError, _commit, _git

DIR = "toolbox/scenarios"
_VERSION = re.compile(r"^version: *([0-9]+) *$", re.MULTILINE)


@dataclass(frozen=True)
class Catalog:
    """The text of each definition by ID, the retired IDs, and the names of files that are neither."""

    definitions: dict[str, str]
    retired: frozenset[str]
    others: frozenset[str]


def catalog_at(repo: Path, rev: str) -> Catalog:
    commit = _commit(repo, rev)
    definitions: dict[str, str] = {}
    retired: frozenset[str] = frozenset()
    others: set[str] = set()
    for entry in filter(None, _git(repo, "ls-tree", "-z", commit, "--", f"{DIR}/").split("\0")):
        about, path = entry.split("\t", 1)
        name = path.rsplit("/", 1)[-1]
        # A folder or a link holds something else here than what the build reads.
        if not about.startswith("100"):
            others.add(name)
        elif Path(name).suffix == ".yaml":
            definitions[name.removesuffix(".yaml")] = _git(repo, "show", f"{commit}:{path}")
        elif name == "retired.txt":
            lines = (line.strip() for line in _git(repo, "show", f"{commit}:{path}").splitlines())
            retired = frozenset(line for line in lines if line and not line.startswith("#"))
        elif name != "README.md":
            others.add(name)
    return Catalog(definitions, retired, frozenset(others))


def _version(text: str) -> int | None:
    found = _VERSION.search(text)
    return int(found.group(1)) if found else None


def judge(base: Catalog, head: Catalog) -> list[str]:
    findings = [
        f"{DIR}/{name}.yaml has no line `version: <number>`"
        for name, text in sorted(head.definitions.items())
        if _version(text) is None
    ]
    for name in sorted(head.others):
        findings.append(f"{DIR}/{name} is not shipped: a definition is a plain file named <id>.yaml")
    for name in sorted(base.definitions.keys() - head.definitions.keys() - head.retired):
        findings.append(f"{name} was removed: add it to {DIR}/retired.txt")
    for name in sorted(base.retired - head.retired):
        findings.append(f"{name} was retired and stays in {DIR}/retired.txt")
    for name in sorted((base.retired | head.retired) & head.definitions.keys()):
        findings.append(f"{DIR}/{name}.yaml uses a retired ID: give the scenario a new one")
    for name in sorted(base.definitions.keys() & head.definitions.keys()):
        before, after = base.definitions[name], head.definitions[name]
        old, new = _version(before), _version(after)
        if before != after and old is not None and new is not None and new <= old:
            findings.append(f"{DIR}/{name}.yaml changed: raise its version above {old}")
    return findings


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    parser.add_argument("--base", default="HEAD^1", help="base commit (default: HEAD^1)")
    parser.add_argument("--head", default="HEAD", help="head commit (default: HEAD)")
    parser.add_argument("--repo", type=Path, default=Path.cwd())
    args = parser.parse_args(argv)
    repo = args.repo.resolve()
    try:
        base, head = catalog_at(repo, args.base), catalog_at(repo, args.head)
    except GitError as exc:
        print(f"check_scenarios: {exc}", file=sys.stderr)
        return 2
    if findings := judge(base, head):
        print("\n".join(f"::error::{finding}" for finding in findings))
        return 1
    print(f"check_scenarios: {len(head.definitions)} definition(s), {len(head.retired)} retired")
    return 0


if __name__ == "__main__":
    sys.exit(main())
