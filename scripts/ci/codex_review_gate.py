"""Merge gates for a pull request: Automated review, Linked issue, trunk CI, and Manifesto freeze.

    python3 scripts/ci/codex_review_gate.py --repo owner/name [--trunk dev|main] (--pr 123 | --all) [--dry-run]
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import time
from collections import namedtuple
from datetime import datetime
from typing import Any

CODEX_BOT = "chatgpt-codex-connector[bot]"
REVIEW_CONTEXT = "Automated review"
LINKED_CONTEXT = "Linked issue"
BLOCKING = frozenset({0, 1})
MAINTAINERS = frozenset({"OWNER", "MEMBER", "COLLABORATOR"})
NO_ISSUE_LABEL = "no-issue"
TRUNK_CONTEXTS = ("dev green", "main green")
# The trunk's name before the switch to main. Its push runs keep that name after the rename.
FORMER_TRUNK = "dev"
CI_WORKFLOW = ".github/workflows/ci.yml"
RETRY_GRACE_SECONDS = 10 * 60
INVESTIGATED_CONTEXT = "Retry investigated"
QUICK_PR_CHECKS = {
    "Quick lint": "Lint",
    "Quick app types": "App (build, test and capture)",
}
FIX_LABELS = frozenset({"dev-red-fix", "main-red-fix"})
APPROVED_LABELS = frozenset({"dev-red-approved", "main-red-approved"})
FREEZE_CONTEXT = "Manifesto freeze"
FROZEN_PATHS = {
    f"{folder}{name}{suffix}": label
    for folder in ("docs/", "")
    for name, label in (("MANIFESTO", "manifesto-approved"), ("ARCHITECTURE", "architecture-approved"))
    for suffix in (".md", ".ko.md")
}
RED = frozenset({"failure", "cancelled", "timed_out", "action_required", "startup_failure"})
GATE_JOB = "Set merge gate statuses"
DESCRIPTION_LIMIT = 140  # GitHub rejects longer commit status descriptions
PULL_FILES_CAP = 3000  # GitHub REST pulls/<n>/files stops listing at 3,000 files
GH_TIMEOUT_S = 120
_READ_ATTEMPTS = 3
_READ_WAIT_S = 2
_GH_ERRORS = (subprocess.CalledProcessError, subprocess.TimeoutExpired)

_BADGE = re.compile(r"!\[P([0-3]) Badge\]")
_TITLE = re.compile(r"!\[P[0-3] Badge\][^\n]*?(?:</sub>)+\s*(.+?)\s*\*\*")
_STATE = re.compile(r"<!--\s*codex-review-state:v1\s*(\{.*?\})\s*-->", re.DOTALL)
_NO_MAJOR = re.compile(r"(?:\bno|n[’']t find any) major issues", re.IGNORECASE)
_DECLINED = re.compile(r"\s*declined:.*\w", re.IGNORECASE | re.DOTALL)
_BRANCH_ISSUE = re.compile(r"^[a-z]+/(\d+)-")
_HTTP_STATUS = re.compile(r"HTTP (\d{3})")

_CLOSING_QUERY = (
    "query($owner: String!, $name: String!, $number: Int!) { repository(owner: $owner, name: $name) {"
    " pullRequest(number: $number) { closingIssuesReferences(first: 50) { nodes { number state repository { nameWithOwner } } } } } }"
)

Status = namedtuple("Status", "state description")
Finding = namedtuple("Finding", "priority title")

def _limit(text: str) -> str:
    return text if len(text) <= DESCRIPTION_LIMIT else text[: DESCRIPTION_LIMIT - 1] + "…"

def _is_bot(item: dict[str, Any]) -> bool:
    return (item.get("user") or {}).get("login") == CODEX_BOT

def _declined(review_comments: list[dict[str, Any]]) -> set[int]:
    """The inline comments a maintainer answered with ``Declined: <reason>``."""
    return {c["in_reply_to_id"] for c in review_comments
            if c.get("in_reply_to_id") and c.get("author_association") in MAINTAINERS and _DECLINED.match(c.get("body") or "")}

def review_status(head_sha: str, reviews: list[dict[str, Any]], review_comments: list[dict[str, Any]], issue_comments: list[dict[str, Any]]) -> Status:
    short = head_sha[:7]
    newest = max((r for r in reviews if _is_bot(r) and r.get("commit_id") == head_sha), key=lambda r: r["id"], default=None)
    clean = [c for c in issue_comments if _is_bot(c) and _NO_MAJOR.search(c.get("body") or "") and short in (c.get("body") or "")]
    findings: list[Finding] = []
    declined = 0
    if newest is not None and not any(c["created_at"] > newest["submitted_at"] for c in clean):
        inline = sorted(
            (c for c in review_comments if _is_bot(c) and not c.get("in_reply_to_id") and c.get("pull_request_review_id") == newest["id"]),
            key=lambda c: c["id"],
        )
        answered = _declined(review_comments)
        declined = sum(c["id"] in answered for c in inline)
        findings = [
            Finding(int(m.group(1)), t.group(1).strip() if (t := _TITLE.search(text[m.start():])) else "(untitled finding)")
            for text in [newest.get("body") or "", *(c.get("body") or "" for c in inline if c["id"] not in answered)]
            for m in _BADGE.finditer(text)
        ]
        if blocking := [f for f in findings if f.priority in BLOCKING]:
            return Status("failure", _limit(f"{len(blocking)} P0/P1 finding(s) on {short}; first: {blocking[0].title}"))
    state: dict[str, Any] = {}
    for comment in issue_comments:
        if _is_bot(comment) and (match := _STATE.search(comment.get("body") or "")):
            try:
                state = json.loads(match.group(1)).get("code_review") or {}
            except json.JSONDecodeError:
                state = {}
            break
    if newest is not None or (state.get("commit_sha") == head_sha and state.get("status") == "completed") or clean:
        tail = (f" left; {declined} declined" if declined else "") + (f"; {len(findings)} P2/P3 finding(s)" if findings else "")
        return Status("success", _limit(f"Automated review passed on {short}: no P0/P1 findings{tail}"))
    if state.get("commit_sha") == head_sha and state.get("status") == "failed":
        return Status("pending", f"Automated review could not finish on {short}; re-request review")
    return Status("pending", f"Waiting for automated review of {short}")

def linked_issue_status(repo: str, branch: str, closing: list[dict[str, Any]], labels: frozenset[str] = frozenset()) -> Status:
    if NO_ISSUE_LABEL in labels:
        return Status("success", f"'{NO_ISSUE_LABEL}' label: a trivial change without an issue")
    if not closing:
        return Status("failure", "No 'Closes #n': link an issue, or add the 'no-issue' label")
    same_repo = [c for c in closing if ((c.get("repository") or {}).get("nameWithOwner") or "").lower() == repo.lower()]
    open_numbers = sorted(int(c["number"]) for c in same_repo if c.get("state") == "OPEN")
    if not open_numbers:
        if not same_repo:
            return Status("failure", f"'Closes' names no issue of {repo}")
        closed = ", ".join(f"#{c['number']}" for c in same_repo)
        return Status("failure", _limit(f"Linked issue {closed} is closed; link an open issue"))
    if (match := _BRANCH_ISSUE.match(branch or "")) and int(match.group(1)) not in open_numbers:
        listed = ", ".join(f"#{n}" for n in open_numbers)
        return Status("failure", _limit(f"Branch {branch} names #{match.group(1)} but the PR closes {listed}"))
    return Status("success", _limit("Closes " + ", ".join(f"#{n}" for n in open_numbers)))

def frozen_touched(files: list[dict[str, Any]]) -> list[str]:
    return sorted({name for f in files for name in (f.get("filename"), f.get("previous_filename")) if name in FROZEN_PATHS})

def freeze_status(files: list[dict[str, Any]], labels: frozenset[str], owner_labels: frozenset[str],
                  recorded: frozenset[str]) -> Status:
    """``owner_labels``: the labels whose latest ``labeled`` event came from an admin, as for either trunk override."""
    if not (touched := frozen_touched(files)):
        return Status("success", "Manifesto and architecture files unchanged")
    needed = sorted({FROZEN_PATHS[name] for name in touched})
    if missing := [label for label in needed if label not in labels]:
        return Status("failure", _limit(f"Files are frozen: need {' and '.join(missing)} and a record for each document"))
    if foreign := [label for label in needed if label not in owner_labels]:
        return Status("failure", _limit(f"Files are frozen: an administrator must apply {' and '.join(foreign)}"))
    if absent := [label for label in needed if label not in recorded]:
        return Status("failure", _limit(f"Files are frozen: missing owner approval record for {' and '.join(absent)} on this revision"))
    return Status("success", _limit(f"Owner approval recorded for {' and '.join(needed)} on this revision"))

def _check_times(check: dict[str, Any]) -> tuple[datetime, datetime] | None:
    try:
        started = datetime.strptime(check.get("started_at"), "%Y-%m-%dT%H:%M:%SZ")
        completed = datetime.strptime(check.get("completed_at"), "%Y-%m-%dT%H:%M:%SZ")
    except (TypeError, ValueError):
        return None
    return (started, completed) if started <= completed else None

def _superseded_cancellation(check: dict[str, Any], passed: list[dict[str, Any]]) -> bool:
    if check.get("conclusion") != "cancelled" or check.get("status") != "completed":
        return False
    # A label change can restart a check in a different suite on the same head.
    identity = ("head_sha", "app_id", "name")
    if not all(check.get(k) for k in identity) or not (old := _check_times(check)):
        return False
    for run in passed:
        if any(run.get(k) != check[k] for k in identity):
            continue
        if (new := _check_times(run)) and new[0] > old[0] and new[1] > old[1]:
            return True
    return False

def dev_green_status(dev_run: dict[str, Any] | None, dev_red: frozenset[str], labels: frozenset[str],
                     head_checks: list[dict[str, Any]], owner_approved: bool = False, *, trunk: str) -> Status:
    if dev_run is None:
        return Status("pending", f"No completed push CI run on {trunk} yet")
    at = dev_run["head_sha"][:7]
    if dev_run["conclusion"] == "success":
        return Status("success", f"{trunk} push CI is green at {at}")
    reds = ", ".join(sorted(dev_red)) or dev_run["conclusion"]
    if owner_approved and labels & APPROVED_LABELS:
        return Status("success", _limit(f"Owner approved merging while {trunk} is red at {at} ({reds})"))
    if FIX_LABELS.isdisjoint(labels):
        state = "failure" if trunk == "main" else "pending"
        return Status(state, _limit(f"{trunk} is red at {at} ({reds}); only a '{trunk}-red-fix' PR merges"))
    checks = [c for c in head_checks if c.get("name") != GATE_JOB]
    passed = [c for c in checks if c.get("status") == "completed" and c.get("conclusion") == "success"]
    head_red = {c["name"] for c in checks if c.get("conclusion") in RED and not _superseded_cancellation(c, passed)}
    if added := sorted(head_red - dev_red):
        return Status("failure", _limit("Adds red: " + ", ".join(added)))
    if any(c.get("status") != "completed" for c in checks):
        return Status("pending", f"Waiting for this fix's checks; {trunk} is red at {at}")
    if fixed := sorted((dev_red - head_red) & {c["name"] for c in passed}):
        return Status("success", _limit(f"Fixes {trunk}'s red: " + ", ".join(fixed)))
    return Status("failure", _limit(f"Fixes none of {trunk}'s red at {at}: {reds}"))

def _call_gh(*args: str) -> str:
    return subprocess.run(["gh", *args], check=True, capture_output=True, text=True, encoding="utf-8", timeout=GH_TIMEOUT_S).stdout

def _gh(*args: str) -> str:
    for attempt in range(1, _READ_ATTEMPTS + 1):
        try:
            return _call_gh(*args)
        except _GH_ERRORS as exc:
            m = None if isinstance(exc, subprocess.TimeoutExpired) else _HTTP_STATUS.search(exc.stderr or "")
            retryable = isinstance(exc, subprocess.TimeoutExpired) or (m is not None and 500 <= int(m.group(1)) <= 599)
            if attempt == _READ_ATTEMPTS or not retryable:
                raise
            time.sleep(_READ_WAIT_S)

def gh_json(path: str) -> Any:
    return json.loads(_gh("api", path))

def _gh_ndjson(*args: str) -> list[dict[str, Any]]:
    return [json.loads(line) for line in _gh("api", *args).splitlines() if line.strip()]

def _gh_list(path: str) -> list[dict[str, Any]]:
    return _gh_ndjson("--paginate", path, "--jq", ".[]")

def _gh_graphql(repo: str, query: str, **variables: int | str) -> dict[str, Any]:
    owner, name = repo.split("/", 1)
    args = ["api", "graphql", "-f", f"query={query}", "-f", f"owner={owner}", "-f", f"name={name}"]
    for key, val in variables.items():
        args.extend(["-F" if isinstance(val, int) else "-f", f"{key}={val}"])
    return json.loads(_gh(*args))["data"]["repository"]

def _log_gh_failure(exc: subprocess.CalledProcessError | subprocess.TimeoutExpired) -> None:
    err = exc.stderr.decode("utf-8", "replace") if isinstance(exc.stderr, bytes) else (exc.stderr or "")
    if err:
        print(err if err.endswith("\n") else err + "\n", file=sys.stderr, end="")

def _latest_posted(repo: str, sha: str) -> dict[str, Status]:
    return {
        item["context"]: Status(item.get("state") or "", item.get("description") or "")
        for item in _gh_ndjson(f"repos/{repo}/commits/{sha}/status", "--jq", ".statuses[] | {context, state, description}")
    }

def post_status(repo: str, sha: str, context: str, status: Status, target_url: str) -> None:
    # One try: a retry would overwrite after the trunk may have changed.
    _call_gh("api", "-X", "POST", f"repos/{repo}/statuses/{sha}", "-f", f"state={status.state}",
             "-f", f"context={context}", "-f", f"description={status.description}", "-f", f"target_url={target_url}")

def pick_dev_run(runs: list[dict[str, Any]]) -> dict[str, Any] | None:
    for run in runs:
        if run.get("status") != "completed" and int(run.get("run_attempt") or 1) > 1:
            return run
        if run.get("status") == "completed" and run.get("conclusion") not in ("cancelled", "skipped"):
            return run
    return None

def former_trunk_run(repo: str) -> dict[str, Any] | None:
    """The passed push run of the former dev on the exact head of main, or None.

    Right after dev is renamed to main, main has no push run, so its gate would wait for a merge that the gate itself
    blocks. Its head is then the commit dev's last push ran on. Only a finished, passed CI push run of this
    repository's ci.yml on dev at that same commit stands in; anything else, or any doubt, waits.
    """
    if gh_json(f"repos/{repo}").get("default_branch") != "main":
        return None
    ref = gh_json(f"repos/{repo}/git/ref/heads/main").get("object") or {}
    head = ref.get("sha")
    if ref.get("type") != "commit" or not isinstance(head, str) or len(head) != 40:
        return None
    runs = gh_json(f"repos/{repo}/actions/workflows/ci.yml/runs?branch={FORMER_TRUNK}&event=push&head_sha={head}"
                   "&per_page=100")["workflow_runs"]
    same = [run for run in runs
            if run.get("head_sha") == head and run.get("head_branch") == FORMER_TRUNK and run.get("event") == "push"
            and run.get("path") == CI_WORKFLOW and (run.get("repository") or {}).get("full_name") == repo
            and (run.get("head_repository") or {}).get("full_name") == repo]
    if not same or len(same) != len(runs):
        return None
    if any(run.get("status") != "completed" or run.get("conclusion") != "success" for run in same):
        return None
    return max(same, key=lambda run: int(run.get("run_number") or 0))

def _retry_overdue(repo: str, run: dict[str, Any]) -> bool:
    if os.environ.get("INVESTIGATED_RUN_ID") == str(run["id"]):
        return True
    ended = datetime.fromisoformat(run["updated_at"].replace("Z", "+00:00"))
    if time.time() - ended.timestamp() >= RETRY_GRACE_SECONDS:
        return True
    return f"{INVESTIGATED_CONTEXT} {run['id']}" in _latest_posted(repo, run["head_sha"])


def _record_investigation(repo: str, target_url: str) -> bool:
    """Mark the failed commit, so that refreshes without this run's environment reach the same verdict."""
    run_id = os.environ.get("INVESTIGATED_RUN_ID")
    if not run_id:
        return True
    status = Status("success", "The investigation of this failed run has ended")
    try:
        post_status(repo, os.environ["INVESTIGATED_SHA"], f"{INVESTIGATED_CONTEXT} {run_id}", status, target_url)
    except _GH_ERRORS as exc:
        _log_gh_failure(exc)
        return False
    return True


