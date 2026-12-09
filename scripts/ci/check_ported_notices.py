#!/usr/bin/env python3
"""Fail when a part of the tree that came from another project has no row in docs/licenses.md.

A licence asks that its notice travels with the code. That is easy to lose when a folder is
vendored or a file is adapted in a change about something else, so the table of inherited
sources (docs/licenses.md) and the list of files a release carries (LICENSES/release-notices.txt)
are held against the tree:

* a licence, notice or source-record file outside every row;
* a file outside every row that says it was vendored, adapted or ported from somewhere, or whose
  SPDX line is not AGPL-3.0-only;
* a row with an empty cell, or a path or notice file that does not exist;
* a file in LICENSES/ that no row names;
* a notice file of a slice that ships in an archive and is missing from the release list.

    python3 scripts/ci/check_ported_notices.py [--root <checkout>]
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from pathlib import Path

TABLE = "docs/licenses.md"
RELEASE_LIST = "LICENSES/release-notices.txt"
ARCHIVES = {"lina-core", "lina-engine", "app"}
COLUMNS = ["Slice", "Paths", "Source", "Licence", "Notice files", "Source offer", "Ships in", "Decision"]
NOTICE_NAME = re.compile(r"^(LICEN[SC]E|NOTICE|COPYING|UNLICENSE|THIRD-PARTY|UPSTREAM|PATENTS)")
MARKER = re.compile(r"\b(vendored|adapted|ported) from\b", re.IGNORECASE)
SPDX = re.compile(r"SPDX-License-Identifier:\s*([^\n]*?)\s*(?:-->|\*/)?\s*$")
OWN = "AGPL-3.0-only"


def _cells(line: str) -> list[str]:
    return [cell.strip() for cell in line.strip().strip("|").split("|")]


def _tables(text: str) -> list[list[list[str]]]:
    tables, current = [], []
    for line in text.splitlines():
        if line.startswith("|"):
            current.append(_cells(line))
        elif current:
            tables.append(current)
            current = []
    if current:
        tables.append(current)
    return tables


def _quoted(cell: str) -> list[str]:
    return re.findall(r"`([^`]+)`", cell)


def _under(path: str, covered: list[str]) -> bool:
    return any(path == c or (c.endswith("/") and path.startswith(c)) for c in covered)


def check(root: Path) -> list[str]:
    table = root / TABLE
    if not table.is_file():
        return [f"{TABLE} is missing: it holds one row for each inherited source"]
    tracked = subprocess.run(
        ["git", "ls-files", "-z"], cwd=root, capture_output=True, text=True, encoding="utf-8", check=True
    ).stdout.split("\0")
    tracked = [p for p in tracked if p]
    errors: list[str] = []
    covered: list[str] = []
    named_notices: set[str] = set()
    shipped: dict[str, set[str]] = {}
    slices = 0
    for rows in _tables(table.read_text(encoding="utf-8")):
        head, body = rows[0], rows[2:]
        if head[0] == "Path":
            covered += [p for row in body for p in _quoted(row[0])]
        if head != COLUMNS:
            continue
        for row in body:
            slices += 1
            name = row[0] or "(a row with no name)"
            if len(row) != len(COLUMNS) or not all(row):
                errors.append(f"{TABLE}: the row {name} has an empty or missing cell")
                continue
            paths, notices, ships = _quoted(row[1]), _quoted(row[4]), _quoted(row[6])
            if not paths:
                errors.append(f"{TABLE}: the row {name} names no path")
            if not notices:
                errors.append(f"{TABLE}: the row {name} names no notice file")
            for path in paths + notices:
                if not (root / path).exists():
                    errors.append(f"{TABLE}: the row {name} names {path}, which does not exist")
            unknown = set(ships) - ARCHIVES
            if unknown or (not ships and row[6] != "repository only"):
                errors.append(f"{TABLE}: the row {name} ships in {row[6]!r}; use {sorted(ARCHIVES)} or 'repository only'")
            covered += paths
            named_notices.update(notices)
            for archive in ships:
                shipped.setdefault(archive, set()).update(notices)
    if not slices:
        errors.append(f"{TABLE}: no table with the columns {' | '.join(COLUMNS)}")

    carried: dict[str, set[str]] = {}
    all_carried: set[str] = set()
    release = root / RELEASE_LIST
    if not release.is_file():
        errors.append(f"{RELEASE_LIST} is missing: it lists the files each release archive carries")
    else:
        for line in release.read_text(encoding="utf-8").splitlines():
            if not line.strip() or line.startswith("#"):
                continue
            path, *archives = line.split()
            if not (root / path).is_file():
                errors.append(f"{RELEASE_LIST}: {path} does not exist")
            if not archives or set(archives) - ARCHIVES:
                errors.append(f"{RELEASE_LIST}: {path} needs archives out of {sorted(ARCHIVES)}")
            all_carried.add(path)
            for archive in archives:
                carried.setdefault(archive, set()).add(path)
        for archive in sorted(ARCHIVES):
            for path in sorted(({"LICENSE"} | shipped.get(archive, set())) - carried.get(archive, set())):
                errors.append(f"{RELEASE_LIST}: the archive {archive} must carry {path} ({TABLE})")

    for path in tracked:
        if path.startswith("LICENSES/"):
            if path != RELEASE_LIST and path not in named_notices and path not in all_carried:
                errors.append(f"{path}: no row of {TABLE} names it as a notice file")
            continue
        if _under(path, covered):
            continue
        if NOTICE_NAME.match(Path(path).name):
            errors.append(f"{path}: a licence, notice or source-record file outside every row of {TABLE}")
            continue
        try:
            text = (root / path).read_text(encoding="utf-8")
        except (UnicodeDecodeError, OSError):
            continue
        for number, line in enumerate(text.splitlines(), 1):
            spdx = SPDX.search(line)
            if MARKER.search(line) or (spdx and spdx.group(1) != OWN):
                errors.append(f"{path}:{number}: names another source or licence, and no row of {TABLE} holds the file")
                break
    return errors


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[2])
    errors = check(parser.parse_args().root)
    for error in errors:
        print(error, file=sys.stderr)
    if errors:
        print(f"\n{len(errors)} problem(s). How to add a slice: {TABLE}, 'Adding a slice'.", file=sys.stderr)
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
