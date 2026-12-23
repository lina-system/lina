"""Cancel the workflow runs of a merge group the queue deleted.

Usage: cancel_dequeued.py <deleted branch>   (GH_TOKEN, REPO, GITHUB_RUN_ID; the Cancel dequeued runs workflow runs it)

When an entry fails, the queue removes it and deletes the branches of the groups behind it, but the runs already
started on those branches go on to the end on a tree nobody will merge (lina#2003: 30 such runs, about 600 runner
minutes, in 2.7 days). Deleting the branch is the earliest signal a workflow can start on.

An entry that is queued again on the same base gets a branch of the same name. The workflow can wait minutes for its
runner, so it leaves every run alone that is not older than its own run. GitHub creates that run a few seconds after the
deletion; a new group that starts within those seconds is still cancelled.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
from collections.abc import Callable

Api = Callable[..., object]

QUEUE_PREFIX = "gh-readonly-queue/"
ACTIVE = frozenset({"queued", "in_progress", "pending", "requested", "waiting"})


def active_runs(runs: list[dict], branch: str, deleted_at: str) -> list[dict]:
    # The API gives both times in UTC as 2026-12-23T22:25:43Z, so they compare as text.
    return [run for run in runs
            if run.get("head_branch") == branch and run.get("event") == "merge_group" and run.get("status") in ACTIVE
            and run["created_at"] < deleted_at]


def cancel(api: Api, repo: str, branch: str, own_run: str) -> list[int]:
    if not branch.startswith(QUEUE_PREFIX):
        return []
    deleted_at = api(f"repos/{repo}/actions/runs/{own_run}")["created_at"]
    runs: list[dict] = []
    page = 1
    while True:
        batch = api(f"repos/{repo}/actions/runs?event=merge_group&branch={branch}&per_page=100&page={page}")["workflow_runs"]
        runs += batch
        if len(batch) < 100:
            break
        page += 1
    cancelled = []
    for run in active_runs(runs, branch, deleted_at):
        try:
            api(f"repos/{repo}/actions/runs/{run['id']}/cancel", method="POST")
        except subprocess.CalledProcessError as error:
            # A run that finished between the list and the cancel answers 409.
            if "409" not in (error.stderr or ""):
                raise
            continue
        cancelled.append(run["id"])
    return cancelled


def _gh(path: str, method: str = "GET") -> object:
    out = subprocess.run(["gh", "api", "--method", method, path], check=True, capture_output=True, text=True,
                         timeout=60).stdout
    return json.loads(out) if out.strip() else None


def main() -> int:
    branch = sys.argv[1]
    cancelled = cancel(_gh, os.environ["REPO"], branch, os.environ["GITHUB_RUN_ID"])
    print(f"cancelled {len(cancelled)} run(s) of {branch}: {cancelled}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