def _main_verdict(repo: str, workflow: str, pushes: dict[str, Any], event: str = "push") -> dict[str, Any] | None:
    """Walk push order, not completion order. A first failure awaits its failed-job retry."""
    page = 1
    while True:
        runs = pushes["workflow_runs"]
        for current in runs:
            run = current
            attempt = int(run.get("run_attempt") or 1)
            path = f"repos/{repo}/actions/runs/{run['id']}/attempts"
            while attempt:
                if run["status"] == "completed":
                    end = run["conclusion"]
                    if end == "success" or end == "startup_failure":
                        return run
                    if end == "failure":
                        # A retry cancelled before any job started leaves the first failure standing.
                        if attempt >= 2 or (current["status"] == "completed" and _retry_overdue(repo, current)):
                            return run
                    elif gh_json(f"{path}/{attempt}/jobs?per_page=1")["total_count"]:
                        # A superseded waiting push has no jobs. An interrupted job blocks immediately.
                        return run
                # A manual retry can start after a cancellation on the very first attempt.
                attempt -= 1
                if attempt:
                    run = gh_json(f"{path}/{attempt}")
        # Full CI replaces intermediate waiting pushes. Look past a whole page of them.
        if not runs or page * 20 >= pushes.get("total_count", len(runs)):
            return None
        page += 1
        pushes = gh_json(f"repos/{repo}/actions/workflows/{workflow}/runs?branch=main&event={event}&per_page=20&page={page}")


