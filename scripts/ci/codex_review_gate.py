"""Merge gates for a pull request: Automated review, Linked issue, dev green, and Manifesto freeze.

    python3 scripts/ci/codex_review_gate.py --repo owner/name (--pr 123 | --all) [--dry-run]
    python3 scripts/ci/codex_review_gate.py --repo owner/name --merge-group <head_ref> --sha <sha>
"""

from __future__ import annotations

import argparse
import base64
import binascii
import json
import re
import subprocess
import sys
import tempfile
import time
from collections import namedtuple
from pathlib import Path
from typing import Any

CODEX_BOT = "chatgpt-codex-connector[bot]"
REVIEW_CONTEXT = "Automated review"
LINKED_CONTEXT = "Linked issue"
BLOCKING = frozenset({0, 1})
NO_ISSUE_LABEL = "no-issue"
DEV_CONTEXT = "dev green"
DEV_FIX_LABEL = "dev-red-fix"
DEV_APPROVED_LABEL = "dev-red-approved"
FREEZE_CONTEXT = "Manifesto freeze"
# Pin the owner's dedicated Ed25519 public key in the trusted gate on the default branch.
DOCUMENT_OWNER_KEY = ""
FROZEN_PATHS = {
    f"{folder}{name}{suffix}": label
    for folder in ("docs/", "")
    for name, label in (("MANIFESTO", "manifesto-approved"), ("ARCHITECTURE", "architecture-approved"))
    for suffix in (".md", ".ko.md")
}
RED = frozenset({"failure", "cancelled", "timed_out", "action_required", "startup_failure"})
GATE_JOB = "Set merge gate statuses"
DESCRIPTION_LIMIT = 140  # GitHub rejects longer commit status descriptions
GH_TIMEOUT_S = 120
_READ_ATTEMPTS = 3
_READ_WAIT_S = 2
_GH_ERRORS = (subprocess.CalledProcessError, subprocess.TimeoutExpired)

_BADGE = re.compile(r"!\[P([0-3]) Badge\]")
_TITLE = re.compile(r"!\[P[0-3] Badge\][^\n]*?(?:</sub>)+\s*(.+?)\s*\*\*")
_STATE = re.compile(r"<!--\s*codex-review-state:v1\s*(\{.*?\})\s*-->", re.DOTALL)
_NO_MAJOR = re.compile(r"(?:\bno|n[’']t find any) major issues", re.IGNORECASE)
_BRANCH_ISSUE = re.compile(r"^[a-z]+/(\d+)-")
_QUEUE_REF = re.compile(r"^(?:refs/heads/)?gh-readonly-queue/[^/]+/pr-(\d+)-[0-9a-f]+$")
_HTTP_STATUS = re.compile(r"HTTP (\d{3})")

_CLOSING_QUERY = (
    "query($owner: String!, $name: String!, $number: Int!) { repository(owner: $owner, name: $name) {"
    " pullRequest(number: $number) { mergeQueueEntry { headCommit { oid } } closingIssuesReferences(first: 50) { nodes { number state repository { nameWithOwner } } } } } }"
)
_QUEUE_QUERY = (
    'query($owner: String!, $name: String!) { repository(owner: $owner, name: $name) {'
    ' mergeQueue(branch: "dev") { entries(first: 100) { nodes { pullRequest { number } headCommit { oid } } } } } }'
)

Status = namedtuple("Status", "state description")
Finding = namedtuple("Finding", "priority title")

def _limit(text: str) -> str:
    return text if len(text) <= DESCRIPTION_LIMIT else text[: DESCRIPTION_LIMIT - 1] + "…"

def _is_bot(item: dict[str, Any]) -> bool:
    return (item.get("user") or {}).get("login") == CODEX_BOT

