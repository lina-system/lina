"""Fails a release tag that docs/development/versioning.md does not allow.

Usage: milestone_closed.py <version> --notes <file> --branches <file> --tags <file> --issues <file>
           --declared <file> < milestones.json
       milestone_closed.py --epics-of <notes file>

milestones.json is the GitHub milestones API (state=all), --notes the release notes `docs/releases/<version>.md` of the
tagged commit (it may be missing; the notes of earlier alphas are read from its folder), --branches the branches that
contain the tagged commit and --tags the repository's tags, one per line, --issues the GitHub issues API record of
each epic the notes name, as one JSON list, and --declared `.github/release-milestones.json`: for each version the titles
of all its milestones, in order. --epics-of prints the epic numbers the notes name, for the workflow to read.

A version's milestones are either one titled exactly with it (`0.1.1`) or topics numbered from 01 without a gap, titled
`NN. <Topic> (<version>)`. A milestone of any other title (`Upkeep (rolling)`, `<Topic> (later)`) is no version's.

- `0.1.0-alpha.N` (N >= 1) is tagged on the trunk after `v0.1.0-alpha.(N-1)`. Its notes' `## Epics` table names at least
  one epic issue of a milestone of `0.1.0`, each closed, with a `Done: <evidence>` row, and named by no earlier alpha's
  notes.
- `0.M.P` closes every milestone declared for it: each exists, is closed and has no open issue, and the notes'
  `## Milestones` table has a `Done: <evidence>` row for each, in the declared order. A milestone on GitHub that carries
  the version but is not declared fails it. Any other milestone the table names is another version's, and closed too.
  `0.M.0` is tagged on the trunk (`main`, named `dev` before the switch); a fix release `0.M.P` (P > 0) on
  `release/0.M` after `v0.M.(P-1)`.
- Every line of the `## Epics` or `## Milestones` table after its header is a row of two cells.
- A build that is not a release (`.dev`, `.nightly`, `-dev`, `-nightly`, `-rc.K`), the old `0.0.1-alpha` forms and
  `1.0` or later are never tagged.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

ALPHA = re.compile(r"^0\.1\.0-alpha\.([1-9][0-9]*)$")
RELEASE = re.compile(r"^0\.([1-9][0-9]*)\.(0|[1-9][0-9]*)$")
# The trunk is main. Until the rename it was named dev, and a commit tagged across the rename may name either.
TRUNK = {"main", "dev"}
# The version a milestone's title carries: all of it (`0.2.0`) or its last words (`01. Icarus | Sessions (0.1.0)`).
CARRIED = re.compile(r"^(?:(?P<whole>0\.[0-9]+\.[0-9]+)|.*\((?P<suffix>0\.[0-9]+\.[0-9]+)\))$")
TOPIC = re.compile(r"^(?P<place>[0-9]{2})\. \S.* \((?P<version>0\.[0-9]+\.[0-9]+)\)$")
# A row names a milestone by its whole first cell, an epic by the issue number it starts with (`#2059 World`). A `|`
# inside a cell is written `\|`.
EPIC_CELL = re.compile(r"^#([1-9][0-9]*)\b")
CELL = r"(?:[^|\\]|\\.)*?"
ROW = re.compile(rf"^\|\s*(?P<what>{CELL})\s*\|\s*(?P<state>{CELL})\s*\|\s*$")
BORDER = re.compile(r"(?<!\\)\|")
SEPARATOR = re.compile(r"^[\s:|-]+$")
DONE = re.compile(r"Done:\s*\S.*")


def table_lines(notes: str | None, heading: str) -> list[str]:
    """The table lines under the notes' `## <heading>`, without the header and its separator."""
    lines, inside = [], False
    for line in (notes or "").splitlines():
        if line.startswith("## "):
            inside = line.strip() == f"## {heading}"
        elif inside and BORDER.search(line):
            lines.append(line)
    return lines[2:] if len(lines) > 1 and SEPARATOR.match(lines[1]) else lines


def table(notes: str | None, heading: str) -> dict[str, str]:
    """The rows of the notes' table under `## <heading>`: first cell to second."""
    rows: dict[str, str] = {}
    for found in filter(None, map(ROW.match, table_lines(notes, heading))):
        what = found["what"].replace(r"\|", "|")
        # A name given twice has no one state, so a later Done row cannot hide an earlier open one.
        rows[what] = "" if what in rows else found["state"]
    return rows