def _latest_verdict(repo: str, workflow: str, pushes: dict[str, Any]) -> dict[str, Any] | None:
    """A run started on main, by hand or by main_tip.py, decides like the run of a push. The newer verdict counts."""
    event = "workflow_dispatch"
    started = gh_json(f"repos/{repo}/actions/workflows/{workflow}/runs?branch=main&event={event}&per_page=20")
    found = (_main_verdict(repo, workflow, pushes), _main_verdict(repo, workflow, started, event))
    return max(filter(None, found), key=lambda run: int(run.get("run_number") or 0), default=None)


def latest_dev_run(repo: str, trunk: str) -> tuple[dict[str, Any] | None, frozenset[str]]:
    pushes = gh_json(f"repos/{repo}/actions/workflows/ci.yml/runs?branch={trunk}&event=push&per_page=20")
    if trunk == "main" and not pushes["workflow_runs"] and pushes.get("total_count") == 0:
        return former_trunk_run(repo), frozenset()
    if trunk == "main":
        full = _latest_verdict(repo, "ci.yml", pushes)
        quick = _latest_verdict(repo, "quick.yml", gh_json(
            f"repos/{repo}/actions/workflows/quick.yml/runs?branch=main&event=push&per_page=20"))
        failures = [run for run in (full, quick) if run and run["conclusion"] != "success"]
        if failures:
            red = frozenset(QUICK_PR_CHECKS.get(job, job) if run is quick else job
                            for run in failures for job in _red_jobs(repo, run, pinned=True))
            return failures[0], red
        return (full if quick else None), frozenset()
    run = pick_dev_run(pushes["workflow_runs"])
    if run is None or run.get("conclusion") == "success":
        return run, frozenset()
    return run, _red_jobs(repo, run)