def review_status(head_sha: str, reviews: list[dict[str, Any]], review_comments: list[dict[str, Any]], issue_comments: list[dict[str, Any]]) -> Status:
    short = head_sha[:7]
    newest = max((r for r in reviews if _is_bot(r) and r.get("commit_id") == head_sha), key=lambda r: r["id"], default=None)
    clean = [c for c in issue_comments if _is_bot(c) and _NO_MAJOR.search(c.get("body") or "") and short in (c.get("body") or "")]
    findings: list[Finding] = []
    if newest is not None and not any(c["created_at"] > newest["submitted_at"] for c in clean):
        inline = sorted(
            (c for c in review_comments if _is_bot(c) and not c.get("in_reply_to_id") and c.get("pull_request_review_id") == newest["id"]),
            key=lambda c: c["id"],
        )
        findings = [
            Finding(int(m.group(1)), t.group(1).strip() if (t := _TITLE.search(text[m.start():])) else "(untitled finding)")
            for text in [newest.get("body") or "", *(c.get("body") or "" for c in inline)]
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
        tail = f"; {len(findings)} P2/P3 finding(s)" if findings else ""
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
                  signed: frozenset[str]) -> Status:
    """``owner_labels``: the labels whose latest ``labeled`` event came from an admin, as for ``dev-red-approved``."""
    if not (touched := frozen_touched(files)):
        return Status("success", "Manifesto and architecture files unchanged")
    needed = sorted({FROZEN_PATHS[name] for name in touched})
    if missing := [label for label in needed if label not in labels]:
        return Status("failure", _limit(f"Files are frozen: owner review needs {' and '.join(missing)} and a signature for each document"))
    if foreign := [label for label in needed if label not in owner_labels]:
        return Status("failure", _limit(f"Files are frozen: only the owner can set the {' and '.join(foreign)} label{'s' * (len(foreign) > 1)} ({', '.join(touched)})"))
    if unsigned := [label for label in needed if label not in signed]:
        return Status("failure", _limit(f"Files are frozen: need the owner's signature for {' and '.join(unsigned)} on this revision"))
    return Status("success", _limit(f"Owner signed {' and '.join(needed)} for this revision"))

def dev_green_status(dev_run: dict[str, Any] | None, dev_red: frozenset[str], labels: frozenset[str],
                     head_checks: list[dict[str, Any]], owner_approved: bool = False) -> Status:
    if dev_run is None:
        return Status("pending", "No completed push CI run on dev yet")
    at = dev_run["head_sha"][:7]
    if dev_run["conclusion"] == "success":
        return Status("success", f"dev push CI is green at {at}")
    reds = ", ".join(sorted(dev_red)) or dev_run["conclusion"]
    if owner_approved and DEV_APPROVED_LABEL in labels:
        return Status("success", _limit(f"Owner approved merging while dev is red at {at} ({reds})"))
    if DEV_FIX_LABEL not in labels:
        return Status("pending", _limit(f"dev is red at {at} ({reds}); only a '{DEV_FIX_LABEL}' PR merges"))
    checks = [c for c in head_checks if c.get("name") != GATE_JOB]
    if added := sorted({c["name"] for c in checks if c.get("conclusion") in RED} - dev_red):
        return Status("failure", _limit("Adds red: " + ", ".join(added)))
    if any(c.get("status") != "completed" for c in checks):
        return Status("pending", f"Waiting for this fix's checks; dev is red at {at}")
    if fixed := sorted(dev_red & {c["name"] for c in checks if c.get("conclusion") == "success"}):
        return Status("success", _limit("Fixes dev's red: " + ", ".join(fixed)))
    return Status("failure", _limit(f"Fixes none of dev's red at {at}: {reds}"))

def queue_pull_request(head_ref: str) -> int:
    if not (match := _QUEUE_REF.match(head_ref or "")):
        raise ValueError(f"not a merge queue ref: {head_ref!r}")
    return int(match.group(1))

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

