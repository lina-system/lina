"""Cancel the workflow runs of a merge group the queue deleted.

Usage: cancel_dequeued.py <deleted branch>   (GH_TOKEN, REPO; the Cancel dequeued runs workflow runs it)

When an entry fails, the queue removes it and deletes the branches of the groups behind it, but the runs already
started on those branches go on to the end on a tree nobody will merge (lina#2003: 30 such runs, about 600 runner
minutes, in 2.7 days). Deleting the branch is the earliest signal a workflow can start on.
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


def active_runs(runs: list[dict], branch: str) -> list[dict]:
    return [run for run in runs
            if run.get("head_branch") == branch and run.get("event") == "merge_group" and run.get("status") in ACTIVE]


def cancel(api: Api, repo: str, branch: str) -> list[int]:
    if not branch.startswith(QUEUE_PREFIX):
        return []
    runs: list[dict] = []
    page = 1
    while True:
        batch = api(f"repos/{repo}/actions/runs?event=merge_group&branch={branch}&per_page=100&page={page}")["workflow_runs"]
        runs += batch
        if len(batch) < 100:
            break
        page += 1
    cancelled = []
    for run in active_runs(runs, branch):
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
    cancelled = cancel(_gh, os.environ["REPO"], branch)
    print(f"cancelled {len(cancelled)} run(s) of {branch}: {cancelled}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
