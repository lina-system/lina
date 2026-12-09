"""Fails a release `0.0.1-alpha.N` while milestone MN is missing or has open issues (docs/versioning.md).

Usage: milestone_closed.py <version> < milestones.json   (the GitHub milestones API, state=all)
Any other version (`0.0.1-alpha.N.K`, a `+dev` build) passes: only alpha.N closes a milestone.
"""

from __future__ import annotations

import json
import re
import sys

CLOSES = re.compile(r"^0\.0\.1-alpha\.([1-9][0-9]*)$")


def problem(version: str, milestones: list[dict]) -> str | None:
    """Why `version` may not be released now, or None."""
    found = CLOSES.match(version)
    if not found:
        return None
    prefix = f"M{found.group(1)} "
    named = [m for m in milestones if m["title"].startswith(prefix)]
    if len(named) != 1:
        return f"{version} closes milestone M{found.group(1)}, but {len(named)} milestones have a title starting {prefix!r}"
    if named[0]["open_issues"]:
        return f"{version} closes milestone {named[0]['title']!r}, which still has {named[0]['open_issues']} open issues"
    return None


def main() -> int:
    reason = problem(sys.argv[1], json.load(sys.stdin))
    if reason:
        print(f"::error::{reason}")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