def _red_jobs(repo: str, run: dict[str, Any], *, pinned: bool = False) -> frozenset[str]:
    attempt = int(run.get("run_attempt") or 1)
    suffix = f"/attempts/{attempt - 1}/jobs" if run.get("status") != "completed" and attempt > 1 else "/jobs"
    if pinned:
        suffix = f"/attempts/{attempt}/jobs"
    out = _gh("api", "--paginate", f"repos/{repo}/actions/runs/{run['id']}{suffix}?per_page=100",
              "--jq", ".jobs[] | select(.conclusion != null) | [.name, .conclusion] | @tsv")
    return frozenset(name for name, _, conclusion in (line.partition("\t") for line in out.splitlines()) if conclusion in RED)

def _owner_labels(repo: str, pr: int, wanted: frozenset[str]) -> dict[str, dict[str, Any]]:
    """Keep the current admin's event so a new review round has a distinct identity."""
    if not wanted:
        return {}
    current = {}
    for event in _gh_list(f"repos/{repo}/issues/{pr}/events?per_page=100"):
        label = (event.get("label") or {}).get("name")
        if label in wanted and event.get("event") in ("labeled", "unlabeled"):
            current[label] = event
    actors = {label: (event.get("actor") or {}).get("login") for label, event in current.items()
              if event["event"] == "labeled"}
    admins = {a for a in set(actors.values()) if a and gh_json(f"repos/{repo}/collaborators/{a}/permission")["permission"] == "admin"}
    return {label: current[label] for label, actor in actors.items() if actor in admins}