def _gh_graphql(repo: str, query: str, **int_vars: int) -> dict[str, Any]:
    owner, name = repo.split("/", 1)
    args = ["api", "graphql", "-f", f"query={query}", "-f", f"owner={owner}", "-f", f"name={name}"]
    for key, val in int_vars.items():
        args.extend(["-F", f"{key}={val}"])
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
    # One try: a retry would overwrite after dev may have changed.
    _call_gh("api", "-X", "POST", f"repos/{repo}/statuses/{sha}", "-f", f"state={status.state}",
             "-f", f"context={context}", "-f", f"description={status.description}", "-f", f"target_url={target_url}")

def pick_dev_run(runs: list[dict[str, Any]]) -> dict[str, Any] | None:
    for run in runs:
        if run.get("status") != "completed" and int(run.get("run_attempt") or 1) > 1:
            return run
        if run.get("status") == "completed" and run.get("conclusion") not in ("cancelled", "skipped"):
            return run
    return None

def latest_dev_run(repo: str) -> tuple[dict[str, Any] | None, frozenset[str]]:
    run = pick_dev_run(gh_json(f"repos/{repo}/actions/workflows/ci.yml/runs?branch=dev&event=push&per_page=20")["workflow_runs"])
    if run is None or run.get("conclusion") == "success":
        return run, frozenset()
    attempt = int(run.get("run_attempt") or 1)
    suffix = f"/attempts/{attempt - 1}/jobs" if run.get("status") != "completed" and attempt > 1 else "/jobs"
    out = _gh("api", "--paginate", f"repos/{repo}/actions/runs/{run['id']}{suffix}?per_page=100",
              "--jq", ".jobs[] | select(.conclusion != null) | [.name, .conclusion] | @tsv")
    return run, frozenset(name for name, _, conclusion in (line.partition("\t") for line in out.splitlines()) if conclusion in RED)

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

def _valid_signature(statement: str, encoded: str) -> bool:
    if not DOCUMENT_OWNER_KEY:
        return False
    try:
        signature = base64.b64decode(encoded, validate=True)
    except (ValueError, binascii.Error):
        return False
    if len(signature) != 64:  # Ed25519
        return False
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        (root / "owner.pub").write_text(DOCUMENT_OWNER_KEY)
        (root / "signature").write_bytes(signature)
        (root / "decision").write_bytes((statement + "\n").encode())
        try:
            result = subprocess.run(["openssl", "pkeyutl", "-verify", "-pubin", "-inkey", "owner.pub", "-rawin",
                                     "-in", "decision", "-sigfile", "signature"], cwd=root, capture_output=True, timeout=5)
        except (OSError, subprocess.TimeoutExpired):
            return False
        return result.returncode == 0

def _signed_documents(repo: str, pr: int, head: str, owner_labels: dict[str, dict[str, Any]],
                      comments: list[dict[str, Any]]) -> frozenset[str]:
    signed = set()
    for label, event in owner_labels.items():
        if label == DEV_APPROVED_LABEL or not event.get("id"):
            continue
        for comment in comments:
            if not comment.get("id") or (comment.get("user") or {}).get("login") != event["actor"]["login"]:
                continue
            statement = f"Approve {repo}#{pr} {head} {label} event={event['id']} comment={comment['id']}"
            body = (comment.get("body") or "").strip().splitlines()
            if body == [f"Review {label}"]:
                print(f"Statement for owner review: {statement}")
            if len(body) == 2 and body[0] == statement and _valid_signature(statement, body[1]):
                signed.add(label)
                break
    return frozenset(signed)

def _queue_matches(repo: str, head: str, queued: str, documents: frozenset[str]) -> bool:
    """The queue can merge newer base text into a document after the owner read it."""
    parents = gh_json(f"repos/{repo}/git/commits/{queued}")["parents"]
    if len(parents) != 2 or parents[1]["sha"] != head:
        return False
    editions = []
    for sha in (head, queued):
        tree = gh_json(f"repos/{repo}/git/trees/{sha}?recursive=1")
        if tree["truncated"]:
            return False
        editions.append({row["path"]: (row["mode"], row["sha"]) for row in tree["tree"]
                         if FROZEN_PATHS.get(row["path"]) in documents})
    return editions[0] == editions[1]

