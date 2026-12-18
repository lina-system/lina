"""Fails a release tag that docs/development/versioning.md does not allow.

Usage: milestone_closed.py <version> --notes <file> --branches <file> < milestones.json

milestones.json is the GitHub milestones API (state=all), --notes the release notes `docs/releases/<version>.md` of the
tagged commit (it may be missing), and --branches the branches that contain the tagged commit, one per line.

During the alpha only a milestone release `0.0.N` (N >= 3) is tagged, on a commit of the trunk (`main`, named `dev`
before the switch):

- It closes milestone MN and every MN.x (`M3`, `M3.5`, `M3.6`): each of them, and any other milestone the notes'
  `## Milestones` table names, exists once, is closed and has no open issue. MN and each MN.x have a row in that table
  whose state is `Done: <evidence>`.
- A candidate (`-rc.K`), a nightly (`-nightly.YYYYMMDD`), a development build (`-dev.<count>`), a fix release, the old
  `0.0.1-alpha` form and a `0.M.P` of the stage after the alpha are not alpha releases.
- A release whose milestones read is not a list of milestones fails.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

RELEASE = re.compile(r"^0\.0\.([1-9][0-9]*)$")
# M0 and M1 shipped as 0.0.1-alpha.1; M2 ships in 0.0.3 with M3.
FIRST = 3
# The trunk is renamed from dev to main after M3.6 closes; a release is a commit of either name.
TRUNK = {"main", "dev"}
STAGE = re.compile(r"^M([0-9]+(?:\.[0-9]+)?) ")
ROW = re.compile(r"^\|\s*(?P<what>[^|]*?)\s*\|\s*(?P<state>[^|]*?)\s*\|\s*$")


def milestone_rows(notes: str | None) -> dict[str, str]:
    """The stages the notes' `## Milestones` table names (`3.6`), each with its state."""
    if notes is None:
        return {}
    rows, inside, header = {}, False, True
    for line in notes.splitlines():
        if line.startswith("## "):
            inside, header = line.strip() == "## Milestones", True
            continue
        found = ROW.match(line) if inside else None
        if not found or set(found["state"]) <= set("-: "):
            continue
        if header:  # the first row of the table names its columns
            header = False
            continue
        if stage := STAGE.match(found["what"] + " "):
            rows[stage.group(1)] = found["state"]
    return rows


def is_milestones(milestones: object) -> bool:
    return isinstance(milestones, list) and all(
        isinstance(m, dict)
        and isinstance(m.get("title"), str)
        and isinstance(m.get("open_issues"), int)
        and m.get("state") in ("open", "closed")
        for m in milestones
    )


def closed_problem(version: str, stage: str, milestones: list[dict]) -> str | None:
    named = [m for m in milestones if m["title"].startswith(f"M{stage} ")]
    if len(named) != 1:
        return f"{version} closes milestone M{stage}, but {len(named)} milestones have a title starting 'M{stage} '"
    if named[0]["open_issues"]:
        return f"{version} closes milestone {named[0]['title']!r}, which still has {named[0]['open_issues']} open issues"
    if named[0]["state"] != "closed":
        return f"{version} closes milestone {named[0]['title']!r}, which is not closed"
    return None


def problem(version: str, milestones: object, notes: str | None, branches: set[str]) -> str | None:
    """Why the tag `v<version>` may not be released now, or None."""
    found = RELEASE.match(version)
    if not found:
        return (
            f"{version} is not an alpha release: only 0.0.N is tagged; candidates, nightlies, development builds and"
            " fix releases are never tagged during the alpha"
        )
    n = int(found.group(1))
    if n < FIRST:
        return f"{version}: the first alpha release of this scheme is 0.0.{FIRST}, which closes M2 and M{FIRST}"
    if not TRUNK & branches:
        return f"v{version} is not on main: an alpha release is a commit of the trunk"
    if not is_milestones(milestones):
        return "the milestones read from GitHub are not a list of milestones"
    own = sorted(
        {stage.group(1) for m in milestones if (stage := STAGE.match(m["title"]))
         and (stage.group(1) == str(n) or stage.group(1).startswith(f"{n}."))} | {str(n)},
        key=lambda s: [int(part) for part in s.split(".")],
    )
    rows = milestone_rows(notes)
    for stage in own:
        if reason := closed_problem(version, stage, milestones):
            return reason
        if not re.fullmatch(r"Done:\s*\S.*", rows.get(stage, "")):
            return (
                f"{version} closes milestone M{stage}, but the release notes' Milestones table has no row for"
                f" M{stage} whose state is 'Done: <evidence>'"
            )
    for stage in sorted(set(rows) - set(own)):
        if reason := closed_problem(version, stage, milestones):
            return reason
    return None


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("version")
    parser.add_argument("--notes", type=Path, required=True)
    parser.add_argument("--branches", type=Path, required=True)
    args = parser.parse_args()
    try:
        milestones = json.load(sys.stdin)
        branches = set(args.branches.read_text().split())
    except (OSError, ValueError) as error:
        print(f"::error::could not read the milestones or the branches: {error}")
        return 1
    notes = args.notes.read_text() if args.notes.is_file() else None
    reason = problem(args.version, milestones, notes, branches)
    if reason:
        print(f"::error::{reason}")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