def table_problem(notes: str | None, heading: str) -> str | None:
    """The first line `table` cannot read, which could hide a repeated or open row, or None."""
    line = next((line for line in table_lines(notes, heading) if not ROW.match(line)), None)
    return line and f"the release notes' {heading} table has the line {line!r}, which is not a row of two cells"


def epics(notes: str | None) -> dict[int, str]:
    """The epics the notes' `## Epics` table names, by issue number, each with its state."""
    found: dict[int, str] = {}
    for what, state in table(notes, "Epics").items():
        if m := EPIC_CELL.match(what):
            number = int(m.group(1))
            found[number] = "" if number in found else state
    return found


def is_milestones(milestones: object) -> bool:
    return isinstance(milestones, list) and all(
        isinstance(m, dict)
        and isinstance(m.get("title"), str)
        and isinstance(m.get("open_issues"), int)
        and m.get("state") in ("open", "closed")
        for m in milestones
    )


def is_declaration(declared: object) -> bool:
    return isinstance(declared, dict) and all(
        isinstance(titles, list) and all(isinstance(title, str) for title in titles) for titles in declared.values()
    )


def carried_version(title: str) -> str | None:
    found = CARRIED.match(title)
    return found and (found["whole"] or found["suffix"])


def declaration_problem(version: str, declared: dict[str, list[str]]) -> str | None:
    """Why the titles declared for `version` are not its one milestone or its topics numbered from 01, or None."""
    titles = declared.get(version)
    if not titles:
        return f".github/release-milestones.json declares no milestones for {version}"
    if titles == [version]:
        return None
    for place, title in enumerate(titles, 1):
        topic = TOPIC.match(title)
        if not topic or topic["version"] != version:
            return f"{version} declares {title!r}, which is not a numbered topic of {version}"
        if int(topic["place"]) != place:
            return f"{version} declares {title!r} in place {place}: a topic is left out, repeated or out of order"
    return None


def milestone_problem(version: str, title: str, milestones: list[dict]) -> str | None:
    named = [m for m in milestones if m["title"] == title]
    if len(named) != 1:
        return f"{version} closes milestone {title!r}, but {len(named)} milestones are titled {title!r}"
    if named[0]["open_issues"]:
        return f"{version} closes milestone {title!r}, which still has {named[0]['open_issues']} open issues"
    if named[0]["state"] != "closed":
        return f"{version} closes milestone {title!r}, which is not closed"
    return None


def release_problem(
    version: str, milestones: object, notes: str | None, declared: dict[str, list[str]]
) -> str | None:
    if not is_milestones(milestones):
        return "the milestones read from GitHub are not a list of milestones"
    if reason := declaration_problem(version, declared):
        return reason
    titles = declared[version]
    for title in (m["title"] for m in milestones):
        if title in titles or carried_version(title) != version:
            continue
        # The milestone titled with the version may stay on GitHub, closed, after topics replaced it.
        if title != version:
            return f"milestone {title!r} carries {version} but is not declared in .github/release-milestones.json"
        if reason := milestone_problem(version, title, milestones):
            return reason
    for title in titles:
        if reason := milestone_problem(version, title, milestones):
            return reason
    if reason := table_problem(notes, "Milestones"):
        return reason
    rows = table(notes, "Milestones")
    for title in titles:
        if not DONE.fullmatch(rows.get(title, "")):
            return f"the release notes' Milestones table has no row for {title} whose state is 'Done: <evidence>'"
    if [title for title in rows if title in titles] != titles:
        return f"the release notes' Milestones table names the milestones of {version} not in the declared order"
    for title in rows:
        if title in titles:
            continue
        if not carried_version(title):
            return f"the release notes' Milestones table names {title!r}, which is no version's milestone"
        if reason := milestone_problem(version, title, milestones):
            return reason
    return None