def _head_check_runs(repo: str, sha: str) -> list[dict[str, Any]]:
    return _gh_ndjson("--paginate", f"repos/{repo}/commits/{sha}/check-runs?per_page=100", "--jq", ".check_runs[] | {name, status, conclusion}")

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

def judge(repo: str, pr: int, dev: tuple[dict[str, Any] | None, frozenset[str]], queue_sha: str = "") -> tuple[
    dict[str, Any], dict[str, Status] | None, tuple[frozenset[str], list[dict[str, Any]], bool, str]
]:
    pull = gh_json(f"repos/{repo}/pulls/{pr}")
    if pull.get("state") != "open" or pull.get("merged"):
        return pull, None, (frozenset(), [], False, "")
    head_sha = pull["head"]["sha"]
    labels = frozenset(label["name"] for label in pull["labels"])
    checks = _head_check_runs(repo, head_sha)
    files = _gh_list(f"repos/{repo}/pulls/{pr}/files?per_page=100")
    owner_labels = _owner_labels(repo, pr, labels & {DEV_APPROVED_LABEL, *(FROZEN_PATHS[name] for name in frozen_touched(files))})
    comments = _gh_list(f"repos/{repo}/issues/{pr}/comments?per_page=100")
    signed = _signed_documents(repo, pr, head_sha, owner_labels, comments)
    approved = DEV_APPROVED_LABEL in owner_labels
    details = _gh_graphql(repo, _CLOSING_QUERY, number=pr)["pullRequest"]
    closing = details["closingIssuesReferences"]["nodes"]
    queued = ((details.get("mergeQueueEntry") or {}).get("headCommit") or {}).get("oid", "")
    freeze = freeze_status(files, labels, frozenset(owner_labels), signed)
    if len(files) != pull.get("changed_files", len(files)):
        freeze = Status("failure", "Incomplete pull request file list")
    elif queue_sha and signed and freeze.state == "success" and not _queue_matches(repo, head_sha, queue_sha, signed):
        freeze = Status("failure", "Queued document differs from the signed revision. Update the branch and review it again.")
    statuses = {
        REVIEW_CONTEXT: review_status(
            head_sha, _gh_list(f"repos/{repo}/pulls/{pr}/reviews?per_page=100"),
            _gh_list(f"repos/{repo}/pulls/{pr}/comments?per_page=100"), comments,
        ),
        LINKED_CONTEXT: linked_issue_status(repo, pull["head"]["ref"], closing, labels),
        DEV_CONTEXT: dev_green_status(*dev, labels, checks, approved),
        FREEZE_CONTEXT: freeze,
    }
    return pull, statuses, (labels, checks, approved, queued)

def _sweep_all(repo: str, dry_run: bool, target_url: str) -> list[int]:
    missed: list[int] = []
    for pull in _gh_list(f"repos/{repo}/pulls?state=open&base=dev&per_page=100"):
        number, sha = pull["number"], pull["head"]["sha"]
        labels = frozenset(label["name"] for label in pull["labels"])
        try:
            posted = {} if dry_run else _latest_posted(repo, sha)
            dev = latest_dev_run(repo)
            red = dev[0] is not None and dev[0].get("conclusion") != "success"
            checks = _head_check_runs(repo, sha) if red and DEV_FIX_LABEL in labels else []
            approved = red and DEV_APPROVED_LABEL in _owner_labels(repo, number, labels & {DEV_APPROVED_LABEL})
            status = dev_green_status(*dev, labels, checks, approved)
        except _GH_ERRORS as exc:
            _log_gh_failure(exc)
            missed.append(number)
            continue
        if not _emit_and_post(repo, number, sha, DEV_CONTEXT, status, target_url or pull["html_url"], dry_run, posted.get(DEV_CONTEXT) == status):
            missed.append(number)
    run, _ = latest_dev_run(repo)
    if run is not None and run.get("conclusion") == "success":
        queue = _gh_graphql(repo, _QUEUE_QUERY)["mergeQueue"]
        entries = [(int(n["pullRequest"]["number"]), n["headCommit"]["oid"]) for n in queue["entries"]["nodes"] if n["headCommit"] is not None] if queue else []
        for number, sha in entries:
            try:
                if next((i.get("state") for i in _gh_list(f"repos/{repo}/commits/{sha}/statuses?per_page=100") if i.get("context") == DEV_CONTEXT), None) != "pending":
                    continue
                status = dev_green_status(*latest_dev_run(repo), frozenset(), [], False)
            except _GH_ERRORS as exc:
                _log_gh_failure(exc)
                missed.append(number)
                continue
            if not _emit_and_post(repo, number, sha, DEV_CONTEXT, status, target_url, dry_run):
                missed.append(number)
    return missed

