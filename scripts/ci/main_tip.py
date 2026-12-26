"""Start the checks the newest commit of the trunk lacks. Run with python3 -m scripts.ci.main_tip."""

from __future__ import annotations

import os
from datetime import datetime, timedelta, timezone

from scripts.ci.nightly_issue import Api, _gh

# GitHub creates the runs of a push within seconds. Leave a fresh merge alone.
SETTLE = timedelta(minutes=10)


def check(api: Api, repo: str, trunk: str, now: datetime) -> list[str]:
    commit = api(f"repos/{repo}/commits/{trunk}")
    tip = commit["sha"]
    if now - datetime.fromisoformat(commit["commit"]["committer"]["date"]) < SETTLE:
        return [f"{tip} is too new to judge."]
    lines = []
    for workflow in ("quick.yml", "ci.yml"):
        path = f"repos/{repo}/actions/workflows/{workflow}"
        found = api(f"{path}/runs?branch={trunk}&head_sha={tip}&per_page=100")["workflow_runs"]
        runs = [run for run in found if run["event"] in ("push", "workflow_dispatch")]
        if any(run["conclusion"] != "cancelled" for run in runs):
            action = "has a run"
        # Runs of one branch share a group. A write for an old commit would replace the newer one's waiting run.
        elif api(f"repos/{repo}/commits/{trunk}")["sha"] != tip:
            return [*lines, f"{trunk} moved past {tip}."]
        elif not runs:
            api(f"{path}/dispatches", method="POST", body={"ref": trunk})
            action = "had no run, started one"
        # Only a push run counts for `main green`, so repeat that one first.
        elif run := next((run for run in sorted(runs, key=lambda run: run["event"] != "push")
                          if run["run_attempt"] == 1), None):
            api(f"repos/{repo}/actions/runs/{run['id']}/rerun", method="POST")
            action = "was cancelled, repeated once"
        else:
            action = "was cancelled again, check it by hand"
        lines.append(f"{workflow} on {tip} {action}.")
    return lines


if __name__ == "__main__":
    print(*check(_gh, os.environ["GITHUB_REPOSITORY"], os.environ["GITHUB_REF_NAME"], datetime.now(timezone.utc)), sep="\n")