def alpha_problem(
    version: str, notes: str | None, issues: object, earlier: list[str], declared: dict[str, list[str]]
) -> str | None:
    if reason := table_problem(notes, "Epics"):
        return reason
    named = epics(notes)
    if not named:
        return f"{version}: the release notes' Epics table names no epic; an alpha follows a closed epic of 0.1.0"
    if not isinstance(issues, list) or not all(isinstance(i, dict) and isinstance(i.get("number"), int) for i in issues):
        return "the epics read from GitHub are not a list of issues"
    if "0.1.0" in declared and (reason := declaration_problem("0.1.0", declared)):
        return reason
    # The alphas before the topics shipped epics of the milestone titled 0.1.0, which keeps them.
    homes = {"0.1.0", *declared.get("0.1.0", [])}
    found = {i["number"]: i for i in issues}
    shipped = {number for text in earlier for number in epics(text)}
    for number, state in sorted(named.items()):
        issue = found.get(number)
        if not DONE.fullmatch(state):
            return f"{version}: the Epics row for #{number} is not 'Done: <evidence>'"
        if issue is None or "pull_request" in issue:
            return f"{version} names #{number}, which is not an issue"
        if (issue.get("milestone") or {}).get("title") not in homes:
            return f"{version} names #{number}, which is not an epic of milestone 0.1.0 or of a topic declared for it"
        if issue.get("state") != "closed":
            return f"{version} names #{number}, which is not closed"
        if number in shipped:
            return f"{version} names #{number}, which an earlier alpha already shipped"
    return None


def problem(
    version: str,
    milestones: object,
    notes: str | None,
    branches: set[str],
    tags: set[str],
    issues: object = (),
    earlier: list[str] = (),
    declared: object = None,
) -> str | None:
    """Why the tag `v<version>` may not be released now, or None.

    `earlier` holds the notes of the alphas before it, `declared` the titles of each version's milestones.
    """
    alpha, release = ALPHA.match(version), RELEASE.match(version)
    if not alpha and not release:
        return (
            f"{version} is not a release: development builds, nightlies, candidates and the 0.0.1-alpha forms are never"
            " tagged, and 1.0 waits for the owner"
        )
    if alpha:
        n = int(alpha.group(1))
        if n > 1 and f"v0.1.0-alpha.{n - 1}" not in tags:
            return f"{version} follows v0.1.0-alpha.{n - 1}, which is not tagged"
    else:
        minor, patch = int(release.group(1)), int(release.group(2))
        if patch:
            if f"release/0.{minor}" not in branches:
                return f"v{version} is not on release/0.{minor}: a fix release is tagged on its release branch"
            if f"v0.{minor}.{patch - 1}" not in tags:
                return f"{version} follows v0.{minor}.{patch - 1}, which is not tagged"
    if (alpha or not patch) and not TRUNK & branches:
        return f"v{version} is not on main: a release that is not a fix is a commit of the trunk"
    declared = {} if declared is None else declared
    if not is_declaration(declared):
        return "the declared milestones are not lists of titles by version"
    if alpha:
        return alpha_problem(version, notes, issues, list(earlier), declared)
    return release_problem(version, milestones, notes, declared)


def earlier_alphas(version: str, folder: Path) -> list[str]:
    """The notes of the alphas before `version` in the release notes folder."""
    alpha = ALPHA.match(version)
    if not alpha:
        return []
    return [
        path.read_text()
        for n in range(1, int(alpha.group(1)))
        if (path := folder / f"0.1.0-alpha.{n}.md").is_file()
    ]


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("version", nargs="?")
    parser.add_argument("--epics-of", type=Path)
    parser.add_argument("--notes", type=Path)
    parser.add_argument("--branches", type=Path)
    parser.add_argument("--tags", type=Path)
    parser.add_argument("--issues", type=Path)
    parser.add_argument("--declared", type=Path)
    args = parser.parse_args()
    if args.epics_of:
        notes = args.epics_of.read_text() if args.epics_of.is_file() else None
        print("\n".join(str(number) for number in sorted(epics(notes))))
        return 0
    if not (args.version and args.notes and args.branches and args.tags and args.issues and args.declared):
        parser.error("a check needs <version>, --notes, --branches, --tags, --issues and --declared")
    try:
        milestones = json.load(sys.stdin)
        branches = set(args.branches.read_text().split())
        tags = set(args.tags.read_text().split())
        issues = json.loads(args.issues.read_text())
        declared = json.loads(args.declared.read_text())
    except (OSError, ValueError) as error:
        print(f"::error::could not read the milestones, their declaration, the branches, the tags or the epics: {error}")
        return 1
    notes = args.notes.read_text() if args.notes.is_file() else None
    earlier = earlier_alphas(args.version, args.notes.parent)
    reason = problem(args.version, milestones, notes, branches, tags, issues, earlier, declared)
    if reason:
        print(f"::error::{reason}")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