def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Set the merge gate statuses.")
    parser.add_argument("--repo", required=True)
    which = parser.add_mutually_exclusive_group(required=True)
    which.add_argument("--pr", type=int)
    which.add_argument("--all", action="store_true", help="dev green on open PRs into dev, and pending queue entries when dev is green.")
    which.add_argument("--merge-group", metavar="HEAD_REF", help="A merge queue ref; needs --sha.")
    parser.add_argument("--sha", help="The merge queue commit to set the statuses on.")
    parser.add_argument("--target-url", default="")
    parser.add_argument("--dry-run", action="store_true", help="Print the statuses, post nothing.")
    args = parser.parse_args(argv)
    if args.merge_group and not args.sha:
        parser.error("--merge-group needs --sha")
    try:
        if args.all:
            missed = _sweep_all(args.repo, args.dry_run, args.target_url)
            if missed:
                print("Could not judge " + ", ".join(f"#{n}" for n in dict.fromkeys(missed)))
            return 1 if missed else 0
        numbers = [queue_pull_request(args.merge_group)] if args.merge_group else [args.pr]
        dev = latest_dev_run(args.repo)
    except _GH_ERRORS as exc:
        _log_gh_failure(exc)
        print("Could not read the open pull requests or dev's CI runs; judged none")
        return 1
    missed = []
    for number in numbers:
        posted: dict[str, Status] = {}
        try:
            pull, statuses, facts = judge(args.repo, number, dev, args.sha if args.merge_group else "")
            if statuses is not None:
                labels, checks, approved, queued = facts
                if not args.dry_run:
                    posted = _latest_posted(args.repo, args.sha if args.merge_group else pull["head"]["sha"])
                statuses[DEV_CONTEXT] = dev_green_status(*latest_dev_run(args.repo), labels, checks, approved)
        except _GH_ERRORS as exc:
            _log_gh_failure(exc)
            missed.append(number)
            continue
        if statuses is None:
            print(f"#{number} skipped: pull request is no longer open")
            continue
        target_sha = args.sha if args.merge_group else pull["head"]["sha"]
        # A withdrawal after enqueue must reach the separate commit the queue is waiting on.
        if not args.merge_group and queued and statuses[FREEZE_CONTEXT].state == "failure":
            if not _emit_and_post(args.repo, number, queued, FREEZE_CONTEXT, statuses[FREEZE_CONTEXT],
                                  args.target_url or pull["html_url"], args.dry_run):
                missed.append(number)
        for context in (DEV_CONTEXT, *(c for c in statuses if c != DEV_CONTEXT)):
            if not _emit_and_post(args.repo, number, target_sha, context, statuses[context],
                                  args.target_url or pull["html_url"], args.dry_run, posted.get(context) == statuses[context]):
                missed.append(number)
                break
    if missed:
        print("Could not judge " + ", ".join(f"#{n}" for n in dict.fromkeys(missed)))
    return 1 if missed else 0

if __name__ == "__main__":
    sys.exit(main())
