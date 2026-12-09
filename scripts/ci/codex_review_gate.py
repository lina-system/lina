"""Merge gates for a pull request: the ``Codex review``, ``Linked issue``, ``dev green`` and ``Manifesto freeze`` statuses.

Behavior tests: tests/ci/test_codex_review_gate.py. Workflow: .github/workflows/codex-review-gate.yml.

``Codex review`` (docs/ci.md):

- success: ``chatgpt-codex-connector[bot]`` reviewed the head commit (a pull request review on
  it, its review-summary comment marking a finished review of it, or a
  "no major issues" comment naming it), and its newest review of that commit carries no P0 or
  P1 badge. A clean review clears the P0/P1 findings of an earlier review of the same head;
- failure: the newest pull request review of the head commit left P0/P1 findings (count and
  first finding title) and no "no major issues" comment naming the head came after it;
- pending: no review of the head commit yet. A review of an earlier head never counts.

``Linked issue``:

- success: the body closes (``Closes``/``Fixes #n``, GitHub ``closingIssuesReferences``) at
  least one open issue of this repository, and a branch named ``<type>/<n>-<slug>`` closes #n;
- success also when the pull request carries the ``no-issue`` label (a typo, a one-line CI fix);
- failure otherwise, including a pull request opened without an issue.

``dev green``: only the pull request that fixes a red ``dev`` may merge while ``dev`` is red.
A dev push run that is being re-run is not green until that attempt ends, whatever its earlier
attempt said, and a first attempt that is still running is skipped as before.

- success: the latest completed push CI run on ``dev`` passed; or the pull request carries the
  ``dev-red-fix`` label, at least one of that run's red jobs passes on its head (skipped is not
  passing) and the head adds no red;
- pending: ``dev`` is red and the pull request is not a fix (wait for ``dev`` to turn green),
  or a fix whose checks are still running;
- failure: a ``dev-red-fix`` pull request that adds a red check or makes none of dev's red pass;
- success also when a repository admin (the owner) put the ``dev-red-approved`` label on the pull
  request after seeing why ``dev`` must stay red (docs/delivery.md, step 7).

``Manifesto freeze``: ``MANIFESTO.md`` and ``MANIFESTO.ko.md`` are the owner's text, so no change
reaches ``dev`` by accident. A file counts when the pull request adds, removes, renames (either
name), modifies or changes the mode of it.

- success: the pull request touches neither file, or carries the ``manifesto-approved`` label;
- failure: it touches one and has no label. The label is added only after the
  owner's yes is recorded in the ledger, and never by the pull request's author. Adding it later
  turns the status green without a push.

In the merge queue the four statuses must also report on the queue's merge commit, or the
queue waits on them for good. ``--merge-group`` judges the pull request the queue ref names
(``gh-readonly-queue/dev/pr-<n>-<sha>``) exactly as on its head and sets the same verdicts on
the queue commit.

``--all`` lists open pull requests into ``dev`` and judges each one afterwards. When the
latest dev push run is green, it also sets ``dev green`` on each merge-queue head commit
into ``dev`` whose newest ``dev green`` is pending. An entry already success or failure is
left as it is, and this pass does not post the other two statuses on a queue commit. A pull
request that is no longer open at judging time (``state != "open"`` or ``merged``) is
skipped: one line is printed and nothing is posted. A merge that lands mid-sweep has just
closed its issue, and a red ``Linked issue #n is closed`` on that head would be stale.
A GitHub read that fails with a server error or a timeout is tried three times. If a
pull request's read still fails, nothing is posted for it, the run judges the rest, and
it exits failed naming those pull requests. A status is not posted again when the newest
row for that context already has the same state and description. The run URL is not
compared, so a later run of the same verdict does not add another row. A post that fails
logs gh's stderr, leaves that pull request's remaining statuses unposted, and the run
still judges the rest, including a queue ``dev green`` refresh.

    python3 scripts/ci/codex_review_gate.py --repo owner/name (--pr 123 | --all) [--dry-run]
    python3 scripts/ci/codex_review_gate.py --repo owner/name --merge-group <head_ref> --sha <sha>

It imports only the standard library: the workflow checks out this file alone and runs it with a bare
``python3``.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
import time
from dataclasses import dataclass
from typing import Any

CODEX_BOT = "chatgpt-codex-connector[bot]"
REVIEW_CONTEXT = "Codex review"
LINKED_CONTEXT = "Linked issue"
BLOCKING = frozenset({0, 1})
NO_ISSUE_LABEL = "no-issue"
DEV_CONTEXT = "dev green"
DEV_FIX_LABEL = "dev-red-fix"
DEV_APPROVED_LABEL = "dev-red-approved"
FREEZE_CONTEXT = "Manifesto freeze"
FREEZE_APPROVED_LABEL = "manifesto-approved"
FROZEN_PATHS = frozenset({"MANIFESTO.md", "MANIFESTO.ko.md"})
RED = frozenset({"failure", "cancelled", "timed_out", "action_required", "startup_failure"})
GATE_JOB = "Set merge gate statuses"
DESCRIPTION_LIMIT = 140  # GitHub rejects longer commit status descriptions
GH_TIMEOUT_S = 120  # one gh api call; the workflow job itself is capped at 10 minutes
_READ_ATTEMPTS = 3
_READ_WAIT_S = 2

_BADGE = re.compile(r"!\[P([0-3]) Badge\]")
_TITLE = re.compile(r"!\[P[0-3] Badge\][^\n]*?(?:</sub>)+\s*(.+?)\s*\*\*")
_STATE = re.compile(r"<!--\s*codex-review-state:v1\s*(\{.*?\})\s*-->", re.DOTALL)
_NO_MAJOR = re.compile(r"(?:\bno|n[’']t find any) major issues", re.IGNORECASE)
_BRANCH_ISSUE = re.compile(r"^[a-z]+/(\d+)-")
_QUEUE_REF = re.compile(r"^(?:refs/heads/)?gh-readonly-queue/[^/]+/pr-(\d+)-[0-9a-f]+$")
_HTTP_STATUS = re.compile(r"HTTP (\d{3})")


@dataclass(frozen=True)
class Status:
    state: str
    description: str


@dataclass(frozen=True)
class Finding:
    priority: int
    title: str


def _limit(text: str) -> str:
    return text if len(text) <= DESCRIPTION_LIMIT else text[: DESCRIPTION_LIMIT - 1] + "…"


def _is_bot(item: dict[str, Any]) -> bool:
    return (item.get("user") or {}).get("login") == CODEX_BOT


def finding_priority(body: str) -> int | None:
    match = _BADGE.search(body or "")
    return int(match.group(1)) if match else None


def finding_title(body: str) -> str:
    match = _TITLE.search(body or "")
    return match.group(1).strip() if match else "(untitled finding)"


def _findings(text: str) -> list[Finding]:
    return [Finding(int(m.group(1)), finding_title(text[m.start():])) for m in _BADGE.finditer(text)]


def review_findings(review: dict[str, Any], review_comments: list[dict[str, Any]]) -> list[Finding]:
    """Codex findings of the pull request ``review``: those in its body (Codex writes one there when it cannot
    attach it to a diff line), then its inline comments, oldest first. Replies are not findings."""
    inline = sorted((c for c in review_comments
                     if _is_bot(c) and not c.get("in_reply_to_id") and c.get("pull_request_review_id") == review["id"]),
                    key=lambda c: c["id"])
    return [f for text in [review.get("body") or "", *(c.get("body") or "" for c in inline)] for f in _findings(text)]


def _summary_state(issue_comments: list[dict[str, Any]]) -> dict[str, Any]:
    """``code_review`` of the bot's review-summary comment (it edits one comment per PR)."""
    for comment in issue_comments:
        if not _is_bot(comment):
            continue
        match = _STATE.search(comment.get("body") or "")
        if match:
            try:
                return (json.loads(match.group(1)).get("code_review") or {})
            except json.JSONDecodeError:
                return {}
    return {}


