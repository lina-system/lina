"""Fails a release tag while the trunk's nightly CI is red or the tagged commit has no full CI run that passed.

Usage: ci_passed.py --tag-runs <file> --nightly-runs <file>

--tag-runs holds the `workflow_runs` of ci.yml for the tagged commit, --nightly-runs those of ci.yml's nightly
(`schedule`) runs on the trunk (the default branch, `dev` or `main`), newest first. Only a nightly or manual run carries the macOS checks a push to dev and the merge
queue may skip (docs/development/ci.md#nightly-run).
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path

FULL_EVENTS = ("schedule", "workflow_dispatch")


def _runs(runs: object) -> list[dict] | None:
    return runs if isinstance(runs, list) and all(isinstance(run, dict) for run in runs) else None


def problem(tag_runs: object, nightly_runs: object) -> str | None:
    tag, nightly = _runs(tag_runs), _runs(nightly_runs)
    if tag is None or nightly is None:
        return "the CI runs read from GitHub are not a list of runs"
    finished = [run for run in nightly if run.get("status") == "completed" and run.get("conclusion") != "cancelled"]
    if not finished:
        return "no nightly CI run has finished on the trunk yet: tag a release after one passes"
    if finished[0].get("conclusion") != "success":
        return f"the trunk's last nightly CI run is red ({finished[0].get('html_url')}): fix it before tagging a release"
    full = [run for run in tag if run.get("event") in FULL_EVENTS]
    if any(run.get("conclusion") == "success" for run in full):
        return None
    if any(run.get("status") != "completed" for run in full):
        return "the full CI run of this commit is still going: re-run this release once it passes"
    return ("no nightly or manual CI run passed on this commit (the macOS checks run only there): start one with "
            "`gh workflow run ci.yml --ref <tag>` and re-run this release once it passes")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--tag-runs", type=Path, required=True)
    parser.add_argument("--nightly-runs", type=Path, required=True)
    args = parser.parse_args()
    try:
        reason = problem(json.loads(args.tag_runs.read_text()), json.loads(args.nightly_runs.read_text()))
    except (OSError, ValueError) as error:
        reason = f"could not read the CI runs: {error}"
    if reason:
        print(f"::error::{reason}")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
