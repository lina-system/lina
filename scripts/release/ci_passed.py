"""Fails a release tag while the trunk's last full CI run is red or the tagged commit has no full CI run that passed.

Usage: ci_passed.py --tag-runs <file> --trunk-runs <file> [<file> ...]

--tag-runs holds the `workflow_runs` of ci.yml for the tagged commit, --trunk-runs those of ci.yml on the trunk (the
default branch, `main`; `dev` before the switch), one file per event they were read by. A full run is a nightly (`schedule`) or manual
(`workflow_dispatch`) one: only it carries the macOS checks a push to the trunk and the merge queue may skip
(docs/development/ci.md#nightly-run). The trunk's newest finished full run decides, so a manual run can stand in for
the night, and a red one blocks until a newer full run passes.
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path

FULL_EVENTS = ("schedule", "workflow_dispatch")


def _runs(runs: object) -> list[dict] | None:
    return runs if isinstance(runs, list) and all(isinstance(run, dict) for run in runs) else None


def problem(tag_runs: object, *trunk_runs: object) -> str | None:
    tag, trunk = _runs(tag_runs), [_runs(runs) for runs in trunk_runs]
    if tag is None or None in trunk:
        return "the CI runs read from GitHub are not a list of runs"
    # Each event is read on its own, so the newest run across them is found by its creation time.
    finished = sorted(
        (run for runs in trunk for run in runs
         if run.get("event") in FULL_EVENTS and run.get("status") == "completed" and run.get("conclusion") != "cancelled"),
        key=lambda run: run.get("created_at") or "", reverse=True)
    if not finished:
        return ("no nightly or manual CI run has finished on the trunk yet: start one with "
                "`gh workflow run ci.yml --ref <trunk>` and tag a release after it passes")
    if finished[0].get("conclusion") != "success":
        return (f"the trunk's last nightly or manual CI run is red ({finished[0].get('html_url')}): fix it before "
                "tagging a release")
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
    parser.add_argument("--trunk-runs", type=Path, nargs="+", required=True)
    args = parser.parse_args()
    try:
        reason = problem(json.loads(args.tag_runs.read_text()),
                         *(json.loads(path.read_text()) for path in args.trunk_runs))
    except (OSError, ValueError) as error:
        reason = f"could not read the CI runs: {error}"
    if reason:
        print(f"::error::{reason}")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