def _no_major_comments(head_sha: str, issue_comments: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Codex's clean reviews of the head: its "no major issues" comments that name the commit. Only the
    named commit ties one to the head; its time only orders it against reviews of that same head."""
    return [c for c in issue_comments
            if _is_bot(c) and _NO_MAJOR.search(c.get("body") or "") and head_sha[:7] in (c.get("body") or "")]


def review_status(
    head_sha: str,
    reviews: list[dict[str, Any]],
    review_comments: list[dict[str, Any]],
    issue_comments: list[dict[str, Any]],
) -> Status:
    short = head_sha[:7]
    newest = max((r for r in reviews if _is_bot(r) and r.get("commit_id") == head_sha),
                 key=lambda r: r["id"], default=None)
    clean = _no_major_comments(head_sha, issue_comments)
    findings: list[Finding] = []
    if newest is not None and not any(c["created_at"] > newest["submitted_at"] for c in clean):
        findings = review_findings(newest, review_comments)
        blocking = [f for f in findings if f.priority in BLOCKING]
        if blocking:
            return Status("failure", _limit(
                f"{len(blocking)} P0/P1 finding(s) on {short}; first: {blocking[0].title}"))
    state = _summary_state(issue_comments)
    reviewed = (
        newest is not None
        or (state.get("commit_sha") == head_sha and state.get("status") == "completed")
        or bool(clean)
    )
    if reviewed:
        minor = len(findings)
        tail = f"; {minor} P2/P3 finding(s)" if minor else ""
        return Status("success", _limit(f"Codex reviewed {short}: no P0/P1 findings{tail}"))
    if state.get("commit_sha") == head_sha and state.get("status") == "failed":
        return Status("pending", f"Codex could not review {short}; comment '@codex review'")
    return Status("pending", f"Waiting for the Codex review of {short}")


def linked_issue_status(repo: str, branch: str, closing: list[dict[str, Any]],
                        labels: frozenset[str] = frozenset()) -> Status:
    """``closing`` is GraphQL ``closingIssuesReferences.nodes``: number, state, repository."""
    if NO_ISSUE_LABEL in labels:
        return Status("success", f"'{NO_ISSUE_LABEL}' label: a trivial change without an issue")
    if not closing:
        return Status("failure", "No 'Closes #n': link an issue, or add the 'no-issue' label")
    same_repo = [c for c in closing
                 if ((c.get("repository") or {}).get("nameWithOwner") or "").lower() == repo.lower()]
    open_numbers = sorted(int(c["number"]) for c in same_repo if c.get("state") == "OPEN")
    if not open_numbers:
        if not same_repo:
            return Status("failure", f"'Closes' names no issue of {repo}")
        closed = ", ".join(f"#{c['number']}" for c in same_repo)
        return Status("failure", _limit(f"Linked issue {closed} is closed; link an open issue"))
    match = _BRANCH_ISSUE.match(branch or "")
    if match and int(match.group(1)) not in open_numbers:
        listed = ", ".join(f"#{n}" for n in open_numbers)
        return Status("failure", _limit(
            f"Branch {branch} names #{match.group(1)} but the PR closes {listed}"))
    return Status("success", _limit("Closes " + ", ".join(f"#{n}" for n in open_numbers)))


def freeze_status(files: list[dict[str, Any]], labels: frozenset[str]) -> Status:
    """``files`` is the ``pulls/{n}/files`` list. A rename away from a frozen path still touches it."""
    touched = sorted({name for f in files for name in (f.get("filename"), f.get("previous_filename"))
                      if name in FROZEN_PATHS})
    if not touched:
        return Status("success", "Manifesto files unchanged")
    names = ", ".join(touched)
    if FREEZE_APPROVED_LABEL in labels:
        return Status("success", _limit(f"{names} changed with the '{FREEZE_APPROVED_LABEL}' label"))
    return Status("failure", _limit(
        "Manifesto files are frozen: a change needs the owner's yes in the ledger and the"
        f" {FREEZE_APPROVED_LABEL} label"))


def dev_green_status(dev_run: dict[str, Any] | None, dev_red: frozenset[str],
                     labels: frozenset[str], head_checks: list[dict[str, Any]],
                     owner_approved: bool = False) -> Status:
    """``dev_run``: the push CI run on dev that decides this status (``conclusion``, ``head_sha``);
    ``dev_red``: its red job names; ``head_checks``: the head's check runs (``name``,
    ``status``, ``conclusion``); ``owner_approved``: an admin set ``dev-red-approved``."""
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
    added = sorted({c["name"] for c in checks if c.get("conclusion") in RED} - dev_red)
    if added:
        return Status("failure", _limit("Adds red: " + ", ".join(added)))
    if any(c.get("status") != "completed" for c in checks):
        return Status("pending", f"Waiting for this fix's checks; dev is red at {at}")
    fixed = sorted(dev_red & {c["name"] for c in checks if c.get("conclusion") == "success"})
    if not fixed:
        return Status("failure", _limit(f"Fixes none of dev's red at {at}: {reds}"))
    return Status("success", _limit("Fixes dev's red: " + ", ".join(fixed)))


def queue_pull_request(head_ref: str) -> int:
    """The pull request a merge-queue ref belongs to (the last one in the group)."""
    match = _QUEUE_REF.match(head_ref or "")
    if not match:
        raise ValueError(f"not a merge queue ref: {head_ref!r}")
    return int(match.group(1))


def _retryable(exc: subprocess.CalledProcessError | subprocess.TimeoutExpired) -> bool:
    if isinstance(exc, subprocess.TimeoutExpired):
        return True
    match = _HTTP_STATUS.search(exc.stderr or "")
    return match is not None and 500 <= int(match.group(1)) <= 599


def _call_gh(*args: str) -> str:
    return subprocess.run(
        ["gh", *args], check=True, capture_output=True, text=True, encoding="utf-8",
        timeout=GH_TIMEOUT_S).stdout


def _gh(*args: str) -> str:
    """A read. A 5xx or a timeout is tried three times. Writes do not come here."""
    for attempt in range(1, _READ_ATTEMPTS + 1):
        try:
            return _call_gh(*args)
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired) as exc:
            if attempt == _READ_ATTEMPTS or not _retryable(exc):
                raise
            time.sleep(_READ_WAIT_S)


def gh_json(path: str) -> Any:
    return json.loads(_gh("api", path))


def gh_list(path: str) -> list[dict[str, Any]]:
    out = _gh("api", "--paginate", path, "--jq", ".[]")
    return [json.loads(line) for line in out.splitlines() if line.strip()]


_CLOSING_QUERY = """
query($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      closingIssuesReferences(first: 50) {
        nodes { number state repository { nameWithOwner } }
      }
    }
  }
}
"""

_QUEUE_QUERY = """
query($owner: String!, $name: String!) {
  repository(owner: $owner, name: $name) {
    mergeQueue(branch: "dev") {
      entries(first: 100) {
        nodes {
          pullRequest { number }
          headCommit { oid }
        }
      }
    }
  }
}
"""


def queue_entries(repo: str) -> list[tuple[int, str]]:
    """Merge-queue entries into ``dev``: pull request number and head commit.

    ``mergeQueue`` is null when the branch has no queue. A head commit is null until
    GitHub has built the queue commit, and there is nothing to post on yet.
    """
    owner, name = repo.split("/", 1)
    data = json.loads(_gh("api", "graphql", "-f", f"query={_QUEUE_QUERY}",
                          "-f", f"owner={owner}", "-f", f"name={name}"))
    queue = data["data"]["repository"]["mergeQueue"]
    if queue is None:
        return []
    entries: list[tuple[int, str]] = []
    for node in queue["entries"]["nodes"]:
        commit = node["headCommit"]
        if commit is None:
            continue
        entries.append((int(node["pullRequest"]["number"]), commit["oid"]))
    return entries


def closing_references(repo: str, pr: int) -> list[dict[str, Any]]:
    owner, name = repo.split("/", 1)
    data = json.loads(_gh("api", "graphql", "-f", f"query={_CLOSING_QUERY}",
                          "-f", f"owner={owner}", "-f", f"name={name}", "-F", f"number={pr}"))
    pull = data["data"]["repository"]["pullRequest"]
    return pull["closingIssuesReferences"]["nodes"]


def _log_gh_failure(exc: subprocess.CalledProcessError | subprocess.TimeoutExpired) -> None:
    err = exc.stderr
    if isinstance(err, bytes):
        err = err.decode("utf-8", "replace")
    text = err or ""
    if text and not text.endswith("\n"):
        text += "\n"
    if text:
        print(text, file=sys.stderr, end="")


def latest_posted(repo: str, sha: str) -> dict[str, Status]:
    """The combined status is one row per context. The statuses list is every row ever
    posted, and a commit near GitHub's cap has hundreds of them.
    """
    out = _gh("api", f"repos/{repo}/commits/{sha}/status",
              "--jq", ".statuses[] | {context, state, description}")
    found: dict[str, Status] = {}
    for line in out.splitlines():
        if not line.strip():
            continue
        item = json.loads(line)
        found[item["context"]] = Status(item.get("state") or "", item.get("description") or "")
    return found


def post_status(repo: str, sha: str, context: str, status: Status, target_url: str) -> None:
    # One try. A retry would send this payload again after dev may have changed.
    _call_gh("api", "-X", "POST", f"repos/{repo}/statuses/{sha}",
             "-f", f"state={status.state}", "-f", f"context={context}",
             "-f", f"description={status.description}", "-f", f"target_url={target_url}")


def pick_dev_run(runs: list[dict[str, Any]]) -> dict[str, Any] | None:
    """The newest push run on dev that decides ``dev green``. ``runs`` is newest first."""
    for run in runs:
        attempt = int(run.get("run_attempt") or 1)
        if run.get("status") != "completed" and attempt > 1:
            return run
        if run.get("status") == "completed" and run.get("conclusion") not in ("cancelled", "skipped"):
            return run
    return None


def latest_dev_run(repo: str) -> tuple[dict[str, Any] | None, frozenset[str]]:
    run = pick_dev_run(gh_json(f"repos/{repo}/actions/workflows/ci.yml/runs"
                               "?branch=dev&event=push&per_page=20")["workflow_runs"])
    if run is None:
        return None, frozenset()
    if run.get("conclusion") == "success":
        # Job names are unused when the run succeeded.
        return run, frozenset()
    attempt = int(run.get("run_attempt") or 1)
    if run.get("status") != "completed" and attempt > 1:
        jobs = f"repos/{repo}/actions/runs/{run['id']}/attempts/{attempt - 1}/jobs"
    else:
        jobs = f"repos/{repo}/actions/runs/{run['id']}/jobs"
    out = _gh("api", "--paginate", f"{jobs}?per_page=100",
              "--jq", ".jobs[] | select(.conclusion != null) | [.name, .conclusion] | @tsv")
    red = {name for name, _, conclusion in (line.partition("\t") for line in out.splitlines())
           if conclusion in RED}
    return run, frozenset(red)


def owner_approved(repo: str, pr: int) -> bool:
    """The last actor who added ``dev-red-approved`` has admin permission on the repository."""
    out = _gh("api", "--paginate", f"repos/{repo}/issues/{pr}/events?per_page=100", "--jq",
              f'.[] | select(.event == "labeled" and .label.name == "{DEV_APPROVED_LABEL}") | .actor.login')
    actors = out.split()
    if not actors:
        return False
    permission = gh_json(f"repos/{repo}/collaborators/{actors[-1]}/permission")["permission"]
    return permission == "admin"


def newest_status_state(repo: str, sha: str, context: str) -> str | None:
    """The newest state of ``context`` on ``sha``. The statuses API returns newest first."""
    for item in gh_list(f"repos/{repo}/commits/{sha}/statuses?per_page=100"):
        if item.get("context") == context:
            return item.get("state")
    return None


def head_check_runs(repo: str, sha: str) -> list[dict[str, Any]]:
    out = _gh("api", "--paginate", f"repos/{repo}/commits/{sha}/check-runs?per_page=100",
              "--jq", ".check_runs[] | {name, status, conclusion}")
    return [json.loads(line) for line in out.splitlines() if line.strip()]


def fresh_dev_green(repo: str, labels: frozenset[str], checks: list[dict[str, Any]],
                    approved: bool) -> Status:
    """``dev green`` from a new read of dev's deciding push run, for the post that follows.

    A run that took its snapshot earlier must not post that snapshot over a newer one.
    """
    return dev_green_status(*latest_dev_run(repo), labels, checks, approved)


def refresh_pending_queue_dev_green(repo: str, dry_run: bool, target_url: str) -> list[int]:
    """Pending queue entries whose read failed. Their statuses are left as they were."""
    missed: list[int] = []
    for number, sha in queue_entries(repo):
        try:
            if newest_status_state(repo, sha, DEV_CONTEXT) != "pending":
                continue
            status = fresh_dev_green(repo, frozenset(), [], False)
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired) as exc:
            _log_gh_failure(exc)
            missed.append(number)
            continue
        print(f"#{number} {DEV_CONTEXT} @ {sha[:7]}: {status.state} - {status.description}")
        if dry_run:
            continue
        try:
            # The row above is pending, and this refresh runs only when dev is green,
            # so the status to post is a different state. No second read.
            post_status(repo, sha, DEV_CONTEXT, status, target_url)
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired) as exc:
            _log_gh_failure(exc)
            missed.append(number)
    return missed


def judge(
    repo: str, pr: int, dev: tuple[dict[str, Any] | None, frozenset[str]],
) -> tuple[
    dict[str, Any],
    dict[str, Status] | None,
    tuple[frozenset[str], list[dict[str, Any]], bool],
]:
    """The pull request, its four statuses, and the inputs of a fresh ``dev green`` write.

    Statuses are ``None`` when the pull request is no longer open. ``--all`` lists first. A
    pull request that merges before this fetch has just closed its issue; posting the
    resulting red on that head misleads anyone reading the checks. The third value is the
    label set, the head's check runs and whether an admin set ``dev-red-approved``.
    """
    pull = gh_json(f"repos/{repo}/pulls/{pr}")
    if pull.get("state") != "open" or pull.get("merged"):
        return pull, None, (frozenset(), [], False)
    head_sha = pull["head"]["sha"]
    labels = frozenset(label["name"] for label in pull["labels"])
    checks = head_check_runs(repo, head_sha)
    approved = DEV_APPROVED_LABEL in labels and owner_approved(repo, pr)
    return pull, {
        REVIEW_CONTEXT: review_status(
            head_sha,
            gh_list(f"repos/{repo}/pulls/{pr}/reviews?per_page=100"),
            gh_list(f"repos/{repo}/pulls/{pr}/comments?per_page=100"),
            gh_list(f"repos/{repo}/issues/{pr}/comments?per_page=100"),
        ),
        LINKED_CONTEXT: linked_issue_status(repo, pull["head"]["ref"], closing_references(repo, pr), labels),
        DEV_CONTEXT: dev_green_status(*dev, labels, checks, approved),
        FREEZE_CONTEXT: freeze_status(gh_list(f"repos/{repo}/pulls/{pr}/files?per_page=100"), labels),
    }, (labels, checks, approved)


def sweep_dev_green(repo: str, dry_run: bool, target_url: str) -> list[int]:
    """``dev green`` on every open pull request into dev, after a dev push run finished: the one
    status that run changes. The pull request's own events judge the other three. The listed pull
    request carries its head and labels, so a green dev costs two reads a pull request: the
    posted statuses and the fresh reading of dev the write uses. The pull requests whose read or
    post failed are returned."""
    missed: list[int] = []
    for pull in gh_list(f"repos/{repo}/pulls?state=open&base=dev&per_page=100"):
        number, sha = pull["number"], pull["head"]["sha"]
        labels = frozenset(label["name"] for label in pull["labels"])
        try:
            posted = {} if dry_run else latest_posted(repo, sha)
            dev = latest_dev_run(repo)
            run = dev[0]
            red = run is not None and run.get("conclusion") != "success"
            checks = head_check_runs(repo, sha) if red and DEV_FIX_LABEL in labels else []
            approved = red and DEV_APPROVED_LABEL in labels and owner_approved(repo, number)
            status = dev_green_status(*dev, labels, checks, approved)
            print(f"#{number} {DEV_CONTEXT} @ {sha[:7]}: {status.state} - {status.description}")
            if not dry_run and posted.get(DEV_CONTEXT) != status:
                post_status(repo, sha, DEV_CONTEXT, status, target_url or pull["html_url"])
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired) as exc:
            _log_gh_failure(exc)
            missed.append(number)
    return missed


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Set the merge gate statuses.")
    parser.add_argument("--repo", required=True)
    which = parser.add_mutually_exclusive_group(required=True)
    which.add_argument("--pr", type=int)
    which.add_argument("--all", action="store_true",
                       help="dev green on open pull requests into dev, and on pending queue entries when dev is green.")
    which.add_argument("--merge-group", metavar="HEAD_REF", help="A merge queue ref; needs --sha.")
    parser.add_argument("--sha", help="The merge queue commit to set the statuses on.")
    parser.add_argument("--target-url", default="")
    parser.add_argument("--dry-run", action="store_true", help="Print the statuses, post nothing.")
    args = parser.parse_args(argv)

    if args.merge_group and not args.sha:
        parser.error("--merge-group needs --sha")
    # The reads every pull request of the run needs: a failure judges none, and gh's own words say why.
    try:
        if args.all:
            missed = sweep_dev_green(args.repo, args.dry_run, args.target_url)
            run, _red = latest_dev_run(args.repo)
            if run is not None and run.get("conclusion") == "success":
                missed.extend(refresh_pending_queue_dev_green(args.repo, args.dry_run, args.target_url))
            return _ended(missed)
        numbers = [queue_pull_request(args.merge_group)] if args.merge_group else [args.pr]
        dev = latest_dev_run(args.repo)
    except (subprocess.CalledProcessError, subprocess.TimeoutExpired) as exc:
        _log_gh_failure(exc)
        print("Could not read the open pull requests or dev's CI runs; judged none")
        return 1
    missed: list[int] = []
    for number in numbers:
        posted: dict[str, Status] = {}
        try:
            pull, statuses, facts = judge(args.repo, number, dev)
            if statuses is not None:
                labels, checks, approved = facts
                if not args.dry_run:
                    sha = args.sha if args.merge_group else pull["head"]["sha"]
                    posted = latest_posted(args.repo, sha)
                # This is the reading the write uses. A failure here posts nothing.
                statuses[DEV_CONTEXT] = fresh_dev_green(args.repo, labels, checks, approved)
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired) as exc:
            _log_gh_failure(exc)
            missed.append(number)
            continue
        if statuses is None:
            print(f"#{number} skipped: pull request is no longer open")
            continue
        target_sha = args.sha if args.merge_group else pull["head"]["sha"]
        # dev green goes out with the reading just taken, before the other posts.
        contexts = (DEV_CONTEXT, *(c for c in statuses if c != DEV_CONTEXT))
        for context in contexts:
            status = statuses[context]
            print(f"#{number} {context} @ {target_sha[:7]}: {status.state} - {status.description}")
            if args.dry_run or posted.get(context) == status:
                continue
            try:
                post_status(args.repo, target_sha, context, status,
                            args.target_url or pull["html_url"])
            except (subprocess.CalledProcessError, subprocess.TimeoutExpired) as exc:
                _log_gh_failure(exc)
                missed.append(number)
                break
    return _ended(missed)


def _ended(missed: list[int]) -> int:
    if missed:
        names = ", ".join(f"#{number}" for number in dict.fromkeys(missed))
        print(f"Could not judge {names}")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
