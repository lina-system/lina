#!/usr/bin/env python3
"""Fail when a part of the tree that came from another project has no row in docs/licenses.md.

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
ARCHIVES = {"lina-server", "lina-agent-runtime"}
COLUMNS = ["Slice", "Paths", "Source", "Licence", "Notice files", "Source offer", "Ships in", "Decision"]
NOTICE_NAME = re.compile(r"^(LICEN[SC]E|NOTICE|COPYING|UNLICENSE|THIRD-PARTY|UPSTREAM|PATENTS)")
MARKER = re.compile(r"\b(vendored|adapted|ported) from\b", re.IGNORECASE)
SPDX = re.compile(r"SPDX-License-Identifier:\s*([^\n]*?)\s*(?:-->|\*/)?\s*$")
OWN = "LicenseRef-Sustainable-Use-1.0"

def check(root: Path) -> list[str]:
    table = root / TABLE
    if not table.is_file():
        return [f"{TABLE} is missing: it holds one row for each inherited source"]
    tracked = [p for p in subprocess.run(
        ["git", "ls-files", "-z"], cwd=root, capture_output=True, text=True, encoding="utf-8", check=True
    ).stdout.split("\0") if p]
    tables, current = [], []
    for line in table.read_text(encoding="utf-8").splitlines():
        if line.startswith("|"):
            current.append([c.strip() for c in line.strip().strip("|").split("|")])
        elif current:
            tables.append(current)
            current = []
    if current:
        tables.append(current)

    quoted = lambda cell: re.findall(r"`([^`]+)`", cell)
    errors, covered, named_notices, shipped, slices = [], [], set(), {}, 0
    for rows in tables:
        head, body = rows[0], rows[2:]
        if head[0] == "Path":
            covered += [p for row in body for p in quoted(row[0])]
        if head != COLUMNS:
            continue
        for row in body:
            slices += 1
            name = row[0] or "(a row with no name)"
            if len(row) != len(COLUMNS) or not all(row):
                errors.append(f"{TABLE}: the row {name} has an empty or missing cell")
                continue
            paths, notices, ships = quoted(row[1]), quoted(row[4]), quoted(row[6])
            if not paths:
                errors.append(f"{TABLE}: the row {name} names no path")
            if not notices:
                errors.append(f"{TABLE}: the row {name} names no notice file")
            errors.extend(f"{TABLE}: the row {name} names {p}, which does not exist" for p in paths + notices if not (root / p).exists())
            if (set(ships) - ARCHIVES) or (not ships and row[6] != "repository only"):
                errors.append(f"{TABLE}: the row {name} ships in {row[6]!r}; use {sorted(ARCHIVES)} or 'repository only'")
            covered += paths
            named_notices.update(notices)
            for archive in ships:
                shipped.setdefault(archive, set()).update(notices)
    if not slices:
        errors.append(f"{TABLE}: no table with the columns {' | '.join(COLUMNS)}")

    carried, all_carried, release = {}, set(), root / RELEASE_LIST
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
        elif any(path == c or (c.endswith("/") and path.startswith(c)) for c in covered):
            continue
        elif NOTICE_NAME.match(Path(path).name):
            errors.append(f"{path}: a licence, notice or source-record file outside every row of {TABLE}")
        else:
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
