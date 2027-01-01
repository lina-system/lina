#!/usr/bin/env python3
"""Fail when a decision record is named by a bare number, or a named or linked record does not exist.

    python3 scripts/ci/check_adr_refs.py [--root <checkout>]

LINA and Psyche both number their records from 0001, so a reference says `LINA 0004` or `Psyche 0004`.

- Documents and the JSON of .design-map/ may hold no bare 00NN. Fences, link targets, addresses and code spans that
  hold more than the number are not read. A card's `adrs` are LINA numbers, and each needs its file.
- Code is read only for "decision 00NN", "record 00NN" and "ADR 00NN", so a mode, a colour, a fraction or an ID passes.
- `LINA 00NN` and a link into docs/decisions/ must name a record of this repository. Psyche's numbers are not checked.

Migrations have four digits too, so a line with the word "migration" may name one.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from collections.abc import Iterator
from pathlib import Path

DECISIONS = "docs/decisions/"
INDEX = DECISIONS + "README.md"
MAP = ".design-map/map.json"
# The section of the index that maps the numbers used before 2027-01-01.
EARLIER = "## Earlier numbers"

SKIPPED = re.compile(
    r"^(?:CHANGELOG\.md|.*/CHANGELOG\.md|changelog\.d/.*|docs/releases/.*|docs/MANIFESTO(?:\.ko)?\.md|LICENSES/.*"
    r"|.*\.lock|.*lock\.json|.*lock\.ya?ml|.*\.generated\.ts"
    r"|scripts/ci/check_adr_refs\.py|tests/ci/test_check_(?:adr_refs|arch_doc_links)\.py)$"  # the tests make up records
)
CODE_SUFFIXES = frozenset({
    ".rs", ".py", ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".swift", ".kt", ".sql", ".sh", ".css", ".html",
    ".toml", ".yml", ".yaml", ".json",
})

NUMBER = r"00\d\d"
# re.A lets a Korean particle follow a number: 0004를. 0004 as a word of its own: not 0o022, 0.0015, v1:0001, #0002, 0001-name, 00:0012 or 2026-0012.
BARE = re.compile(rf"(?<![\w.:#/+-])(?<!\d,)(?P<number>{NUMBER})(?![\w:/+-]|[.,]\d)", re.A)
# A list or a range of records: 0003/0004, 0003-0009.
JOINED = re.compile(rf"(?<![\w.:#/+-])({NUMBER})\s*[-–~/,]\s*(?={NUMBER}\b)", re.A)
IN_CODE = re.compile(rf"(?i)\b(?:decisions?|records?|ADRs?)[\s:#-]*(?P<number>{NUMBER})\b", re.A)
NAMED = re.compile(rf"\b(?P<owner>LINA|Psyche) (?P<number>{NUMBER})\b", re.A)
LINKED = re.compile(r"(?<![\w-])decisions/(?P<file>00\d\d-[\w.-]*\.md)")
URL = re.compile(r"[a-z][\w+.-]*://[^\s)>\"'\]]+")
TARGET = re.compile(r"(?<=\])\([^()\s]*\)")
# A span that is more than a number is code. `0004` alone is still a reference.
SPAN = re.compile(rf"(`+)(?!{NUMBER}\1).+?\1")
TITLE = re.compile(rf"^# (?:LINA )?{NUMBER}\. ")


def tracked(root: Path) -> list[str]:
    out = subprocess.check_output(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"], cwd=root, text=True,
    )
    return sorted({path for path in out.split("\0") if path and (root / path).is_file()})


def strings(value: object, where: str) -> Iterator[tuple[str, str]]:
    """Each text of a JSON value with its place. The numbers in a card's `adrs` are checked as numbers."""
    if isinstance(value, str):
        yield where, value
    elif isinstance(value, list):
        for index, entry in enumerate(value):
            name = entry.get("id", index) if isinstance(entry, dict) else index
            yield from strings(entry, f"{where}[{name}]")
    elif isinstance(value, dict):
        for key, entry in value.items():
            if key != "adrs":
                yield from strings(entry, f"{where}.{key}")


def check_text(where: str, line: str, records: dict[str, str], *, prose: bool) -> list[str]:
    plain = URL.sub(" ", line)
    errors = [
        f"{where}: {DECISIONS}{match['file']} does not exist. Link a current record of {INDEX}."
        for match in LINKED.finditer(plain) if match["file"] not in records.values()
    ]
    errors.extend(
        f"{where}: LINA {match['number']} does not exist. {INDEX} says what replaced an earlier number."
        for match in NAMED.finditer(plain) if match["owner"] == "LINA" and match["number"] not in records
    )
    if "migration" in line.lower():
        return errors
    pattern = IN_CODE
    if prose:
        pattern = BARE
        for unread in (SPAN, TARGET, NAMED):
            plain = unread.sub(" ", plain)
        plain = JOINED.sub(r"\1 ", plain)
    errors.extend(
        f"{where}: {match['number']} does not say whose record it is. "
        f"Write `LINA {match['number']}` or `Psyche {match['number']}`."
        for match in pattern.finditer(plain)
    )
    return errors


def check_document(path: str, text: str, records: dict[str, str]) -> list[str]:
    errors: list[str] = []
    fence = earlier = False
    for number, line in enumerate(text.splitlines(), 1):
        if line.lstrip().startswith(("```", "~~~")):
            fence = not fence
            continue
        if path == INDEX and line.startswith("## ") and not fence:
            earlier = line.strip() == EARLIER
        if fence or (path.startswith(DECISIONS) and TITLE.match(line)):
            continue
        # The table of earlier numbers is the one place for them. Its links to current records are still checked.
        found = check_text(f"{path}:{number}", line, records, prose=not earlier)
        errors.extend(found)
    return errors


def check_map(path: str, text: str, records: dict[str, str]) -> list[str]:
    try:
        data = json.loads(text)
    except json.JSONDecodeError as error:
        return [f"{path}: not valid JSON: {error}"]
    errors: list[str] = []
    for where, value in strings(data, path):
        errors.extend(check_text(where, value, records, prose=True))
    if path == MAP:
        errors.extend(
            f"{path}: card {card.get('id')} names record {adr}, which is not in {DECISIONS}"
            for card in data.get("items", []) for adr in card.get("adrs", []) if adr not in records
        )
    return errors


def check_repo(root: Path) -> list[str]:
    records: dict[str, str] = {}
    errors: list[str] = []
    for file in sorted((root / DECISIONS).glob("00[0-9][0-9]-*.md")):
        number = file.name[:4]
        if number in records:
            errors.append(f"{DECISIONS}{file.name}: number {number} is taken by {records[number]}")
        records[number] = file.name
    for path in tracked(root):
        suffix = Path(path).suffix
        if SKIPPED.match(path) or (suffix != ".md" and suffix not in CODE_SUFFIXES):
            continue
        try:
            text = (root / path).read_text(encoding="utf-8")
        except UnicodeDecodeError:
            continue
        if path.startswith(".design-map/") and suffix == ".json":
            errors.extend(check_map(path, text, records))
        elif suffix == ".md":
            errors.extend(check_document(path, text, records))
        else:
            for number, line in enumerate(text.splitlines(), 1):
                errors.extend(check_text(f"{path}:{number}", line, records, prose=False))
    return errors


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[2])
    errors = check_repo(parser.parse_args().root)
    for error in errors:
        print(f"::error::{error}", file=sys.stderr)
    return 1 if errors else 0


if __name__ == "__main__":
    raise SystemExit(main())