def _recorded_documents(repo: str, pr: int, head: str, owner_labels: dict[str, dict[str, Any]],
                        comments: list[dict[str, Any]]) -> frozenset[str]:
    """GitHub attests to the administrator's record. The delegate checks the private decision."""
    recorded = set()
    for label, event in owner_labels.items():
        if label in APPROVED_LABELS or not event.get("id") or not event.get("created_at"):
            continue
        expected = f"Owner approval recorded for {repo}#{pr} at {head} ({label}, event {event['id']})."
        for comment in comments:
            if not comment.get("id") or (comment.get("user") or {}).get("login") != event["actor"]["login"]:
                continue
            created = comment.get("created_at")
            if not created or created < event["created_at"] or created != comment.get("updated_at"):
                continue
            if (comment.get("body") or "").strip() == expected:
                recorded.add(label)
                break
    return frozenset(recorded)

def _frozen_tree(repo: str, sha: str) -> dict[str, tuple[str, str, str]] | None:
    """Read only root and docs/ non-recursive trees so large PRs bypass the 3,000-file REST cap."""
    root = gh_json(f"repos/{repo}/git/trees/{sha}")
    if root.get("truncated"):
        return None
    found: dict[str, tuple[str, str, str]] = {}
    for row in root["tree"]:
        path = row["path"]
        kind = row.get("type") or ""
        if path in FROZEN_PATHS:
            found[path] = (kind, row["mode"], row["sha"])
        elif path == "docs" and kind == "tree":
            docs = gh_json(f"repos/{repo}/git/trees/{row['sha']}")
            if docs.get("truncated"):
                return None
            for child in docs["tree"]:
                full = f"docs/{child['path']}"
                if full in FROZEN_PATHS:
                    found[full] = (child.get("type") or "", child["mode"], child["sha"])
    return found


