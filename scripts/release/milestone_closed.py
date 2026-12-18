"""Fails a release tag that docs/development/versioning.md does not allow.

Usage: milestone_closed.py <version> --notes <file> --branches <file> --tags <file> < milestones.json

milestones.json is the GitHub milestones API (state=all), --notes the release notes `docs/releases/<version>.md` of the
tagged commit (it may be missing), --branches the branches that contain the tagged commit and --tags the repository's
tags, one per line.

- A release `0.M.P` closes the one milestone titled exactly with its version. Until the milestones are renamed, `0.0.3`
  and `0.0.4` close MN and every MN.x by their old names, and `0.1.0` M5 and every M5.x. `0.1.0` ends the alpha; there
  is no `0.0.5` or later.
- Each milestone a release closes, and any other milestone its notes' `## Milestones` table names, exists, is closed
  and has no open issue; the table has a row for each milestone it closes whose state is `Done: <evidence>`.
- `0.0.N` and `0.M.0` are tagged on the trunk (`main`, named `dev` before the switch). A fix release `0.M.P` (P > 0)
  is tagged on `release/0.M` after `v0.M.(P-1)`. There are no fix releases of the alpha.
- A candidate (`-rc.K`), a nightly (`-nightly.YYYYMMDD`), a development build (`-dev.<count>`) and `1.0` or later are
  not releases.
- A release whose milestones read is not a list of milestones fails.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

ALPHA = re.compile(r"^0\.0\.([1-9][0-9]*)$")
RELEASE = re.compile(r"^0\.([1-9][0-9]*)\.(0|[1-9][0-9]*)$")
# M0 and M1 shipped as 0.0.1-alpha.1; M2 ships in 0.0.3 with M3; M5 ships as 0.1.0.
FIRST_ALPHA, LAST_ALPHA, ALPHA_END = 3, 4, 5
# The trunk is renamed from dev to main after M3.6 closes; a release is a commit of either name.
TRUNK = {"main", "dev"}
# A milestone's key: its old stage name (`M3.6 ...`) or its version, the whole title (`0.2.0`); likewise a row's.
KEY = re.compile(r"^(?:(M[0-9]+(?:\.[0-9]+)?)(?: |$)|(0\.[0-9]+\.[0-9]+)$)")
ROW = re.compile(r"^\|\s*(?P<what>[^|]*?)\s*\|\s*(?P<state>[^|]*?)\s*\|\s*$")


def milestone_rows(notes: str | None) -> dict[str, str]:
    """The milestones the notes' `## Milestones` table names, by key, each with its state."""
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
        if key := key_of_text(found["what"]):
            rows[key] = found["state"]
    return rows


def is_milestones(milestones: object) -> bool:
    return isinstance(milestones, list) and all(
        isinstance(m, dict)
        and isinstance(m.get("title"), str)
        and isinstance(m.get("open_issues"), int)
        and m.get("state") in ("open", "closed")
        for m in milestones
    )


def key_of(milestone: dict) -> str | None:
    return key_of_text(milestone["title"])


def key_of_text(text: str) -> str | None:
    found = KEY.match(text)
    return (found.group(1) or found.group(2)) if found else None


def closed_problem(version: str, key: str, milestones: list[dict]) -> str | None:
    named = [m for m in milestones if key_of(m) == key]
    if len(named) != 1:
        title = f"{key} ..." if key.startswith("M") else key
        return f"{version} closes milestone {key}, but {len(named)} milestones are titled {title!r}"
    m = named[0]
    if m["open_issues"]:
        return f"{version} closes milestone {m['title']!r}, which still has {m['open_issues']} open issues"
    if m["state"] != "closed":
        return f"{version} closes milestone {m['title']!r}, which is not closed"
    return None


def stage_keys(n: int, milestones: list[dict]) -> list[str]:
    """MN and every MN.x among the milestones."""
    keys = {key for m in milestones if (key := key_of(m)) and key.startswith(f"M{n}.")} | {f"M{n}"}
    return sorted(keys, key=lambda k: [int(part) for part in k[1:].split(".")])


def own_milestones(version: str, milestones: list[dict]) -> list[str]:
    """The milestones a release closes: its own, else, before the renaming, the old stages of 0.0.N and 0.1.0."""
    if any(m["title"] == version for m in milestones):
        return [version]
    if alpha := ALPHA.match(version):
        return stage_keys(int(alpha.group(1)), milestones)
    if version == "0.1.0":
        return stage_keys(ALPHA_END, milestones)
    return [version]


def milestones_problem(version: str, own: list[str], milestones: list[dict], notes: str | None) -> str | None:
    rows = milestone_rows(notes)
    for key in own:
        if reason := closed_problem(version, key, milestones):
            return reason
        if not re.fullmatch(r"Done:\s*\S.*", rows.get(key, "")):
            return (
                f"{version} closes milestone {key}, but the release notes' Milestones table has no row for {key}"
                " whose state is 'Done: <evidence>'"
            )
    for key in sorted(set(rows) - set(own)):
        if reason := closed_problem(version, key, milestones):
            return reason
    return None


def problem(version: str, milestones: object, notes: str | None, branches: set[str], tags: set[str]) -> str | None:
    """Why the tag `v<version>` may not be released now, or None."""
    alpha, release = ALPHA.match(version), RELEASE.match(version)
    if not alpha and not release:
        return (
            f"{version} is not a release: candidates, nightlies and development builds are never tagged, and 1.0"
            " waits for the owner"
        )
    if alpha:
        n = int(alpha.group(1))
        if n < FIRST_ALPHA:
            return f"{version}: the first alpha release of this scheme is 0.0.{FIRST_ALPHA}, which closes M2 and M3"
        if n > LAST_ALPHA:
            return f"{version}: M{ALPHA_END} closes the alpha as 0.1.0; there is no 0.0.{n}"
    else:
        minor, patch = int(release.group(1)), int(release.group(2))
        if patch:
            if f"release/0.{minor}" not in branches:
                return f"v{version} is not on release/0.{minor}: a fix release is tagged on its release branch"
            if f"v0.{minor}.{patch - 1}" not in tags:
                return f"{version} follows v0.{minor}.{patch - 1}, which is not tagged"
    if (alpha or not patch) and not TRUNK & branches:
        return f"v{version} is not on main: a release that is not a fix is a commit of the trunk"
    if not is_milestones(milestones):
        return "the milestones read from GitHub are not a list of milestones"
    return milestones_problem(version, own_milestones(version, milestones), milestones, notes)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("version")
    parser.add_argument("--notes", type=Path, required=True)
    parser.add_argument("--branches", type=Path, required=True)
    parser.add_argument("--tags", type=Path, required=True)
    args = parser.parse_args()
    try:
        milestones = json.load(sys.stdin)
        branches = set(args.branches.read_text().split())
        tags = set(args.tags.read_text().split())
    except (OSError, ValueError) as error:
        print(f"::error::could not read the milestones, the branches or the tags: {error}")
        return 1
    notes = args.notes.read_text() if args.notes.is_file() else None
    reason = problem(args.version, milestones, notes, branches, tags)
    if reason:
        print(f"::error::{reason}")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
