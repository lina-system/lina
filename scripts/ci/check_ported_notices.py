#!/usr/bin/env python3
"""Fail when a part of the tree that came from another project has no row in docs/licenses.md, or when the files under
the LINA Module License and the list of what it covers differ, or when its terms are not the approved text.

    python3 scripts/ci/check_ported_notices.py [--root <checkout>]
"""

from __future__ import annotations

import argparse
import hashlib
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
SPDX = re.compile(r"SPDX-Licen[cs]e-Identifier:\s*([^\n]*?)\s*(?:-->|\*/)?\s*$", re.IGNORECASE)
OWN = "LicenseRef-Sustainable-Use-1.0"
# The second licence of LINA's own code: its identifier, its text and the list of what it covers.
MODULE = "LicenseRef-LINA-Module-1.1"
MODULE_TEXT = "LICENSES/LINA-Module-1.1.txt"
# The owner approved this exact text (lina#3117). Other terms need a new approval and a version of their own.
MODULE_TEXT_SHA256 = "5500326fbe84eb89b52bb680097c5c9eafe66ef54c82522d5971d7a9e688436b"
MODULE_LIST = "LICENSES/module-files.txt"
MODULE_FOLDERS = ("cognition-engine/", "core/src/memory/", "core/src/world/", "world-engine/")
# Folders that hold code of the two modules beside other code, each with its parts that are not theirs: a file or a folder
# by its name without the extension. They are named here and not in MODULE_LIST, because the terms cover every file of a
# folder that list names.
MIXED_FOLDERS = {"core/src/application/": {"capture", "evaluation", "intake", "sessions", "upkeep"}}
# Covered files that need no identifier: prompts and data, whose text is used as it is.
MODULE_TEXTS = (".md", ".txt", ".json", ".jsonl")
# Covered files must be LINA's own, so more wordings of an outside origin count there.
MODULE_MARKER = re.compile(
    r"\b(derived|copied|translated) from (https?://|(?:www|github|gitlab|codeberg|bitbucket)\.|[\w.-]+/[\w.-]+(?![\w.-])(?= *(?:$|[(,;@]|v?\d|under\b)))"
    r"|\blicensed under\b(?! (?:the )?LINA\b)"
    r"|(?:\bcopyright\b(?=\s*(?:\(c\)|©|(?:19|20)\d\d))|(?:\(c\)|©)(?=\s*(?:19|20)\d\d))(?!(?:\(c\)|[©\d\s,-])*LINA\b)", re.IGNORECASE)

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

    in_slice = lambda path: any(path == c or (c.endswith("/") and path.startswith(c)) for c in covered)
    module: set[str] = set()
    for path in (MODULE_TEXT, MODULE_LIST):
        if not (root / path).is_file():
            errors.append(f"{path} is missing: it belongs to the LINA Module License")
    if (root / MODULE_TEXT).is_file() and hashlib.sha256((root / MODULE_TEXT).read_bytes()).hexdigest() != MODULE_TEXT_SHA256:
        errors.append(f"{MODULE_TEXT}: differs from the text the owner approved; restore it, or publish approved new terms as a new version")
    if (root / MODULE_LIST).is_file():
        folders, excluded = [], set()
        for line in (root / MODULE_LIST).read_text(encoding="utf-8").splitlines():
            if not line.strip() or line.startswith("#"):
                continue
            kind, _, entry = line.partition(" ")
            path, _, reason = entry.partition(": ")
            if kind in ("folder", "planned") and entry.endswith("/"):
                folders.append(entry)
                if kind == "folder" and not any(p.startswith(entry) for p in tracked):
                    errors.append(f"{MODULE_LIST}: the folder {entry} holds no file; correct it, or name it as planned")
                continue
            if kind not in ("covered", "excluded") or (kind == "excluded") != bool(reason.strip()):
                errors.append(f"{MODULE_LIST}: {line!r} is not 'folder PATH/', 'planned PATH/', 'covered PATH' or 'excluded PATH: REASON'")
                continue
            if path in module | excluded:
                errors.append(f"{MODULE_LIST}: {path} has two entries")
            if path not in tracked:
                errors.append(f"{MODULE_LIST}: {path} is not a file of this repository")
            elif kind == "covered" and in_slice(path):
                errors.append(f"{MODULE_LIST}: {path} lies in a row of {TABLE}, which has its own licence")
            elif kind == "excluded" and not path.startswith(tuple(folders)):
                errors.append(f"{MODULE_LIST}: {path} is excluded, but no folder above it is covered")
            (module if kind == "covered" else excluded).add(path)
        errors.extend(f"{MODULE_LIST}: does not name the folder {f}" for f in MODULE_FOLDERS if f not in folders)
        # After the split all four folders are planned and empty. The first file
        # in any of them restores the coverage requirement, even if excluded.
        if not module and any(path.startswith(tuple(folders)) for path in tracked):
            errors.append(f"{MODULE_LIST}: names no covered file")
        for path in tracked:
            if path.startswith(tuple(folders)) and path not in module | excluded:
                errors.append(f"{path}: new in a folder of the LINA Module License; add it to {MODULE_LIST} as covered, "
                              "or as excluded with a reason")
            for folder, others in MIXED_FOLDERS.items():
                if path.startswith(folder) and path not in module and path[len(folder):].split("/")[0].split(".")[0] not in others:
                    errors.append(f"{path}: new in {folder}, which requires a licence decision; add it to {MODULE_LIST} "
                                  "as covered, or name its part in MIXED_FOLDERS of this script")
    # The server archive still carries the terms and list when all module folders are planned.
    own = {"lina-server": {MODULE_TEXT, MODULE_LIST}}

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
            for path in sorted(({"LICENSE"} | own.get(archive, set()) | shipped.get(archive, set())) - carried.get(archive, set())):
                errors.append(f"{RELEASE_LIST}: the archive {archive} must carry {path} ({TABLE})")

    for path in tracked:
        in_row = in_slice(path)
        if path.startswith("LICENSES/"):
            if path != RELEASE_LIST and path not in named_notices and path not in all_carried:
                errors.append(f"{path}: no row of {TABLE} names it as a notice file")
            continue
        if not in_row and NOTICE_NAME.match(Path(path).name):
            errors.append(f"{path}: a licence, notice or source-record file outside every row of {TABLE}")
            continue
        try:
            text = (root / path).read_text(encoding="utf-8")
        except (UnicodeDecodeError, OSError):
            if path in module:
                errors.append(f"{path}: {MODULE_LIST} covers it, and it cannot be read as text")
            continue
        lines = text.splitlines()
        names = [spdx.group(1) if (spdx := SPDX.search(line)) else None for line in lines]
        if path in module and (set(names) - {MODULE, None} or (not path.lower().endswith(MODULE_TEXTS) and MODULE not in names[:2])):
            errors.append(f"{path}: {MODULE_LIST} covers it, so one of its first two lines, and no other licence line, must give {MODULE}")
        elif path not in module and MODULE in names:
            errors.append(f"{path}: carries {MODULE}, and {MODULE_LIST} does not cover it")
        if in_row:
            continue
        for number, (line, name) in enumerate(zip(lines, names), 1):
            if MARKER.search(line) or (MODULE_MARKER.search(line) if path in module else name not in (None, OWN, MODULE)):
                errors.append(f"{path}:{number}: names another source or licence, and " + (
                    "outside code is not accepted in covered files" if path in module else f"no row of {TABLE} holds the file"))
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