def _frozen_touched_from_trees(repo: str, base_sha: str, head_sha: str) -> list[str] | None:
    compare = gh_json(f"repos/{repo}/compare/{base_sha}...{head_sha}")
    merge_base = (compare.get("merge_base_commit") or {}).get("sha") or ""
    if not merge_base:
        return None
    base_tree = _frozen_tree(repo, merge_base)
    head_tree = _frozen_tree(repo, head_sha)
    if base_tree is None or head_tree is None:
        return None
    return sorted(path for path in FROZEN_PATHS if base_tree.get(path) != head_tree.get(path))


def _head_check_runs(repo: str, sha: str) -> list[dict[str, Any]]:
    return _gh_ndjson("--paginate", f"repos/{repo}/commits/{sha}/check-runs?per_page=100",
                      "--jq", ".check_runs[] | {name, status, conclusion, head_sha, app_id: .app.id, started_at, completed_at}")

def _emit_and_post(repo: str, number: int, sha: str, context: str, status: Status,
                   target_url: str, dry_run: bool, skip_post: bool = False) -> bool:
    print(f"#{number} {context} @ {sha[:7]}: {status.state} - {status.description}")
    if dry_run or skip_post:
        return True
    try:
        post_status(repo, sha, context, status, target_url)
        return True
    except _GH_ERRORS as exc:
        _log_gh_failure(exc)
        return False

