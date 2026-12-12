"""Fails a release tag that docs/versioning.md does not allow yet.

Usage: milestone_closed.py <version> --tags <file> --notes <file> < milestones.json

milestones.json is the GitHub milestones API (state=all), --tags a file with the repository's tags one per line, and
--notes the release notes `docs/releases/<version>.md` of the tagged commit (it may be missing).

- `0.0.1-alpha.N` closes milestone MN, and `0.0.1-alpha.4` closes M2, M3 and M4 together. Each milestone it closes
  must exist once, be closed and have no open issue, and the notes' `## Exit criteria` table must name it in a row
  whose state is `Done: <evidence>`.
- `0.0.1-alpha.2` and `0.0.1-alpha.3` are never made, nor any `0.0.1-alpha.2.K` or `0.0.1-alpha.3.K`.
- `0.0.1-alpha.N.K` needs the tag `v0.0.1-alpha.N`.
- A build with `+dev` is not a release and passes.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

RELEASE = re.compile(r"^0\.0\.1-alpha\.([1-9][0-9]*)(?:\.([1-9][0-9]*))?$")
# alpha.4 closes M2, M3 and M4; every other alpha.N closes MN.
CLOSES = {4: (2, 3, 4)}
NEVER = {2, 3}
ROW = re.compile(r"^\|\s*(?P<what>[^|]*?)\s*\|\s*(?P<state>[^|]*?)\s*\|\s*$")


def closes(n: int) -> tuple[int, ...]:
    return CLOSES.get(n, (n,))


def exit_rows(notes: str | None) -> list[tuple[str, str]]:
    """The rows of the notes' `## Exit criteria` table: (criterion, state)."""
    if notes is None:
        return []
    rows, inside = [], False
    for line in notes.splitlines():
        if line.startswith("## "):
            inside = line.strip() == "## Exit criteria"
            continue
        found = ROW.match(line) if inside else None
        if found and not set(found["state"]) <= set("-: "):
            rows.append((found["what"], found["state"]))
    return rows[1:]  # the first row is the header


def milestone_problem(version: str, number: int, milestones: list[dict], rows: list[tuple[str, str]]) -> str | None:
    prefix = f"M{number} "
    named = [m for m in milestones if m["title"].startswith(prefix)]
    if len(named) != 1:
        return f"{version} closes milestone M{number}, but {len(named)} milestones have a title starting {prefix!r}"
    title = named[0]["title"]
    if named[0]["open_issues"]:
        return f"{version} closes milestone {title!r}, which still has {named[0]['open_issues']} open issues"
    if named[0]["state"] != "closed":
        return f"{version} closes milestone {title!r}, which is not closed"
    mine = [state for what, state in rows if re.search(rf"\bM{number}\b", what)]
    if not any(re.fullmatch(r"Done:\s*\S.*", state) for state in mine):
        return (f"{version} closes milestone {title!r}, but the release notes' Exit criteria have no row for M{number}"
                " whose state is 'Done: <evidence>'")
    return None


def problem(version: str, milestones: object, tags: set[str], notes: str | None) -> str | None:
    """Why `version` may not be released now, or None."""
    found = RELEASE.match(version)
    if not found:
        return None
    n, k = int(found.group(1)), found.group(2)
    if n in NEVER:
        return f"{version}: there is no 0.0.1-alpha.{n} release; 0.0.1-alpha.4 closes M2, M3 and M4 together"
    if k:
        base = f"v0.0.1-alpha.{n}"
        return None if base in tags else f"{version} follows {base}, which is not tagged"
    if not isinstance(milestones, list) or not all(
        isinstance(m, dict) and isinstance(m.get("title"), str) and isinstance(m.get("open_issues"), int)
        and m.get("state") in ("open", "closed") for m in milestones
    ):
        return "the milestones read from GitHub are not a list of milestones"
    rows = exit_rows(notes)
    for number in closes(n):
        if reason := milestone_problem(version, number, milestones, rows):
            return reason
    return None


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("version")
    parser.add_argument("--tags", type=Path, required=True)
    parser.add_argument("--notes", type=Path, required=True)
    args = parser.parse_args()
    try:
        milestones = json.load(sys.stdin)
        tags = set(args.tags.read_text().split())
    except (OSError, ValueError) as error:
        print(f"::error::could not read the milestones or the tags: {error}")
        return 1
    notes = args.notes.read_text() if args.notes.is_file() else None
    reason = problem(args.version, milestones, tags, notes)
    if reason:
        print(f"::error::{reason}")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
