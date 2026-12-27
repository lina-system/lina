"""Retry once, isolate the failed merge, then submit its inverse through normal PR checks.

The trunk is the repository's default branch, read from the event (main when the event names none).
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

from scripts.ci import revert_probe
from scripts.ci.auto_revert import MOVED, Merge, Run, blocker, reproduction
from scripts.ci.nightly_issue import Api, _gh, _paged, nightly_failure, record_failure, report
from scripts.ci.revert_search import Unproved, inverse, search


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


def candidate(api: Api, repo: str, run: Run, revision: str = "HEAD") -> Merge:
    tip = git("rev-parse", revision).strip()
    parents = tuple(git("show", "-s", "--format=%P", tip).split())
    paths = ()
    if len(parents) == 2:
        # Include both sides of every rename, without API file limits or path quoting.
        paths = tuple(filter(None, git("diff", "--no-renames", "--name-only", "-z", f"{tip}^1", tip).split("\0")))
    pulls = _paged(api, f"repos/{repo}/commits/{tip}/pulls")
    merged = tuple(pr["number"] for pr in pulls if pr["merged_at"] and pr["base"]["ref"] == run["head_branch"]
                   and pr["merge_commit_sha"] == tip and len(parents) == 2 and pr["head"]["sha"] == parents[1])
    return Merge(tip, parents, merged, paths)


def main_push(run: Run) -> bool:
    return run["event"] == "push" and run["head_branch"] == "main"


def output(**values: str | int) -> None:
    with Path(os.environ["GITHUB_OUTPUT"]).open("a") as stream:
        for name, value in values.items():
            print(f"{name}={value}", file=stream)


def investigate(api: Api, repo: str, run: Run) -> str:
    # Retry even when the tip moved. The gate still needs a verdict for the failed commit.
    if reason := retry_once(api, repo, run):
        return f"{reason} If the branch is still red, recover manually."
    if candidate(api, repo, run).tip != run["head_sha"]:
        return f"{MOVED} Recover manually."
    output(repeated="yes")
    return f"The same jobs failed on [attempt 2]({run['html_url']}/attempts/2). Checking each merge."


def last_green(api: Api, repo: str, run: Run) -> str:
    workflow = run["path"].rsplit("/", 1)[1]
    path = (f"repos/{repo}/actions/workflows/{workflow}/runs?branch={run['head_branch']}"
            f"&event=push&status=success&per_page=100")
    for page in range(1, 11):
        runs = api(f"{path}&page={page}")["workflow_runs"]
        earlier = [r for r in runs if r["event"] == "push" and r["head_branch"] == run["head_branch"]
                   and r["conclusion"] == "success" and r["run_number"] < run["run_number"]]
        if earlier:
            return max(earlier, key=lambda r: r["run_number"])["head_sha"]
        if len(runs) < 100:
            break
    raise Unproved("No earlier green push of this workflow.")


def repeated_job(api: Api, repo: str, run: Run) -> str:
    path = f"repos/{repo}/actions/runs/{run['id']}"
    branch, tip = run["head_branch"], run["head_sha"]
    if api(f"repos/{repo}/git/ref/heads/{branch}")["object"]["sha"] != tip:
        raise Unproved(MOVED)
    current = api(path)
    if (current["head_sha"] != tip or current["run_attempt"] != 2 or current["conclusion"] != "failure"
            or current["status"] != "completed" or current["path"] != run["path"]
            or current["head_branch"] != branch or current["event"] != run["event"]):
        raise Unproved("The retry changed before investigation.")
    failed = failures(api, path, 1)
    if failed != failures(api, path, 2):
        raise Unproved("The retry failed different jobs.")
    # The app aggregate reports the same failed partition a second time.
    if any(name.startswith("App tests (") for name in failed):
        failed.discard("App (build, test and capture)")
    if len(failed) != 1:
        raise Unproved("Expected a single failed job.")
    return failed.pop()


def identify(api: Api, repo: str, run: Run) -> str:
    branch, tip = run["head_branch"], run["head_sha"]
    job = repeated_job(api, repo, run)
    evidence = revert_probe.signature(api, repo, run["id"], 1, job)
    if not evidence or evidence != revert_probe.signature(api, repo, run["id"], 2, job):
        raise Unproved("Different failures across attempts.")
    culprit = search(last_green(api, repo, run), tip,
                     lambda shas: revert_probe.probe_all(api, repo, branch, shas, job), evidence)
    if repeated_job(api, repo, run) != job:
        raise Unproved("The failed job changed during investigation.")
    return culprit


def verify_repair(api: Api, repo: str, run: Run, sha: str) -> None:
    job = repeated_job(api, repo, run)
    if revert_probe.probe(api, repo, run["head_branch"], sha, job) != "":
        raise Unproved("The failing job still fails on the repair.")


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
    culprit = os.environ.get("CULPRIT")
    if not culprit:
        return
    issue = int(os.environ["ISSUE"])
    sha, trunk = run["head_sha"], run["head_branch"]
    branch = f"revert/{trunk}-{sha}"
    root = f"repos/{repo}"
    _, entries = inverse(sha, culprit)
    merge = candidate(api, repo, run, culprit)
    if reason := blocker({**run, "head_sha": culprit}, None, merge):
        raise Unproved(reason)
    pull, = merge.pulls
    if git("rev-parse", "HEAD").strip() != sha or api(f"{root}/git/ref/heads/{trunk}")["object"]["sha"] != sha:
        raise Unproved(MOVED)
    if culprit == sha:
        tree = git("rev-parse", "HEAD^1^{tree}").strip()
    else:
        tree = api(f"{root}/git/trees", method="POST", body={
            "base_tree": git("rev-parse", "HEAD^{tree}").strip(), "tree": entries,
        })["sha"]
    subject = f"Revert #{pull} after repeated CI failure on {trunk}"
    commit = api(f"{root}/git/commits", method="POST", body={
        "parents": [sha], "tree": tree,
        "message": f"{subject}\n\nThis reverts {culprit}.",
    })
    if api(f"{root}/git/ref/heads/{trunk}")["object"]["sha"] != sha:
        raise Unproved(MOVED)
    api(f"{root}/git/refs", method="POST", body={"ref": f"refs/heads/{branch}", "sha": commit["sha"]})
    url = run["html_url"]
    body = (f"## Summary\nUndo #{pull} (`{culprit}`) on `{sha}`.\n\nCloses #{issue}\n\n"
            "## Done when\n- [ ] Full PR checks and all required policy checks pass on the repair.\n\n"
            f"## Verification\n[Failed run]({url}/attempts/1) and [reproduction]({url}/attempts/2) "
            "failed the same jobs. The merge and its isolated PR reproduced the same failure.")
    pr = api(f"{root}/pulls", method="POST",
             body={"base": trunk, "head": branch, "title": subject, "body": body, "draft": True})
    if pr["base"]["sha"] != sha or pr["head"]["sha"] != commit["sha"] or not pr["draft"]:
        api(f"{root}/pulls/{pr['number']}", method="PATCH", body={"state": "closed"})
        raise Unproved(MOVED)
    api(f"{root}/issues/{pr['number']}/labels", method="POST", body={"labels": [f"{trunk}-red-fix"]})
    output(pull=int(pr["number"]), sha=commit["sha"])


def finish(api: Api, repo: str, run: Run) -> None:
    """Request normal auto-merge for this exact repair. Never override a protection."""
    pull, sha = int(os.environ["PULL"]), os.environ["SHA"]
    branch, tip = run["head_branch"], run["head_sha"]
    root = f"repos/{repo}"
    pr = api(f"{root}/pulls/{pull}")
    if (not re.fullmatch("[0-9a-f]{40}", sha) or pr["state"] != "open" or not pr["draft"]
            or pr["head"]["repo"]["full_name"] != repo or pr["base"]["repo"]["full_name"] != repo
            or pr["base"]["ref"] != branch or pr["base"]["sha"] != tip
            or pr["head"]["ref"] != f"revert/{branch}-{tip}" or pr["head"]["sha"] != sha
            or api(f"{root}/git/ref/heads/{branch}")["object"]["sha"] != tip):
        raise Unproved("Repair or base changed.")
    ready = api("graphql", method="POST", body={
        "query": """mutation($id:ID!) {
          markPullRequestReadyForReview(input:{pullRequestId:$id}) { pullRequest { id isDraft headRefOid } }
        }""", "variables": {"id": pr["node_id"]},
    })["data"]["markPullRequestReadyForReview"]["pullRequest"]
    if (ready != {"id": pr["node_id"], "isDraft": False, "headRefOid": sha}
            or api(f"{root}/git/ref/heads/{branch}")["object"]["sha"] != tip):
        raise Unproved("Cannot verify the ready repair.")
    result = api("graphql", method="POST", body={
        "query": """mutation($id:ID!, $sha:GitObjectID!) {
          enablePullRequestAutoMerge(input:{pullRequestId:$id,expectedHeadOid:$sha,mergeMethod:MERGE}) {
            pullRequest { id headRefOid autoMergeRequest { mergeMethod } }
          }
        }""", "variables": {"id": pr["node_id"], "sha": sha},
    })["data"]["enablePullRequestAutoMerge"]["pullRequest"]
    if result != {"id": pr["node_id"], "headRefOid": sha, "autoMergeRequest": {"mergeMethod": "MERGE"}}:
        raise Unproved("Could not enable protected auto-merge.")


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
        output(issue=issue)
        reason = investigate(_gh, repo, run)
        _gh(f"repos/{repo}/issues/{issue}/comments", method="POST", body={"body": reason})
        if run["event"] == "schedule" and _gh(f"repos/{repo}/actions/runs/{run['id']}")["conclusion"] == "success":
            report(_gh, repo, run["id"])
    elif sys.argv[1] == "search":
        issue = int(os.environ["ISSUE"])
        try:
            culprit = identify(_gh, repo, run)
        except Unproved as exc:
            reason = f"Investigate manually. {exc}"
        else:
            reason = f"The merge `{culprit}` and its isolated PR both reproduced the failure."
            output(culprit=culprit)
        _gh(f"repos/{repo}/issues/{issue}/comments", method="POST", body={"body": reason})
    elif sys.argv[1] == "publish":
        publish(_gh, repo, run)
    elif sys.argv[1] == "verify":
        verify_repair(_gh, repo, run, os.environ["SHA"])
    elif sys.argv[1] == "finish":
        finish(_gh, repo, run)


if __name__ == "__main__":
    main()