def _publish(repo: str, number: int, sha: str, statuses: dict[str, Status], posted: dict[str, Status],
             target_url: str, dry_run: bool) -> bool:
    # Try both names even when the first write fails. Never retry a stale verdict.
    ok = True
    for context, status in statuses.items():
        if not _emit_and_post(repo, number, sha, context, status, target_url, dry_run, posted.get(context) == status):
            ok = False
            if context not in TRUNK_CONTEXTS:
                break
    return ok

def judge(repo: str, pr: int, dev: tuple[dict[str, Any] | None, frozenset[str]], *, trunk: str) -> tuple[
    dict[str, Any], dict[str, Status] | None, tuple[frozenset[str], list[dict[str, Any]], bool]
]:
    pull = gh_json(f"repos/{repo}/pulls/{pr}")
    if pull.get("state") != "open" or pull.get("merged"):
        return pull, None, (frozenset(), [], False)
    head_sha = pull["head"]["sha"]
    labels = frozenset(label["name"] for label in pull["labels"])
    checks = _head_check_runs(repo, head_sha)
    files = _gh_list(f"repos/{repo}/pulls/{pr}/files?per_page=100")
    changed_files = pull.get("changed_files", len(files))
    incomplete = len(files) != changed_files
    freeze_files = files
    if incomplete and len(files) >= PULL_FILES_CAP and changed_files > PULL_FILES_CAP:
        base_sha = (pull.get("base") or {}).get("sha") or ""
        if base_sha and (touched := _frozen_touched_from_trees(repo, base_sha, head_sha)) is not None:
            freeze_files = [{"filename": name} for name in touched]
            incomplete = False
    owner_labels = _owner_labels(repo, pr, labels & {*APPROVED_LABELS, *(FROZEN_PATHS[name] for name in frozen_touched(freeze_files))})
    comments = _gh_list(f"repos/{repo}/issues/{pr}/comments?per_page=100")
    recorded = _recorded_documents(repo, pr, head_sha, owner_labels, comments)
    approved = not APPROVED_LABELS.isdisjoint(owner_labels)
    details = _gh_graphql(repo, _CLOSING_QUERY, number=pr)["pullRequest"]
    closing = details["closingIssuesReferences"]["nodes"]
    freeze = freeze_status(freeze_files, labels, frozenset(owner_labels), recorded)
    if incomplete:
        freeze = Status("failure", "Incomplete pull request file list")
    statuses = {
        **dict.fromkeys(TRUNK_CONTEXTS, dev_green_status(*dev, labels, checks, approved, trunk=trunk)),
        REVIEW_CONTEXT: review_status(
            head_sha, _gh_list(f"repos/{repo}/pulls/{pr}/reviews?per_page=100"),
            _gh_list(f"repos/{repo}/pulls/{pr}/comments?per_page=100"), comments,
        ),
        LINKED_CONTEXT: linked_issue_status(repo, pull["head"]["ref"], closing, labels),
        FREEZE_CONTEXT: freeze,
    }
    return pull, statuses, (labels, checks, approved)

