"""Check a stable release on main. Only 0.0.1 depends on a milestone.

The tag being checked may already appear in the list of tags. Historical alpha
tags do not belong to the new stable sequence.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

FIRST = (0, 0, 1)
NUMBER = r"(?:0|[1-9][0-9]*)"
RELEASE = re.compile(rf"({NUMBER})\.({NUMBER})\.({NUMBER})")


def version_tuple(text: str) -> tuple[int, int, int] | None:
    match = RELEASE.fullmatch(text)
    if not match:
        return None
    return int(match[1]), int(match[2]), int(match[3])


def order_problem(version: tuple[int, int, int], tags: set[str]) -> str | None:
    previous = max(
        (v for tag in tags if tag.startswith("v") and (v := version_tuple(tag[1:])) and v != version),
        default=None,
    )
    if previous is None:
        return None if version == FIRST else "the first stable release must be v0.0.1"
    major, minor, patch = previous
    if version not in {(major, minor, patch + 1), (major, minor + 1, 0), (major + 1, 0, 0)}:
        return f"choose the next fix, feature or major release after v{major}.{minor}.{patch}"
    return None


def first_release_problem(milestones: object, declared: object) -> str | None:
    if not isinstance(declared, dict) or declared != {"first_release": "First release"}:
        return "declare only First release in .github/release-milestones.json"
    if not isinstance(milestones, list):
        return "expected a list of GitHub milestones"
    matches = []
    for item in milestones:
        if (not isinstance(item, dict) or not isinstance(item.get("title"), str)
                or item.get("state") not in ("closed", "open")
                or type(item.get("open_issues")) is not int or item["open_issues"] < 0):
            return "invalid GitHub milestone"
        if item["title"] == declared["first_release"]:
            matches.append(item)
    if len(matches) != 1:
        return f"expected exactly one milestone named First release, found {len(matches)}"
    match = matches[0]
    if match.get("state") != "closed":
        return "First release is not closed"
    if match["open_issues"] != 0:
        return "First release must report zero open issues"
    return None


def problem(version: str, notes: str, branches: set[str], tags: set[str],
            milestones: object, declared: object) -> str | None:
    number = version_tuple(version)
    if not number or number < FIRST:
        return f"{version} is not a stable release"
    if "main" not in branches:
        return f"v{version} is not on main"
    if reason := order_problem(number, tags):
        return reason
    evidence = [line for line in notes.splitlines() if line.startswith("Done:")]
    if len(evidence) != 1 or not evidence[0].removeprefix("Done:").strip():
        return "include one 'Done: <evidence>' line in the release notes"
    return first_release_problem(milestones, declared) if number == FIRST else None


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("version")
    for name in ("notes", "branches", "tags", "declared"):
        parser.add_argument(f"--{name}", required=True, type=Path)
    args = parser.parse_args()
    try:
        first = args.version == "0.0.1"
        reason = problem(
            args.version, args.notes.read_text(), set(args.branches.read_text().split()),
            set(args.tags.read_text().split()), json.load(sys.stdin) if first else None,
            json.loads(args.declared.read_text()) if first else None,
        )
    except (OSError, ValueError) as error:
        print(f"::error::could not read release inputs: {error}")
        return 1
    if reason:
        print(f"::error::{reason}")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
