"""Retry failed jobs once. Pushes to main always leave recovery to maintainers.

The trunk is the repository's default branch, read from the event (main when the event names none).
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
import time
from pathlib import Path

from scripts.ci.auto_revert import MOVED, Merge, Run, blocker, reproduction
from scripts.ci.nightly_issue import Api, _gh, _paged, nightly_failure, record_failure, report


def failures(api: Api, path: str, attempt: int) -> set[str]:
    jobs = _paged(api, f"{path}/attempts/{attempt}/jobs", "jobs")
    return {job["name"] for job in jobs if job["conclusion"] in ("failure", "timed_out")}


def retry_once(api: Api, repo: str, run: Run) -> str | None:
    path = f"repos/{repo}/actions/runs/{run['id']}"
    failed = failures(api, path, 1)
    if not failed:
        return "No failed jobs to reproduce."
    current = api(path)
    if current["run_attempt"] != 1 or current["conclusion"] != "failure":
        return "Another retry already started."
    api(f"{path}/rerun-failed-jobs", method="POST")
    # A rerun requested with the workflow token need not emit another workflow_run.
    deadline = time.monotonic() + 90 * 60
    while time.monotonic() < deadline:
        time.sleep(30)
        retry = api(path)
        if retry["head_sha"] != run["head_sha"] or retry["run_attempt"] > 2:
            return "Could not isolate the retry on the failed commit."
        if retry["run_attempt"] == 2 and retry["status"] == "completed":
            return reproduction(retry, failed, failures(api, path, 2))
    return "The retry did not finish within 90 minutes."


def git(*args: str) -> str:
    return subprocess.run(["git", *args], check=True, capture_output=True, timeout=60).stdout.decode(
        "utf-8", errors="surrogateescape")


def trunk_of(event: dict) -> str:
    return (event.get("repository") or {}).get("default_branch") or "main"


def candidate(api: Api, repo: str, run: Run) -> Merge:
    tip = git("rev-parse", "HEAD").strip()
    parents = tuple(git("show", "-s", "--format=%P", "HEAD").split())
    paths = ()
    if len(parents) == 2:
        # Include both sides of every rename, without API file limits or path quoting.
        paths = tuple(filter(None, git("diff", "--no-renames", "--name-only", "-z", "HEAD^1", "HEAD").split("\0")))
    pulls = _paged(api, f"repos/{repo}/commits/{tip}/pulls")
    merged = tuple(pr["number"] for pr in pulls if pr["merged_at"] and pr["base"]["ref"] == run["head_branch"]
                   and pr["merge_commit_sha"] == run["head_sha"])
    return Merge(tip, parents, merged, paths)


def main_push(run: Run) -> bool:
    return run["event"] == "push" and run["head_branch"] == "main"


def investigate(api: Api, repo: str, run: Run) -> str:
    if main_push(run):
        # The gate needs a verdict for this run even if another merge has landed.
        result = retry_once(api, repo, run) or f"The same jobs failed on [attempt 2]({run['html_url']}/attempts/2)."
        return f"{result} If main is still red, recover manually."
    merge = candidate(api, repo, run)
    trunk = run["head_branch"]
    path = f"repos/{repo}/actions/workflows/ci.yml/runs?branch={trunk}&event={run['event']}&per_page=100"
    history = api(path)["workflow_runs"]
    if reason := blocker(run, history, merge):
        return reason
    if reason := retry_once(api, repo, run):
        return reason
    if api(f"repos/{repo}/git/ref/heads/{trunk}")["object"]["sha"] != merge.tip:
        return MOVED
    with Path(os.environ["GITHUB_OUTPUT"]).open("a") as output:
        print(f"pull={merge.pulls[0]}", file=output)
    return f"Reproduced on [attempt 2]({run['html_url']}/attempts/2). Preparing a revert of #{merge.pulls[0]}."


def track(api: Api, repo: str, run: Run) -> int:
    if run["event"] == "schedule":
        _, number = nightly_failure(api, repo, run)
    else:
        trunk = run["head_branch"]
        name = f"{run['name']}: {trunk} push failed at {run['head_sha'][:12]}"
        _, number = record_failure(api, repo, name,
                                   f"[Failed run]({run['html_url']}/attempts/1) on `{run['head_sha']}`.",
                                   "Check the failed jobs before merging more changes.", f"{run['name']} passes on {trunk}.")
    return number


def publish(api: Api, repo: str, run: Run) -> None:
    if main_push(run):
        return
    issue, pull = int(os.environ["ISSUE"]), int(os.environ["PULL"])
    sha, trunk = run["head_sha"], run["head_branch"]
    branch = f"revert/{trunk}-{sha}"
    root = f"repos/{repo}"
    if git("rev-parse", "HEAD").strip() != sha or api(f"{root}/git/ref/heads/{trunk}")["object"]["sha"] != sha:
        api(f"{root}/issues/{issue}/comments", method="POST", body={"body": MOVED})
        return
    # At the exact merge tip the complete inverse is its first parent's tree.
    # Create a new ref only. A second run cannot overwrite an existing candidate.
    tree = git("rev-parse", "HEAD^1^{tree}").strip()
    subject = f"Revert #{pull} after repeated CI failure on {trunk}"
    commit = api(f"{root}/git/commits", method="POST", body={
        "parents": [sha], "tree": tree,
        "author": {"name": "lina-system[bot]", "email": "370864333+lina-system[bot]@users.noreply.github.com"},
        "message": f"{subject}\n\nThis reverts {sha}.\n\n"
                   "Co-authored-by: thisisjun786 <259586770+thisisjun786@users.noreply.github.com>",
    })
    api(f"{root}/git/refs", method="POST", body={"ref": f"refs/heads/{branch}", "sha": commit["sha"]})
    url = run["html_url"]
    body = (f"## Summary\nUndo #{pull} at `{sha}`.\n\nCloses #{issue}\n\n"
            "## Done when\n- [ ] Normal PR checks pass and a maintainer verifies the repair before enqueueing.\n\n"
            f"## Verification\n[Failed run]({url}/attempts/1) and [reproduction]({url}/attempts/2) "
            "failed the same jobs. The revert restores the first parent's tree.")
    pr = api(f"{root}/pulls", method="POST",
             body={"base": trunk, "head": branch, "title": subject, "body": body, "draft": True})
    if pr["base"]["sha"] != sha or pr["head"]["sha"] != commit["sha"]:
        api(f"{root}/pulls/{pr['number']}", method="PATCH", body={"state": "closed"})
        api(f"{root}/issues/{issue}/comments", method="POST", body={"body": MOVED})
        return
    api(f"{root}/issues/{pr['number']}/labels", method="POST", body={"labels": [f"{trunk}-red-fix"]})


def main() -> None:
    repo = os.environ["GITHUB_REPOSITORY"]
    event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())
    run = event["workflow_run"]
    if run["head_branch"] != trunk_of(event) or run["event"] not in ("push", "schedule"):
        return
    if run["path"] != ".github/workflows/ci.yml" and not (main_push(run) and run["path"] == ".github/workflows/quick.yml"):
        return
    if run["run_attempt"] != 1 or run["conclusion"] != "failure":
        return
    if sys.argv[1] == "investigate":
        issue = track(_gh, repo, run)
        with Path(os.environ["GITHUB_OUTPUT"]).open("a") as output:
            print(f"issue={issue}", file=output)
        reason = investigate(_gh, repo, run)
        _gh(f"repos/{repo}/issues/{issue}/comments", method="POST", body={"body": reason})
        if run["event"] == "schedule" and _gh(f"repos/{repo}/actions/runs/{run['id']}")["conclusion"] == "success":
            report(_gh, repo, run["id"])
    elif sys.argv[1] == "publish":
        publish(_gh, repo, run)


if __name__ == "__main__":
    main()