def _sweep_all(repo: str, trunk: str, dry_run: bool, target_url: str) -> list[int]:
    missed: list[int] = []
    for pull in _gh_list(f"repos/{repo}/pulls?state=open&base={trunk}&per_page=100"):
        number, sha = pull["number"], pull["head"]["sha"]
        labels = frozenset(label["name"] for label in pull["labels"])
        try:
            posted = {} if dry_run else _latest_posted(repo, sha)
            dev = latest_dev_run(repo, trunk)
            red = dev[0] is not None and dev[0].get("conclusion") != "success"
            checks = _head_check_runs(repo, sha) if red and labels & FIX_LABELS else []
            approved = red and bool(_owner_labels(repo, number, labels & APPROVED_LABELS))
            status = dev_green_status(*dev, labels, checks, approved, trunk=trunk)
        except _GH_ERRORS as exc:
            _log_gh_failure(exc)
            missed.append(number)
            continue
        if not _publish(repo, number, sha, dict.fromkeys(TRUNK_CONTEXTS, status), posted, target_url or pull["html_url"], dry_run):
            missed.append(number)
    return missed

def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Set the merge gate statuses.")
    parser.add_argument("--repo", required=True)
    parser.add_argument("--trunk", default="main", choices=("dev", "main"),
                        help="The trunk the gates judge: the repository's default branch (default main).")
    which = parser.add_mutually_exclusive_group(required=True)
    which.add_argument("--pr", type=int)
    which.add_argument("--all", action="store_true", help="Refresh both trunk statuses on open PRs.")
    parser.add_argument("--target-url", default="")
    parser.add_argument("--dry-run", action="store_true", help="Print the statuses, post nothing.")
    args = parser.parse_args(argv)
    try:
        if args.all:
            recorded = args.dry_run or _record_investigation(args.repo, args.target_url)
            missed = _sweep_all(args.repo, args.trunk, args.dry_run, args.target_url)
            if missed:
                print("Could not judge " + ", ".join(f"#{n}" for n in dict.fromkeys(missed)))
            return 0 if recorded and not missed else 1
        dev = latest_dev_run(args.repo, args.trunk)
    except _GH_ERRORS as exc:
        _log_gh_failure(exc)
        print(f"Could not read the open pull requests or {args.trunk}'s CI runs; judged none")
        return 1
    number = args.pr
    try:
        pull, statuses, facts = judge(args.repo, number, dev, trunk=args.trunk)
        if statuses is None:
            print(f"#{number} skipped: pull request is no longer open")
            return 0
        labels, checks, approved = facts
        target_sha = pull["head"]["sha"]
        posted = {} if args.dry_run else _latest_posted(args.repo, target_sha)
        current = dev_green_status(*latest_dev_run(args.repo, args.trunk), labels, checks, approved, trunk=args.trunk)
        statuses.update(dict.fromkeys(TRUNK_CONTEXTS, current))
    except _GH_ERRORS as exc:
        _log_gh_failure(exc)
    else:
        if _publish(args.repo, number, target_sha, statuses, posted, args.target_url or pull["html_url"], args.dry_run):
            return 0
    print(f"Could not judge #{number}")
    return 1

if __name__ == "__main__":
    sys.exit(main())
