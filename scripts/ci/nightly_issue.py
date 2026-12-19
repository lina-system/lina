"""Keep one issue open per workflow while its nightly run on dev is red.

Usage: nightly_issue.py <run id>   (GH_TOKEN, REPO; the Nightly CI report workflow runs it after each nightly run)

A failed nightly run of a workflow (CI, Release) opens that workflow's issue (title()), or comments on it when it is
open, naming the failed jobs. A passed nightly run of the same workflow closes it; another workflow's run leaves it. The
nightly runs carry the macOS checks a push to dev and a pull request skip (docs/development/ci.md).
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
from collections.abc import Callable

Api = Callable[..., object]

def title(workflow: str) -> str:
    return f"CI: the nightly {workflow} run on dev is red"
UPKEEP_MILESTONE = "Upkeep (rolling)"


def _paged(api: Api, path: str, key: str | None = None) -> list[dict]:
    items: list[dict] = []
    page = 1
    while True:
        answer = api(f"{path}{'&' if '?' in path else '?'}per_page=100&page={page}")
        batch = answer[key] if key else answer
        items += batch
        if len(batch) < 100:
            return items
        page += 1


def _open_issue(api: Api, repo: str, name: str) -> dict | None:
    for issue in _paged(api, f"repos/{repo}/issues?state=open&labels=ci&sort=created"):
        if issue["title"] == name and "pull_request" not in issue:
            return issue
    return None


def report(api: Api, repo: str, run_id: int) -> str:
    run = api(f"repos/{repo}/actions/runs/{run_id}")
    if run["event"] != "schedule":
        return "not a nightly run"
    if run["conclusion"] == "success":
        issue = _open_issue(api, repo, title(run["name"]))
        if issue is None:
            return "green, no issue open"
        link = f"[run {run_id}]({run['html_url']}) at `{run['head_sha'][:7]}`"
        api(f"repos/{repo}/issues/{issue['number']}/comments", method="POST", body={"body": f"Green again: {link}."})
        api(f"repos/{repo}/issues/{issue['number']}", method="PATCH", body={"state": "closed", "state_reason": "completed"})
        return f"closed #{issue['number']}"
    action, number = nightly_failure(api, repo, run)
    return f"{action} #{number}"


def nightly_failure(api: Api, repo: str, run: dict) -> tuple[str, int]:
    run_id = run["id"]
    name = title(run["name"])
    link = f"[run {run_id}]({run['html_url']}) at `{run['head_sha'][:7]}`"
    jobs = _paged(api, f"repos/{repo}/actions/runs/{run_id}/attempts/{run['run_attempt']}/jobs", "jobs")
    failed = sorted(job["name"] for job in jobs if job.get("conclusion") in ("failure", "timed_out", "cancelled"))
    text = f"{link} ended `{run['conclusion']}`. Failed: " + (", ".join(f"`{name}`" for name in failed) or "none named")
    return record_failure(api, repo, name, text,
                          "A release tag waits until a nightly run passes (docs/development/ci.md). "
                          "This issue closes itself on the next green nightly run.",
                          "A nightly run on dev passes.")


def record_failure(api: Api, repo: str, name: str, text: str, summary: str, done: str) -> tuple[str, int]:
    issue = _open_issue(api, repo, name)
    if issue is not None:
        api(f"repos/{repo}/issues/{issue['number']}/comments", method="POST", body={"body": text})
        return "commented on", issue["number"]
    body = {"title": name, "labels": ["maintenance", "ci", "priority/1"],
            "body": (f"## Summary\n{text}\n\n{summary}\n\n"
                     f"## Done when\n- [ ] {done}\n\n## Context\nDepends on: none.\n\nSize: S")}
    for milestone in _paged(api, f"repos/{repo}/milestones?state=open"):
        if milestone["title"] == UPKEEP_MILESTONE:
            body["milestone"] = milestone["number"]
    opened = api(f"repos/{repo}/issues", method="POST", body=body)
    return "opened", opened["number"]


def _gh(path: str, method: str = "GET", body: dict | None = None) -> object:
    command = ["gh", "api", "--method", method, path] + (["--input", "-"] if body is not None else [])
    out = subprocess.run(command, input=json.dumps(body) if body is not None else None, check=True,
                         capture_output=True, text=True, timeout=60).stdout
    return json.loads(out) if out.strip() else None


def main() -> int:
    print(report(_gh, os.environ["REPO"], int(sys.argv[1])))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
