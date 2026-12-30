"""Behavior tests for the merge gates in scripts/ci/codex_review_gate.py.

Regression for #55 and #57, merged with Codex P1 findings on their head commits.
Regression for #180: a pull request that merges during the ``--all`` sweep gets no status.
Regression for #1314: a clean second review of the same head clears the first review's P1.
Regression for #1347: a P1 that Codex writes into the review body, not an inline comment, fails the gate.
Regression for #1572: a failed dev push that is being re-run stays red, and a first attempt still running does not.
Regression for #1677: an older reading of dev does not overwrite a newer one on the same commit.
Regression for #1686: a 502 is tried again, and one pull request's failed read does not end the run.
Regression for #195: a pull request that touches MANIFESTO.md or MANIFESTO.ko.md needs the approval label.
Regression for #595: ARCHITECTURE.md and ARCHITECTURE.ko.md are frozen behind their own label.
Regression for #451: a failed read of the open pull requests or of dev's runs says gh's error and judges none,
and a dev push sweep sets dev green alone, from the open-list read.
Regression for #2952: a "Declined: <reason>" answer from a maintainer clears that one inline finding.
Regression for #83: an unchanged status is not posted again, a failed post logs gh's stderr,
and one failure does not stop the other pull requests.
"""

import importlib.util
import json
import subprocess
import sys
import types
from pathlib import Path
from typing import Any

import pytest

SCRIPT = Path(__file__).resolve().parents[2] / "scripts" / "ci" / "codex_review_gate.py"
_spec = importlib.util.spec_from_file_location("codex_review_gate", SCRIPT)
assert _spec and _spec.loader
gate = importlib.util.module_from_spec(_spec)
sys.modules[_spec.name] = gate
_spec.loader.exec_module(gate)

BOT = {"login": "chatgpt-codex-connector[bot]"}
OLD = "bbdcc5d8324516b0b551d46dbb9d754b12c32030"
HEAD = "0e96e7e854b120cec9926e79377afa2ad002e0ff"
REPO = "lina-system/lina"


def _badge(priority: int, title: str) -> str:
    return (f"**<sub><sub>![P{priority} Badge](https://img.shields.io/badge/P{priority}-orange"
            f"?style=flat)</sub></sub>  {title}**\n\nDetails.\n\nUseful? React with 👍 / 👎.\n\n"
            "<!-- codex-code-review-finding:v1 -->")


def _review(commit: str, rid: int = 1) -> dict[str, Any]:
    return {"id": rid, "user": BOT, "commit_id": commit, "state": "COMMENTED",
            "submitted_at": "2026-12-01T09:25:59Z",
            "body": "<!-- codex-review-receipt:v1 -->\n### 💡 Codex Review"}


def _finding(cid: int, commit: str, priority: int, title: str, review: int = 1) -> dict[str, Any]:
    return {"id": cid, "user": BOT, "commit_id": HEAD, "original_commit_id": commit,
            "pull_request_review_id": review,
            "path": "plugins/memory/honcho/client.py", "line": 10, "body": _badge(priority, title)}


def _no_major(commit: str, created: str = "2026-12-01T09:36:00Z") -> dict[str, Any]:
    return {"id": 4, "user": BOT, "created_at": created, "updated_at": created,
            "body": f"Codex Review: Didn't find any major issues. Bravo.\n\n**Reviewed commit:** `{commit[:10]}`"}


def _summary(commit: str, status: str = "completed", findings: bool = False) -> dict[str, Any]:
    flag = str(findings).lower()
    state = (f'{{"code_review":{{"commit_sha":"{commit}","has_any_findings":{flag},'
             f'"has_unresolved_findings":{flag},"status":"{status}"}}}}')
    return {"id": 9, "user": BOT, "body": f"<!-- codex-pull-request-review-summary -->\n"
            f"<!-- codex-review-state:v1 {state} -->\n## Codex Review Summary"}


CASES = {
    "no review": ([], [], [], "pending"),
    "review only on an earlier head": (
        [_review(OLD)], [_finding(5, OLD, 1, "Flush buffered messages")], [_summary(OLD)], "pending"),
    "clean review summary on the new head": (
        [_review(OLD)], [_finding(5, OLD, 1, "Flush buffered messages")], [_summary(HEAD)], "success"),
    "completed head summary with an older P2": (
        [], [_finding(5, OLD, 2, "Minor")], [_summary(HEAD, findings=True)], "success"),
    "completed head summary with an older P2 and a head P1": (
        [_review(OLD), _review(HEAD, rid=2)],
        [_finding(5, OLD, 2, "Minor"), _finding(6, HEAD, 1, "Gate attribution", review=2)],
        [_summary(HEAD, findings=True)], "failure"),
    "older P2 without a summary for the head": (
        [], [_finding(5, OLD, 2, "Minor")], [_summary(OLD, findings=True)], "pending"),
    "P1 on the head": (
        [_review(HEAD)], [_finding(7, HEAD, 2, "Minor"), _finding(6, HEAD, 1, "Gate attribution")],
        [_summary(HEAD, findings=True)], "failure"),
    "P1 only in the body of the head's review": (
        [{**_review(HEAD), "body": "<!-- codex-code-review-finding:v1 -->\n### 💡 Codex Review\n\n"
          "https://github.com/lina-system/lina/blob/0e96e7e/gone.py#L1-L2\n" + _badge(1, "Keep the deleted cases")}],
        [], [_summary(HEAD, findings=True)], "failure"),
    "P2 only on the head": (
        [_review(HEAD)], [_finding(6, HEAD, 2, "Preserve driver resolution")],
        [_summary(HEAD, findings=True)], "success"),
    "first review P1, second review of the same head clean": (
        [_review(HEAD)], [_finding(6, HEAD, 1, "Gate attribution")],
        [_summary(HEAD, findings=True), _no_major(HEAD)], "success"),
    "no major issues comment naming the head": (
        [], [], [{"id": 3, "user": BOT, "updated_at": "2026-11-02T02:00:00Z",
                  "body": f"Codex Review: Didn't find any major issues (reviewed {HEAD[:10]})."}], "success"),
}


@pytest.mark.parametrize("reviews,comments,issue_comments,expected", CASES.values(), ids=CASES.keys())
def test_review_status(reviews, comments, issue_comments, expected):
    status = gate.review_status(HEAD, reviews, comments, issue_comments)
    assert status.state == expected
    assert len(status.description) <= gate.DESCRIPTION_LIMIT


def test_failure_counts_blocking_findings_and_names_the_first():
    reviews, comments, issue_comments, _ = CASES["P1 on the head"]
    comments = [*comments, _finding(8, HEAD, 0, "Second blocker")]
    status = gate.review_status(HEAD, reviews, comments, issue_comments)
    assert status.description == "2 P0/P1 finding(s) on 0e96e7e; first: Gate attribution"


def _answer(to: int, body: str, association: str = "MEMBER") -> dict[str, Any]:
    return {"id": 100 + to, "user": {"login": "someone"}, "author_association": association,
            "in_reply_to_id": to, "pull_request_review_id": 50, "body": body}


REASON = "Declined: the double-encoded form never reaches this call, and the rule would hide ordinary code."
P1 = _finding(6, HEAD, 1, "Gate attribution")
DECLINES = {
    "owner": ([P1, _answer(6, REASON, "OWNER")], "success"),
    "member": ([P1, _answer(6, REASON)], "success"),
    "collaborator": ([P1, _answer(6, REASON, "COLLABORATOR")], "success"),
    "any case, reason on the next line": ([P1, _answer(6, "declined:\n\n일상 대화를 가린다")], "success"),
    "P0": ([_finding(6, HEAD, 0, "Blocker"), _answer(6, REASON)], "success"),
    "contributor": ([P1, _answer(6, REASON, "CONTRIBUTOR")], "failure"),
    "stranger": ([P1, _answer(6, REASON, "NONE")], "failure"),
    "no association": ([P1, {**_answer(6, REASON), "author_association": None}], "failure"),
    "no reason": ([P1, _answer(6, "Declined:")], "failure"),
    "blank reason": ([P1, _answer(6, "Declined:  \n ")], "failure"),
    "reason without a word": ([P1, _answer(6, "Declined: ...")], "failure"),
    "word later in the answer": ([P1, _answer(6, "Not Declined: still open")], "failure"),
    "ordinary answer": ([P1, _answer(6, "Fixed in abc1234.")], "failure"),
    "not an answer": ([P1, {**_answer(6, REASON), "in_reply_to_id": None}], "failure"),
    "answer to another finding": ([P1, _finding(7, HEAD, 2, "Minor"), _answer(7, REASON)], "failure"),
}


@pytest.mark.parametrize("comments,expected", DECLINES.values(), ids=DECLINES.keys())
def test_only_a_maintainers_reason_declines_an_inline_finding(comments, expected):
    status = gate.review_status(HEAD, [_review(HEAD)], comments, [_summary(HEAD, findings=True)])
    assert status.state == expected
    assert len(status.description) <= gate.DESCRIPTION_LIMIT


def test_declining_one_of_two_findings_leaves_the_other_blocking():
    comments = [P1, _finding(8, HEAD, 1, "Second blocker"), _answer(6, REASON)]
    status = gate.review_status(HEAD, [_review(HEAD)], comments, [])
    assert status == gate.Status("failure", "1 P0/P1 finding(s) on 0e96e7e; first: Second blocker")
    status = gate.review_status(HEAD, [_review(HEAD)], [*comments, _answer(8, REASON)], [])
    assert status == gate.Status("success", "Automated review passed on 0e96e7e: no P0/P1 findings left; 2 declined")


def test_a_declined_inline_finding_does_not_clear_the_review_body():
    review = {**_review(HEAD), "body": _badge(1, "Keep the deleted cases")}
    status = gate.review_status(HEAD, [review], [P1, _answer(6, REASON)], [])
    assert status == gate.Status("failure", "1 P0/P1 finding(s) on 0e96e7e; first: Keep the deleted cases")


def test_a_finding_raised_again_on_a_new_review_needs_its_own_answer():
    comments = [_finding(6, OLD, 1, "Gate attribution"), _answer(6, REASON),
                _finding(9, HEAD, 1, "Gate attribution", review=2)]
    assert gate.review_status(HEAD, [_review(OLD), _review(HEAD, rid=2)], comments, []).state == "failure"


def test_no_major_issues_comment_older_than_the_head_does_not_count():
    old = [{"id": 3, "user": BOT, "updated_at": "2026-11-01T00:00:00Z",
            "body": "Codex Review: Didn't find any major issues."}]
    assert gate.review_status(HEAD, [], [], old).state == "pending"


def test_a_clean_comment_newer_than_the_head_does_not_pass_an_unreviewed_head(monkeypatch):
    # A commit made before the previous head's review finished and pushed after it has an older
    # committer date than that clean comment, though Codex never looked at it. Judged end to end,
    # with the head's commit date available, the time must not count as a review.
    pull = {"number": 101, "state": "open", "merged": False,
            "head": {"sha": HEAD, "ref": "ci/61-delivery-procedure"}, "labels": [],
            "html_url": "https://github.com/lina-system/lina/pull/101"}
    clean = {"id": 3, "user": BOT, "updated_at": "2026-11-02T02:00:00Z",
             "body": "Codex Review: Didn't find any major issues. Keep them coming!"}
    closing = {"data": {"repository": {"pullRequest": {"closingIssuesReferences": {"nodes": [
        {"number": 61, "state": "OPEN", "repository": {"nameWithOwner": REPO}}]}}}}}

    def fake_gh(*args: str) -> str:
        path = next((a for a in args if a.startswith("repos/") or a == "graphql"), "")
        if path == "graphql":
            return json.dumps(closing)
        if path == f"repos/{REPO}/pulls/101":
            return json.dumps(pull)
        if path == f"repos/{REPO}/commits/{HEAD}":
            return json.dumps({"commit": {"committer": {"date": "2026-11-02T01:30:00Z"}}})
        if path.startswith(f"repos/{REPO}/issues/101/comments"):
            return json.dumps(clean) + "\n"
        return ""

    monkeypatch.setattr(gate, "_call_gh", fake_gh)
    _, statuses, _facts = gate.judge(REPO, 101, ({"conclusion": "success", "head_sha": "d" * 40}, frozenset()), trunk="dev")
    assert statuses[gate.REVIEW_CONTEXT].state == "pending"


def test_comments_from_other_authors_never_count():
    human = {"login": "thisisjun786"}
    reviews = [{**_review(HEAD), "user": human}]
    comments = [{**_finding(6, HEAD, 1, "Not Codex"), "user": human}]
    issue_comments = [{**_summary(HEAD), "user": human}]
    assert gate.review_status(HEAD, reviews, comments, issue_comments).state == "pending"


def test_failed_codex_review_stays_pending():
    status = gate.review_status(HEAD, [], [], [_summary(HEAD, status="failed", findings=True)])
    assert status.state == "pending" and "re-request review" in status.description


def _issue(number: int, state: str = "OPEN", repo: str = REPO) -> dict[str, Any]:
    return {"number": number, "state": state, "repository": {"nameWithOwner": repo}}


LINKED = {
    "no Closes": ("feat/14-honcho-adapter", [], "failure"),
    "closed issue": ("feat/14-honcho-adapter", [_issue(14, "CLOSED")], "failure"),
    "issue of another repository": ("feat/14-honcho-adapter", [_issue(14, repo="lina-system/lina-app")],
                                    "failure"),
    "branch number not closed": ("feat/14-honcho-adapter", [_issue(15)], "failure"),
    "linked": ("feat/14-honcho-adapter", [_issue(14)], "success"),
    "several issues, branch names one": ("fix/14-x", [_issue(15), _issue(14)], "success"),
    "branch without a number": ("ci/merge-gates", [_issue(61)], "success"),
}


def test_no_issue_label_passes_without_an_issue():
    status = gate.linked_issue_status(REPO, "fix/typo", [], frozenset({"no-issue", "bug"}))
    assert status.state == "success"
    assert gate.linked_issue_status(REPO, "fix/typo", [], frozenset({"bug"})).state == "failure"


@pytest.mark.parametrize("branch,closing,expected", LINKED.values(), ids=LINKED.keys())
def test_linked_issue_status(branch, closing, expected):
    status = gate.linked_issue_status(REPO, branch, closing)
    assert status.state == expected
    assert len(status.description) <= gate.DESCRIPTION_LIMIT


DEV_GREEN = {"conclusion": "success", "head_sha": "df74379616710654957481dda9035122cad73760"}
DEV_RED = {"conclusion": "failure", "head_sha": "df74379616710654957481dda9035122cad73760"}
RED_JOBS = frozenset({"Prune check", "Python tests (macOS)"})


def _check(name: str, conclusion: str | None = "success", status: str = "completed") -> dict[str, Any]:
    return {"name": name, "status": status, "conclusion": conclusion}


FIX = frozenset({"dev-red-fix"})
DEV = {
    "dev green": (DEV_GREEN, frozenset(), frozenset(), [], "success"),
    "dev red, not a fix: wait": (DEV_RED, RED_JOBS, frozenset({"bug"}), [_check("Lint")], "pending"),
    "main fix removes a red": (DEV_RED, RED_JOBS, frozenset({"main-red-fix"}), [_check("Prune check")], "success"),
    "fix removes a red, adds none": (DEV_RED, RED_JOBS, FIX, [
        _check("Prune check"), _check("Python tests (macOS)", "failure"), _check("Lint"),
        _check("Set merge gate statuses", None, "in_progress")], "success"),
    "fix adds a red": (DEV_RED, RED_JOBS, FIX, [_check("Prune check"), _check("Lint", "failure")], "failure"),
    "fix removes nothing": (DEV_RED, RED_JOBS, FIX, [
        _check("Prune check", "failure"), _check("Python tests (macOS)", "failure")], "failure"),
    "fix still running": (DEV_RED, RED_JOBS, FIX, [_check("Prune check", None, "in_progress")], "pending"),
    "fix only skips dev's red": (DEV_RED, RED_JOBS, FIX, [
        _check("Prune check", "skipped"), _check("Python tests (macOS)", "skipped"), _check("Lint")], "failure"),
    "no completed dev run": (None, frozenset(), frozenset(), [], "pending"),
}


def test_owner_approval_is_the_only_way_over_a_red_dev():
    labels = frozenset({"dev-red-approved"})
    assert gate.dev_green_status(DEV_RED, RED_JOBS, labels, [], owner_approved=True, trunk="dev").state == "success"
    assert gate.dev_green_status(DEV_RED, RED_JOBS, labels, [], owner_approved=False, trunk="dev").state == "pending"
    assert gate.dev_green_status(DEV_RED, RED_JOBS, frozenset(), [], owner_approved=True, trunk="dev").state == "pending"


@pytest.mark.parametrize("run,red,labels,checks,expected", DEV.values(), ids=DEV.keys())
def test_dev_green_status(run, red, labels, checks, expected):
    status = gate.dev_green_status(run, red, labels, checks, trunk="dev")
    assert status.state == expected
    assert len(status.description) <= gate.DESCRIPTION_LIMIT


@pytest.mark.parametrize("old,new,extra,expected", [
    ({}, {}, [], "success"),
    ({"conclusion": "failure"}, {}, [], "failure"),
    ({"conclusion": "timed_out"}, {}, [], "failure"),
    ({}, {"conclusion": "skipped"}, [], "failure"),
    ({}, {"head_sha": OLD}, [], "failure"),
    ({}, {"name": "Another review"}, [], "failure"),
    ({}, {"app_id": 42}, [], "failure"),
    ({}, {"completed_at": None}, [], "failure"),
    ({"completed_at": None}, {}, [], "failure"),
    ({"completed_at": "2026-12-27T17:33:20Z"}, {}, [], "failure"),
    ({"completed_at": "2026-12-27T17:34:00Z"}, {}, [], "failure"),
    ({}, {"started_at": "2026-12-27T17:20:00Z"}, [], "failure"),
    ({}, {}, [_check("Build", "failure")], "failure"),
    ({}, {}, [_check("Review / Automated review", None, "in_progress")], "pending"),
])
def test_repair_requires_a_later_success_for_the_cancelled_check(old, new, extra, expected):
    review = dict(_check("Review / Automated review"), head_sha=HEAD, app_id=15368)
    cancelled = dict(review, conclusion="cancelled", started_at="2026-12-27T17:30:43Z", completed_at="2026-12-27T17:30:44Z")
    passed = dict(review, started_at="2026-12-27T17:31:00Z", completed_at="2026-12-27T17:33:20Z")
    checks = [_check("Lint"), cancelled | old, passed | new, *extra]
    for order in (checks, checks[::-1]):
        status = gate.dev_green_status(DEV_RED, frozenset({"Lint"}), frozenset({"main-red-fix"}), order, trunk="main")
        assert status.state == expected


@pytest.mark.parametrize("result", ["failure", "cancelled"])
def test_a_conflicting_result_cannot_prove_the_red_job_was_fixed(result):
    lint = dict(_check("Lint"), head_sha=HEAD, app_id=15368)
    passed = dict(lint, started_at="2026-12-27T17:30:00Z", completed_at="2026-12-27T17:31:00Z")
    blocked = dict(lint, conclusion=result, started_at="2026-12-27T17:32:00Z", completed_at="2026-12-27T17:33:00Z")
    status = gate.dev_green_status(DEV_RED, frozenset({"Lint"}), frozenset({"main-red-fix"}), [blocked, passed], trunk="main")
    assert status.state == "failure"


def _run(conclusion: str | None, status: str = "completed", sha: str = "a" * 40) -> dict[str, Any]:
    return {"id": 1, "status": status, "conclusion": conclusion, "head_sha": sha}


def test_dev_state_skips_runs_cancelled_by_a_newer_push():
    # Pushes that land seconds apart cancel each other's CI in one concurrency group; the
    # cancelled run is no verdict on dev, so the newest finished run with one decides.
    runs = [_run("cancelled", sha="c" * 40), _run("cancelled", sha="b" * 40), _run("success")]
    assert gate.pick_dev_run(runs)["head_sha"] == "a" * 40
    assert gate.pick_dev_run([_run("cancelled"), _run("failure", sha="f" * 40)])["conclusion"] == "failure"
    assert gate.pick_dev_run([_run("cancelled"), _run("skipped")]) is None


def test_a_failed_dev_push_being_rerun_stays_red_and_a_first_attempt_does_not(monkeypatch):
    green = _run("success", sha="2" * 40)
    green["id"] = 4
    rerun = {"id": 5, "status": "in_progress", "conclusion": None, "run_attempt": 2,
             "head_sha": "6" * 40}
    fresh = {"id": 6, "status": "in_progress", "conclusion": None, "run_attempt": 1,
             "head_sha": "1" * 40}
    rows: list[dict[str, Any]] = []

    def fake_json(path: str):
        if "workflows/ci.yml/runs" not in path:
            raise AssertionError(path)
        found = rows
        if "status=completed" in path:
            found = [run for run in rows if run.get("status") == "completed"]
        return {"workflow_runs": found}

    def fake_gh(*args: str) -> str:
        path = next(arg for arg in args if arg.startswith("repos/"))
        if "/attempts/1/jobs" in path:
            return "Python tests (macOS)\tfailure\n"
        if "/jobs?" in path:
            return ""
        raise AssertionError(args)

    monkeypatch.setattr(gate, "gh_json", fake_json)
    monkeypatch.setattr(gate, "_call_gh", fake_gh)

    rows[:] = [rerun, green]
    run, red = gate.latest_dev_run(REPO, "dev")
    status = gate.dev_green_status(run, red, frozenset(), [], trunk="dev")
    assert run["id"] == rerun["id"]
    assert status.state == "pending"
    assert red == frozenset({"Python tests (macOS)"})
    assert "Python tests (macOS)" in status.description

    rows[:] = [fresh, green]
    run, _red = gate.latest_dev_run(REPO, "dev")
    assert run["head_sha"] == green["head_sha"]
    assert gate.dev_green_status(run, _red, frozenset(), [], trunk="dev").state == "success"


def test_a_rerun_of_a_green_dev_push_is_not_green(monkeypatch):
    older = _run("success", sha="2" * 40)
    older["id"] = 4
    rerun = {"id": 8, "status": "in_progress", "conclusion": None, "run_attempt": 2,
             "head_sha": "a" * 40}
    rows = [rerun, older]

    def fake_json(path: str):
        if "workflows/ci.yml/runs" not in path:
            raise AssertionError(path)
        found = rows
        if "status=completed" in path:
            found = [run for run in rows if run.get("status") == "completed"]
        return {"workflow_runs": found}

    def fake_gh(*args: str) -> str:
        path = next(arg for arg in args if arg.startswith("repos/"))
        if "/attempts/1/jobs" in path:
            return "Lint\tsuccess\n"
        if "/jobs?" in path:
            return ""
        raise AssertionError(args)

    monkeypatch.setattr(gate, "gh_json", fake_json)
    monkeypatch.setattr(gate, "_call_gh", fake_gh)
    run, red = gate.latest_dev_run(REPO, "dev")
    assert run["id"] == rerun["id"]
    assert red == frozenset()
    assert gate.dev_green_status(run, red, frozenset(), [], trunk="dev").state == "pending"
    fix = gate.dev_green_status(run, red, frozenset({"dev-red-fix"}), [_check("Lint")], trunk="dev")
    assert fix.state == "failure"


MAIN_HEAD = "7" * 40


def _former_push(**changes: Any) -> dict[str, Any]:
    """The passed CI push run of dev at the commit main's head is after the rename."""
    return {"id": 9, "run_number": 5, "status": "completed", "conclusion": "success", "run_attempt": 1,
            "event": "push", "head_branch": "dev", "head_sha": MAIN_HEAD, "path": ".github/workflows/ci.yml",
            "repository": {"full_name": REPO}, "head_repository": {"full_name": REPO}, **changes}


def _bridge_api(monkeypatch, *, main_pushes: dict[str, Any] | None = None, default: str = "main",
                ref: dict[str, Any] | None = None, former: list[dict[str, Any]] | None = None) -> list[str]:
    reads: list[str] = []
    answers = {
        f"repos/{REPO}/actions/workflows/ci.yml/runs?branch=main&event=push&per_page=20":
            main_pushes if main_pushes is not None else {"total_count": 0, "workflow_runs": []},
        f"repos/{REPO}/actions/workflows/quick.yml/runs?branch=main&event=push&per_page=20":
            {"workflow_runs": [_run("success")]},
        f"repos/{REPO}/actions/runs/3/attempts/1/jobs?per_page=1": {"total_count": 0},
        **{f"repos/{REPO}/actions/workflows/{name}.yml/runs?branch=main&event=workflow_dispatch&per_page=20":
           {"total_count": 0, "workflow_runs": []} for name in ("ci", "quick")},
        f"repos/{REPO}": {"default_branch": default},
        f"repos/{REPO}/git/ref/heads/main": {"object": ref if ref is not None else {"type": "commit", "sha": MAIN_HEAD}},
        f"repos/{REPO}/actions/workflows/ci.yml/runs?branch=dev&event=push&head_sha={MAIN_HEAD}&per_page=100":
            {"workflow_runs": former if former is not None else [_former_push()]},
    }

    def fake_json(path: str) -> Any:
        reads.append(path)
        return answers[path]

    def no_jobs(*args: str) -> str:
        raise AssertionError(args)

    monkeypatch.setattr(gate, "gh_json", fake_json)
    monkeypatch.setattr(gate, "_call_gh", no_jobs)
    return reads


def test_main_without_any_push_run_takes_the_passed_dev_push_at_its_exact_head(monkeypatch):
    """Right after the rename main has no push run; dev's passed push on main's head stands in, or no PR could merge."""
    _bridge_api(monkeypatch)
    run, red = gate.latest_dev_run(REPO, "main")
    assert run == _former_push() and red == frozenset()
    status = gate.dev_green_status(run, red, frozenset(), [], trunk="main")
    assert status == gate.Status("success", f"main push CI is green at {MAIN_HEAD[:7]}")


@pytest.mark.parametrize("setup", [
    {"former": []},
    {"former": [_former_push(head_sha="8" * 40)]},
    {"former": [_former_push(head_branch="main")]},
    {"former": [_former_push(head_branch="feature/1-x")]},
    {"former": [_former_push(status="in_progress", conclusion=None)]},
    {"former": [_former_push(status="in_progress", conclusion=None, run_attempt=2)]},
    {"former": [_former_push(conclusion="failure")]},
    {"former": [_former_push(conclusion="cancelled")]},
    {"former": [_former_push(conclusion="skipped")]},
    {"former": [_former_push(event="workflow_dispatch")]},
    {"former": [_former_push(path=".github/workflows/release.yml")]},
    {"former": [_former_push(head_repository={"full_name": "someone/lina"})]},
    {"former": [_former_push(repository={"full_name": "someone/lina"})]},
    {"former": [_former_push(), _former_push(id=10, run_number=6, conclusion="failure")]},
    {"former": [_former_push(), _former_push(id=10, run_number=6, head_sha="8" * 40)]},
    {"default": "dev"},
    {"ref": {"type": "tag", "sha": MAIN_HEAD}},
    {"ref": {"type": "commit", "sha": ""}},
], ids=["absent", "other commit", "old branch mismatch: main", "old branch mismatch: feature", "in progress",
        "rerun in progress", "red", "cancelled", "skipped", "not a push", "other workflow", "fork head",
        "other repository", "a red run beside", "a mismatching run beside", "default is not main", "ref is no commit",
        "ref has no sha"])
def test_the_former_dev_push_never_passes_main_on_any_doubt(monkeypatch, setup):
    _bridge_api(monkeypatch, **setup)
    run, red = gate.latest_dev_run(REPO, "main")
    assert (run, red) == (None, frozenset())
    assert gate.dev_green_status(run, red, frozenset(), [], trunk="main").state == "pending"


@pytest.mark.parametrize("pushes", [
    {"total_count": 1, "workflow_runs": [{"id": 3, "status": "in_progress", "conclusion": None, "run_attempt": 1,
                                          "head_sha": MAIN_HEAD}]},
    {"total_count": 1, "workflow_runs": [{"id": 3, "status": "completed", "conclusion": "cancelled",
                                          "head_sha": MAIN_HEAD}]},
    {"total_count": 1, "workflow_runs": []},
    {"workflow_runs": []},
], ids=["running", "cancelled", "count without a page", "no count"])
def test_any_main_push_run_ends_the_bridge(monkeypatch, pushes):
    """Once main has a push run of its own, dev's runs never decide main green again."""
    reads = _bridge_api(monkeypatch, main_pushes=pushes)
    run, red = gate.latest_dev_run(REPO, "main")
    assert (run, red) == (None, frozenset())
    runs = f"repos/{REPO}/actions/workflows/{{}}.yml/runs?branch=main&event={{}}&per_page=20"
    expected = [runs.format("ci", "push"), runs.format("ci", "workflow_dispatch")]
    if any(run["conclusion"] == "cancelled" for run in pushes["workflow_runs"]):
        expected.append(f"repos/{REPO}/actions/runs/3/attempts/1/jobs?per_page=1")
    assert reads == expected + [runs.format("quick", "push"), runs.format("quick", "workflow_dispatch")]


@pytest.mark.parametrize("workflow", ["ci", "quick"])
@pytest.mark.parametrize("pushed,started,number,expected", [
    ("success", "failure", 6, "failure"),
    ("failure", "success", 6, "success"),
    ("success", "failure", 4, "success"),
    ("failure", "success", 4, "failure"),
    (None, "failure", 6, "failure"),
])
def test_a_run_started_on_main_decides_like_a_push(monkeypatch, workflow, pushed, started, number, expected):
    """main_tip.py starts a run when the push has none. Its failure must not hide behind an older green push."""
    def get(path):
        if f"/{workflow}.yml/" not in path:
            return {"workflow_runs": [] if "event=workflow_dispatch" in path else [dict(_run("success"), run_number=5)]}
        verdict, count = (started, number) if "event=workflow_dispatch" in path else (pushed, 5)
        run = dict(_run(verdict, "completed" if verdict else "queued"), run_number=count, run_attempt=2)
        return {"workflow_runs": [run] if verdict else [], "total_count": 1}

    monkeypatch.setattr(gate, "gh_json", get)
    monkeypatch.setattr(gate, "_gh", lambda *args: "Lint\tfailure\n")
    run, red = gate.latest_dev_run(REPO, "main")
    assert gate.dev_green_status(run, red, frozenset(), [], trunk="main").state == expected


def test_dev_without_any_push_run_has_no_bridge(monkeypatch):
    reads: list[str] = []

    def fake_json(path: str) -> Any:
        reads.append(path)
        return {"total_count": 0, "workflow_runs": []}

    monkeypatch.setattr(gate, "gh_json", fake_json)
    assert gate.latest_dev_run(REPO, "dev") == (None, frozenset())
    assert reads == [f"repos/{REPO}/actions/workflows/ci.yml/runs?branch=dev&event=push&per_page=20"]


def _listed(number: int, sha: str, labels: tuple[str, ...] = ()) -> dict[str, Any]:
    """A pull request as the open-list read gives it."""
    return {"number": number, "state": "open", "head": {"sha": sha, "ref": f"fix/{number}-ok"},
            "labels": [{"name": name} for name in labels],
            "html_url": f"https://github.com/lina-system/lina/pull/{number}"}


@pytest.mark.parametrize("workflow", ["ci", "quick"])
@pytest.mark.parametrize("conclusion,count,retrying,expected", [
    ("cancelled", 1, False, "failure"),
    ("cancelled", 0, False, "success"),
    ("cancelled", 1, True, "failure"),
    ("timed_out", 1, False, "failure"),
    ("action_required", 1, False, "failure"),
    ("startup_failure", 0, False, "failure"),
])
def test_main_interrupted_push(monkeypatch, workflow, conclusion, count, retrying, expected):
    attempt = dict(_run(conclusion, sha=HEAD), id=42, run_attempt=1)
    latest = dict(attempt, status="in_progress", conclusion=None, run_attempt=2) if retrying else attempt
    jobs = f"repos/{REPO}/actions/runs/42/attempts/1/jobs?per_page=1"
    reads = []

    def get(path):
        reads.append(path)
        if path == jobs:
            return {"total_count": count}
        if path == f"repos/{REPO}/actions/runs/42/attempts/1":
            return attempt
        if "?branch=main&event=workflow_dispatch" in path:
            return {"workflow_runs": []}
        assert "?branch=main&event=push" in path
        runs = [latest] if f"/{workflow}.yml/" in path else []
        return {"workflow_runs": [*runs, _run("success", sha=OLD)]}

    monkeypatch.setattr(gate, "gh_json", get)
    def failed_jobs(*args):
        assert f"repos/{REPO}/actions/runs/42/attempts/1/jobs?per_page=100" in args
        return f"Lint\t{conclusion}\n" if count else ""

    monkeypatch.setattr(gate, "_gh", failed_jobs)
    run, red = gate.latest_dev_run(REPO, "main")
    assert gate.dev_green_status(run, red, frozenset(), [], trunk="main").state == expected
    if conclusion == "cancelled":
        assert jobs in reads
    assert run["head_sha"] == (HEAD if expected == "failure" else OLD)


def _red_main(monkeypatch, workflow, labels=(), quick_job="Quick lint"):
    monkeypatch.setattr(gate.time, "time", lambda: 1_735_689_601)
    def get(path):
        if path == f"repos/{REPO}/actions/runs/1/attempts/1/jobs?per_page=1":
            return {"total_count": 0}
        if path == f"repos/{REPO}/actions/runs/1/attempts/1":
            return dict(_run("failure"), run_attempt=1)
        if "?branch=main&event=workflow_dispatch" in path:
            return {"workflow_runs": []}
        assert "?branch=main&event=push" in path
        if f"/{workflow}.yml/" in path:
            return {"workflow_runs": [
                _run("cancelled"), _run("skipped"), dict(_run("failure"), run_attempt=1, updated_at="2025-01-01T00:00:00Z"),
                dict(_run(None, "in_progress"), run_attempt=2),
                dict(_run("failure", sha=HEAD), id=9, run_attempt=2), _run("success", sha=OLD),
            ]}
        return {"workflow_runs": [_run("success")]}

    def jobs(*args):
        assert f"repos/{REPO}/actions/runs/9/attempts/2/jobs?per_page=100" in args
        job = quick_job if workflow == "quick" else "Lint"
        return f"{job}\tfailure\n"

    monkeypatch.setattr(gate, "gh_json", get)
    monkeypatch.setattr(gate, "_gh", jobs)
    monkeypatch.setattr(gate, "_gh_list", lambda path: [_listed(31, OLD, labels)])
    monkeypatch.setattr(gate, "_latest_posted", lambda *_: {"main green": gate.Status("success", "green")})


@pytest.mark.parametrize("workflow", ["quick", "ci"])
def test_main_sweep_blocks_previously_green_pr_after_confirmed_failure(monkeypatch, workflow):
    _red_main(monkeypatch, workflow)
    posted = {}
    monkeypatch.setattr(gate, "post_status", lambda repo, sha, context, status, url: posted.update({(sha, context): status}))
    assert gate.main(["--repo", REPO, "--all"]) == 0
    status = posted[OLD, "main green"]
    assert status.state == "failure"
    assert "Lint" in status.description and HEAD[:7] in status.description


def test_main_sweep_failed_refresh_exits_nonzero(monkeypatch, capsys):
    _red_main(monkeypatch, "quick")

    def post(repo, sha, context, status, url):
        if context == "main green":
            raise subprocess.CalledProcessError(1, "gh", stderr="status write failed")

    monkeypatch.setattr(gate, "post_status", post)
    assert gate.main(["--repo", REPO, "--all"]) == 1
    captured = capsys.readouterr()
    assert "Could not judge #31" in captured.out
    assert "status write failed" in captured.err


@pytest.mark.parametrize("quick_job,checks,expected", [
    ("Quick lint", [_check("Lint")], "success"),
    ("Quick app types", [_check("App (build, test and capture)")], "success"),
    ("Quick lint", [_check("App (build, test and capture)")], "failure"),
    ("Quick lint", [_check("Lint"), _check("App (build, test and capture)", "failure")], "failure"),
])
def test_quick_red_fix_needs_check_evidence(monkeypatch, quick_job, checks, expected):
    _red_main(monkeypatch, "quick", ("main-red-fix",), quick_job)
    monkeypatch.setattr(gate, "_head_check_runs", lambda *_: checks)
    posted = {}
    monkeypatch.setattr(gate, "post_status", lambda repo, sha, context, status, url: posted.update({context: status}))
    assert gate.main(["--repo", REPO, "--all"]) == 0
    assert posted["main green"].state == expected


@pytest.mark.parametrize("age,investigated,attempt,status,conclusion,blocked", [
    (599, "", 1, "completed", "failure", False),
    (600, "", 1, "completed", "failure", True),
    (601, "", 1, "completed", "failure", True),
    (10, "42", 1, "completed", "failure", True),
    (10, "43", 1, "completed", "failure", False),
    (601, "42", 2, "in_progress", None, False),
    (601, "42", 2, "completed", "success", False),
])
def test_first_failure_without_retry(monkeypatch, age, investigated, attempt, status, conclusion, blocked):
    monkeypatch.setattr(gate, "_latest_posted", lambda repo, sha: {})
    monkeypatch.setattr(gate.time, "time", lambda: 1_735_689_600 + age)
    monkeypatch.setenv("INVESTIGATED_RUN_ID", investigated)
    first = dict(_run("failure", sha=HEAD), id=42, run_attempt=1, updated_at="2025-01-01T00:00:00Z")
    current = dict(first, run_attempt=attempt, status=status, conclusion=conclusion)
    monkeypatch.setattr(gate, "gh_json", lambda path: first)
    run = gate._main_verdict(REPO, "ci.yml", {"workflow_runs": [current, _run("success", sha=OLD)]})
    assert (run["conclusion"] == "failure") == blocked


@pytest.mark.parametrize("age,investigated,blocked", [(599, "", False), (600, "", True), (10, "42", True), (10, "43", False)])
def test_a_retry_cancelled_before_any_job_does_not_hide_the_first_failure(monkeypatch, age, investigated, blocked):
    monkeypatch.setattr(gate, "_latest_posted", lambda repo, sha: {})
    monkeypatch.setattr(gate.time, "time", lambda: 1_735_689_600 + age)
    monkeypatch.setenv("INVESTIGATED_RUN_ID", investigated)
    first = dict(_run("failure", sha=HEAD), id=42, run_attempt=1, updated_at="2024-12-31T23:00:00Z")
    retry = dict(first, run_attempt=2, conclusion="cancelled", updated_at="2025-01-01T00:00:00Z")
    answers = {
        f"repos/{REPO}/actions/runs/42/attempts/2/jobs?per_page=1": {"total_count": 0},
        f"repos/{REPO}/actions/runs/42/attempts/1": first,
    }
    monkeypatch.setattr(gate, "gh_json", answers.__getitem__)
    run = gate._main_verdict(REPO, "ci.yml", {"workflow_runs": [retry, _run("success", sha=OLD)]})
    assert (run == first) == blocked


def test_a_later_refresh_keeps_the_verdict_of_the_investigation(monkeypatch):
    now = 1_735_689_610
    monkeypatch.setattr(gate.time, "time", lambda: now)
    first = dict(_run("failure", sha=HEAD), id=42, run_attempt=1, updated_at="2025-01-01T00:00:00Z")
    runs = {"workflow_runs": [first, _run("success", sha=OLD)]}
    recorded = {}
    monkeypatch.setattr(gate, "post_status", lambda repo, sha, context, status, url: recorded.setdefault(sha, {}).update({context: status}))
    monkeypatch.setattr(gate, "_latest_posted", lambda repo, sha: recorded.get(sha, {}))
    monkeypatch.setattr(gate, "_sweep_all", lambda *args: [])
    assert gate._main_verdict(REPO, "ci.yml", runs)["conclusion"] == "success"
    monkeypatch.setenv("INVESTIGATED_RUN_ID", "42")
    monkeypatch.setenv("INVESTIGATED_SHA", HEAD)
    assert gate.main(["--repo", REPO, "--all"]) == 0
    monkeypatch.delenv("INVESTIGATED_RUN_ID")
    assert gate._main_verdict(REPO, "ci.yml", runs) == first
    # The mark names one run: another workflow's failure on the same commit still waits for its own retry.
    assert gate._main_verdict(REPO, "quick.yml", {"workflow_runs": [dict(first, id=43), runs["workflow_runs"][1]]})["conclusion"] == "success"


def test_an_investigation_that_cannot_be_recorded_still_sweeps_and_fails(monkeypatch):
    monkeypatch.setenv("INVESTIGATED_RUN_ID", "42")
    monkeypatch.setenv("INVESTIGATED_SHA", HEAD)
    def refuse(*args):
        raise subprocess.CalledProcessError(1, "gh")
    monkeypatch.setattr(gate, "post_status", refuse)
    swept = []
    monkeypatch.setattr(gate, "_sweep_all", lambda *args: swept.append(args) or [])
    assert gate.main(["--repo", REPO, "--all"]) == 1
    assert len(swept) == 1


def test_failed_investigation_refreshes_a_green_pr_immediately(monkeypatch):
    _red_main(monkeypatch, "ci")
    monkeypatch.setenv("INVESTIGATED_RUN_ID", "42")
    monkeypatch.setenv("INVESTIGATED_SHA", HEAD)
    first = dict(_run("failure", sha=HEAD), id=42, run_attempt=1, updated_at="2025-01-01T00:00:00Z")
    monkeypatch.setattr(gate, "gh_json", lambda path: {
        "workflow_runs": ([first] if "/ci.yml/" in path else []) + [_run("success", sha=OLD)],
    })
    monkeypatch.setattr(gate, "_gh", lambda *args: "Lint\tfailure\n")
    posted = {}
    monkeypatch.setattr(gate, "post_status", lambda repo, sha, context, status, url: posted.update({context: status}))
    assert gate.main(["--repo", REPO, "--all"]) == 0
    assert posted["main green"].state == "failure"


def test_newer_pass_supersedes_late_failure_and_first_failure_waits_for_retry(monkeypatch):
    monkeypatch.setattr(gate, "_latest_posted", lambda repo, sha: {})
    monkeypatch.setattr(gate.time, "time", lambda: 1_735_689_601)
    passing = _run("success", sha=HEAD)
    runs = [dict(_run("failure"), updated_at="2025-01-01T00:00:00Z"), passing, dict(_run("failure", sha=OLD), run_attempt=2)]
    assert gate._main_verdict(REPO, "ci.yml", {"workflow_runs": runs}) == passing


@pytest.mark.parametrize("conclusion,labels,reads", [
    ("success", (), {"status", "ci.yml/runs"}),
    ("failure", (), {"status", "ci.yml/runs", "/jobs"}),
    ("failure", ("dev-red-fix",), {"status", "ci.yml/runs", "/jobs", "/check-runs"}),
    ("failure", ("main-red-fix",), {"status", "ci.yml/runs", "/jobs", "/check-runs"}),
])
def test_a_sweep_posts_only_trunk_statuses_from_the_listed_pull_requests(monkeypatch, capsys, conclusion, labels, reads):
    """Regression for #451: a finished dev push sets both trunk statuses. It reads no pull request,
    review, comment, file or closing issue: their own events judge the other three statuses."""
    posted: list[tuple[str, ...]] = []
    seen: set[str] = set()

    def fake_gh(*args: str) -> str:
        if "POST" in args:
            posted.append(args)
            return ""
        path = next(arg for arg in args if arg.startswith("repos/"))
        if "pulls?state=open" in path:
            return json.dumps(_listed(31, HEAD, labels))
        for read in ("ci.yml/runs", "/jobs", "/check-runs"):
            if read in path:
                seen.add(read)
        if "ci.yml/runs" in path:
            return json.dumps({"workflow_runs": [
                {"id": 7, "status": "completed", "conclusion": conclusion, "head_sha": "e" * 40}]})
        if "/jobs" in path:
            return "Lint\tfailure\n"
        if "/check-runs" in path:
            return ""
        if path.endswith(f"/commits/{HEAD}/status"):
            seen.add("status")
            return ""
        raise AssertionError(args)

    monkeypatch.setattr(gate, "_call_gh", fake_gh)
    assert gate.main(["--repo", REPO, "--trunk", "dev", "--all"]) == 0
    assert seen == reads
    assert [arg for args in posted for arg in args if arg.startswith("context=")] == ["context=dev green", "context=main green"]
    assert tuple("context=main green" if arg == "context=dev green" else arg for arg in posted[0]) == posted[1]
    assert all(f"statuses/{HEAD}" in " ".join(args) for args in posted)


# No --trunk judges main, the default branch after the switch.
@pytest.mark.parametrize(("trunk", "named"), [("dev", ["--trunk", "dev"]), ("main", ["--trunk", "main"]), ("main", [])])
def test_green_trunk_refreshes_pending_pr_statuses(monkeypatch, capsys, trunk, named):
    pending = "1" * 40
    done = "2" * 40
    dev_sha = "e2576d6" + "a" * 33
    posted: list[tuple[str, ...]] = []

    def fake_gh(*args: str) -> str:
        if "POST" in args:
            posted.append(args)
            return ""
        path = next((arg for arg in args if arg.startswith("repos/")), "")
        if "pulls?state=open" in path:
            assert f"&base={trunk}&" in path
            return "\n".join(json.dumps(pull) for pull in (_listed(10, pending), _listed(11, done)))
        if "/actions/workflows/ci.yml/runs" in path or "/actions/workflows/quick.yml/runs" in path:
            assert f"?branch={trunk}&" in path
            return json.dumps({"workflow_runs": [{
                "id": 7, "status": "completed", "conclusion": "success", "head_sha": dev_sha,
            }]})
        if "/actions/runs/7/jobs" in path:
            return ""
        if path == f"repos/{REPO}/commits/{pending}/status":
            return "\n".join([
                json.dumps({"context": "Automated review", "state": "success"}),
                json.dumps({"context": "dev green", "state": "pending"}),
                json.dumps({"context": "main green", "state": "pending"}),
                json.dumps({"context": "Linked issue", "state": "success"}),
            ])
        if path == f"repos/{REPO}/commits/{done}/status":
            return "\n".join(json.dumps({"context": name, "state": "success",
                                         "description": f"{trunk} push CI is green at {dev_sha[:7]}"})
                             for name in ("dev green", "main green"))
        raise AssertionError(args)

    monkeypatch.setattr(gate, "_call_gh", fake_gh)
    assert gate.main(["--repo", REPO, *named, "--all"]) == 0
    assert posted == [(
        "api", "-X", "POST", f"repos/{REPO}/statuses/{pending}",
        "-f", "state=success", "-f", f"context={context}",
        "-f", f"description={trunk} push CI is green at {dev_sha[:7]}", "-f", f"target_url={_listed(10, pending)['html_url']}",
    ) for context in ("dev green", "main green")]
    lines = [line for line in capsys.readouterr().out.splitlines() if line.strip()]
    assert lines == [
        f"#10 dev green @ {pending[:7]}: success - {trunk} push CI is green at {dev_sha[:7]}",
        f"#10 main green @ {pending[:7]}: success - {trunk} push CI is green at {dev_sha[:7]}",
        f"#11 dev green @ {done[:7]}: success - {trunk} push CI is green at {dev_sha[:7]}",
        f"#11 main green @ {done[:7]}: success - {trunk} push CI is green at {dev_sha[:7]}",
    ]


def test_pr_sweep_backfills_only_the_missing_status(monkeypatch):
    def read(*args):
        path = next(arg for arg in args if arg.startswith("repos/"))
        if "pulls?state=open" in path:
            return json.dumps(_listed(11, HEAD))
        if "ci.yml/runs" in path:
            return json.dumps({"workflow_runs": [_run("success", sha=HEAD)]})
        if path == f"repos/{REPO}/commits/{HEAD}/status":
            return json.dumps({"context": "dev green", "state": "success",
                               "description": f"dev push CI is green at {HEAD[:7]}"})
        raise AssertionError(args)

    posted = []
    monkeypatch.setattr(gate, "_call_gh", read)
    monkeypatch.setattr(gate, "post_status", lambda *args: posted.append(args))
    assert gate.main(["--repo", REPO, "--trunk", "dev", "--all"]) == 0
    assert posted == [(REPO, HEAD, "main green", gate.Status("success", f"dev push CI is green at {HEAD[:7]}"),
                       _listed(11, HEAD)["html_url"])]


def test_an_older_green_reading_does_not_overwrite_a_newer_red_one(monkeypatch):
    """Regression for #1677. The posted ``dev green`` is the later read of dev, not the first."""
    green = "b507bc1" + "a" * 33
    red = "091b026" + "b" * 33
    readings = [
        ({"conclusion": "success", "head_sha": green}, frozenset()),
        ({"conclusion": "failure", "head_sha": red}, frozenset({"Lint"})),
    ]
    posted: list[tuple[str, ...]] = []
    pull = {"number": 1677, "state": "open", "merged": False,
            "head": {"sha": HEAD, "ref": "fix/1677-gate-older-reading-wins"}, "labels": [],
            "html_url": "https://github.com/lina-system/lina/pull/1677"}

    def latest(_repo: str, _trunk: str):
        return readings.pop(0) if len(readings) > 1 else readings[0]

    def fake_gh(*args: str) -> str:
        if "POST" in args:
            posted.append(args)
            return ""
        if "graphql" in args:
            return json.dumps({"data": {"repository": {"pullRequest": {"closingIssuesReferences": {
                "nodes": []}}}}})
        path = next((arg for arg in args if arg.startswith("repos/")), "")
        if path == f"repos/{REPO}/pulls/1677":
            return json.dumps(pull)
        if "/check-runs" in path or path.startswith(f"repos/{REPO}/pulls/1677/") or path.startswith(
                f"repos/{REPO}/issues/1677/"):
            return ""
        if path.endswith("/status"):
            return ""
        raise AssertionError(args)

    monkeypatch.setattr(gate, "latest_dev_run", latest)
    monkeypatch.setattr(gate, "_call_gh", fake_gh)
    assert gate.main(["--repo", REPO, "--trunk", "dev", "--pr", "1677"]) == 0
    dev_posts = [args for args in posted if "context=dev green" in args or "context=main green" in args]
    assert posted[0] == dev_posts[0]
    assert dev_posts == [(
        "api", "-X", "POST", f"repos/{REPO}/statuses/{HEAD}",
        "-f", "state=pending", "-f", f"context={context}",
        "-f", f"description=dev is red at {red[:7]} (Lint); only a 'dev-red-fix' PR merges",
        "-f", f"target_url={pull['html_url']}",
    ) for context in ("dev green", "main green")]


def test_a_failed_final_dev_read_posts_nothing(monkeypatch, capsys):
    """The dev read that is written happens before any status post. A failure posts none."""
    posted: list[tuple[str, ...]] = []
    calls = {"n": 0}
    pull = {"number": 11, "state": "open", "merged": False,
            "head": {"sha": HEAD, "ref": "fix/11-ok"}, "labels": [],
            "html_url": "https://github.com/lina-system/lina/pull/11"}

    def latest(_repo: str, _trunk: str):
        calls["n"] += 1
        if calls["n"] > 1:
            raise subprocess.CalledProcessError(1, ["gh"], stderr="gh: HTTP 502")
        return {"conclusion": "success", "head_sha": "e" * 40}, frozenset()

    def fake_gh(*args: str) -> str:
        if "POST" in args:
            posted.append(args)
            return ""
        if "graphql" in args:
            return json.dumps({"data": {"repository": {"pullRequest": {"closingIssuesReferences": {
                "nodes": []}}}}})
        path = next((arg for arg in args if arg.startswith("repos/")), "")
        if path == f"repos/{REPO}/pulls/11":
            return json.dumps(pull)
        if "/check-runs" in path or path.startswith(f"repos/{REPO}/pulls/11/") or path.startswith(
                f"repos/{REPO}/issues/11/"):
            return ""
        if path.endswith("/status"):
            return ""
        raise AssertionError(args)

    monkeypatch.setattr(gate, "latest_dev_run", latest)
    monkeypatch.setattr(gate, "_call_gh", fake_gh)
    assert gate.main(["--repo", REPO, "--trunk", "dev", "--pr", "11"]) == 1
    assert posted == []
    assert "Could not judge #11" in capsys.readouterr().out


def _no_wait(monkeypatch) -> list[float]:
    waits: list[float] = []
    monkeypatch.setattr(
        gate, "time", types.SimpleNamespace(sleep=lambda seconds: waits.append(seconds)),
        raising=False)
    return waits


def _completed(stdout: str) -> subprocess.CompletedProcess[str]:
    return subprocess.CompletedProcess(["gh"], 0, stdout, "")


def test_a_502_followed_by_an_answer(monkeypatch):
    """A jobs read that answers after one 502 is that answer, with one wait between."""
    waits = _no_wait(monkeypatch)
    jobs = {"n": 0}

    def fake_run(cmd, **_kwargs):
        text = " ".join(cmd)
        if "workflows/ci.yml/runs" in text:
            run = {"id": 9, "status": "completed", "conclusion": "failure", "head_sha": "f" * 40}
            return _completed(json.dumps({"workflow_runs": [run]}))
        if "/jobs" in text:
            jobs["n"] += 1
            if jobs["n"] == 1:
                raise subprocess.CalledProcessError(1, cmd, stderr="gh: HTTP 502")
            return _completed("Lint\tfailure\n")
        raise AssertionError(cmd)

    monkeypatch.setattr(gate.subprocess, "run", fake_run)
    run, red = gate.latest_dev_run(REPO, "dev")
    assert run["id"] == 9
    assert red == frozenset({"Lint"})
    assert jobs["n"] == 2
    assert len(waits) == 1 and 0 < waits[0] <= 5


def _file(name: str, status: str = "modified", previous: str | None = None) -> dict[str, Any]:
    return {"filename": name, "status": status, **({"previous_filename": previous} if previous else {})}


APPROVED = frozenset({"manifesto-approved"})
ARCH_APPROVED = frozenset({"architecture-approved"})
MANIFESTO_NEEDED = ("manifesto-approved",)
ARCH_NEEDED = ("architecture-approved",)
# files, labels, then None for success or the labels the failure must name.
FREEZE = {
    "no frozen file": ([_file("README.md"), _file("docs/AGENT-ROLES.md"), _file("docs/AGENT-ROLES.ko.md"),
                        _file("docs/WORKFLOWS.md"), _file("docs/WORKFLOWS.ko.md")], frozenset(), None),
    "root copies restored": ([_file("MANIFESTO.md"), _file("ARCHITECTURE.ko.md")], frozenset(), MANIFESTO_NEEDED + ARCH_NEEDED),
    "move into docs": ([_file("docs/ARCHITECTURE.md", "renamed", previous="ARCHITECTURE.md")], frozenset(), ARCH_NEEDED),
    "modified, no label": ([_file("docs/MANIFESTO.md")], frozenset({"bug"}), MANIFESTO_NEEDED),
    "korean copy removed, no label": ([_file("docs/MANIFESTO.ko.md", "removed")], frozenset(), MANIFESTO_NEEDED),
    "renamed away, no label": ([_file("docs/old.md", "renamed", previous="docs/MANIFESTO.md")], frozenset(), MANIFESTO_NEEDED),
    "renamed onto it, no label": ([_file("docs/MANIFESTO.ko.md", "renamed", previous="x.md")], frozenset(), MANIFESTO_NEEDED),
    "modified with the label": ([_file("docs/MANIFESTO.md"), _file("docs/MANIFESTO.ko.md")], APPROVED, None),
    "architecture modified, no label": ([_file("docs/ARCHITECTURE.md")], frozenset({"documentation"}), ARCH_NEEDED),
    "architecture modified with the label": ([_file("docs/ARCHITECTURE.md")], ARCH_APPROVED, None),
    "korean architecture added, no label": ([_file("docs/ARCHITECTURE.ko.md", "added")], frozenset(), ARCH_NEEDED),
    "korean architecture added with the label": ([_file("docs/ARCHITECTURE.ko.md", "added")], ARCH_APPROVED, None),
    "architecture with the manifesto label": ([_file("docs/ARCHITECTURE.md")], APPROVED, ARCH_NEEDED),
    "both changed, only the architecture label": ([_file("docs/MANIFESTO.md"), _file("docs/ARCHITECTURE.ko.md")], ARCH_APPROVED, MANIFESTO_NEEDED),
    "both changed, no label": ([_file("docs/MANIFESTO.ko.md"), _file("docs/ARCHITECTURE.md")], frozenset(), MANIFESTO_NEEDED + ARCH_NEEDED),
    "both changed, both labels": ([_file("docs/MANIFESTO.md"), _file("docs/ARCHITECTURE.md")], APPROVED | ARCH_APPROVED, None),
}


@pytest.mark.parametrize("files,labels,needed", FREEZE.values(), ids=FREEZE.keys())
def test_freeze_status(files, labels, needed):
    status = gate.freeze_status(files, labels, owner_labels=labels, recorded=labels)
    assert status.state == ("failure" if needed else "success")
    assert len(status.description) <= gate.DESCRIPTION_LIMIT
    if needed:
        assert "frozen" in status.description
        assert all(label in status.description for label in needed)


def test_the_pull_request_files_decide_the_freeze_end_to_end(monkeypatch):
    pull = {"number": 195, "state": "open", "merged": False,
            "head": {"sha": HEAD, "ref": "ci/195-manifesto-guard"}, "labels": [],
            "html_url": "https://github.com/lina-system/lina/pull/195"}

    def fake_gh(*args: str) -> str:
        path = next((a for a in args if a.startswith("repos/") or a == "graphql"), "")
        if path == "graphql":
            return json.dumps({"data": {"repository": {"pullRequest": {"closingIssuesReferences": {
                "nodes": []}}}}})
        if path == f"repos/{REPO}/pulls/195":
            return json.dumps(pull)
        if path.startswith(f"repos/{REPO}/pulls/195/files"):
            return json.dumps(_file("docs/MANIFESTO.md"))
        return ""

    monkeypatch.setattr(gate, "_call_gh", fake_gh)
    _, statuses, _facts = gate.judge(REPO, 195, ({"conclusion": "success", "head_sha": "d" * 40}, frozenset()), trunk="dev")
    assert statuses[gate.FREEZE_CONTEXT].state == "failure"


PERMISSIONS = {"owner": "admin", "maintainer": "maintain", "contributor": "write"}


def _label_event(event: str, label: str, actor: str) -> dict[str, Any]:
    return {"event": event, "label": {"name": label}, "actor": {"login": actor}}


def _record(pr, label, event_id, comment_id):
    return {"id": comment_id, "user": {"login": "owner"},
            "created_at": "2026-01-01T00:00:01Z", "updated_at": "2026-01-01T00:00:01Z",
            "body": f"Owner approval recorded for {REPO}#{pr} at {HEAD} ({label}, event {event_id})."}


# The judged label's events, as (event, actor), then whether the freeze passes. The pull request
# changes both frozen documents and carries both labels; the owner set the other label first.
FREEZE_ACTOR = {
    "the owner set it": ([("labeled", "owner")], "success"),
    "a maintainer set it": ([("labeled", "maintainer")], "failure"),
    "no event shows who set it": ([], "failure"),
    "a deleted account set it": ([("labeled", None)], "failure"),
    "the owner set it, a contributor removed and re-added it": (
        [("labeled", "owner"), ("unlabeled", "contributor"), ("labeled", "contributor")], "failure"),
    "a contributor set it, the owner removed and re-added it": (
        [("labeled", "contributor"), ("unlabeled", "owner"), ("labeled", "owner")], "success"),
}
DOCUMENTS = {"architecture": ("architecture-approved", "manifesto-approved"),
             "manifesto": ("manifesto-approved", "architecture-approved")}


@pytest.mark.parametrize("judged,other", DOCUMENTS.values(), ids=DOCUMENTS.keys())
@pytest.mark.parametrize("history,state", FREEZE_ACTOR.values(), ids=FREEZE_ACTOR.keys())
def test_a_frozen_files_label_counts_only_when_the_owner_set_it_last(monkeypatch, judged, other, history, state):
    """A record still needs a current label applied by an administrator."""
    events = [_label_event("labeled", other, "owner"),
              *({"event": event, "label": {"name": judged}, "actor": actor and {"login": actor}} for event, actor in history)]
    for i, event in enumerate(events, 1):
        event.update(id=i, created_at="2026-01-01T00:00:00Z")
    comments = [_record(760, other, 1, 21), _record(760, judged, len(events), 22)]
    pull = {"number": 760, "state": "open", "merged": False,
            "head": {"sha": HEAD, "ref": "docs/760-architecture"}, "labels": [{"name": judged}, {"name": other}],
            "html_url": "https://github.com/lina-system/lina/pull/760"}

    def fake_gh(*args: str) -> str:
        path = next((a for a in args if a.startswith("repos/") or a == "graphql"), "")
        if path == "graphql":
            return json.dumps({"data": {"repository": {"pullRequest": {"closingIssuesReferences": {"nodes": []}}}}})
        if path == f"repos/{REPO}/pulls/760":
            return json.dumps(pull)
        if path.startswith(f"repos/{REPO}/pulls/760/files"):
            return json.dumps(_file("docs/ARCHITECTURE.md")) + "\n" + json.dumps(_file("docs/MANIFESTO.md"))
        if path.startswith(f"repos/{REPO}/issues/760/comments"):
            return "\n".join(json.dumps(c) for c in comments)
        if path.startswith(f"repos/{REPO}/issues/760/events"):
            return "\n".join(json.dumps(event) for event in events)
        if path.startswith(f"repos/{REPO}/collaborators/"):
            return json.dumps({"permission": PERMISSIONS[path.split("/")[4]]})
        return ""

    monkeypatch.setattr(gate, "_call_gh", fake_gh)
    _, statuses, _facts = gate.judge(REPO, 760, ({"conclusion": "success", "head_sha": "d" * 40}, frozenset()), trunk="dev")
    status = statuses[gate.FREEZE_CONTEXT]
    assert status.state == state, status.description
    assert len(status.description) <= gate.DESCRIPTION_LIMIT
    if state == "failure":
        assert judged in status.description and other not in status.description


def test_a_pull_request_that_leaves_the_frozen_files_alone_reads_no_label_events(monkeypatch):
    pull = {"number": 77, "state": "open", "merged": False, "head": {"sha": HEAD, "ref": "fix/77-x"},
            "labels": [{"name": "architecture-approved"}], "html_url": "https://github.com/lina-system/lina/pull/77"}

    def fake_gh(*args: str) -> str:
        path = next((a for a in args if a.startswith("repos/") or a == "graphql"), "")
        assert "/events" not in path and "/collaborators/" not in path, path
        if path == "graphql":
            return json.dumps({"data": {"repository": {"pullRequest": {"closingIssuesReferences": {"nodes": []}}}}})
        if path == f"repos/{REPO}/pulls/77":
            return json.dumps(pull)
        if path.startswith(f"repos/{REPO}/pulls/77/files"):
            return json.dumps(_file("README.md"))
        return ""

    monkeypatch.setattr(gate, "_call_gh", fake_gh)
    _, statuses, _facts = gate.judge(REPO, 77, ({"conclusion": "success", "head_sha": "d" * 40}, frozenset()), trunk="dev")
    assert statuses[gate.FREEZE_CONTEXT].state == "success"


@pytest.mark.parametrize("label", ["dev-red-approved", "main-red-approved"])
@pytest.mark.parametrize("actor,state", [("owner", "success"), ("maintainer", "pending")])
def test_red_approved_still_needs_an_admin_to_set_it_last(monkeypatch, capsys, actor, state, label):
    def fake_gh(*args: str) -> str:
        if "POST" in args:
            return ""
        path = next(arg for arg in args if arg.startswith("repos/"))
        if "pulls?state=open" in path:
            return json.dumps(_listed(31, HEAD, (label,)))
        if "ci.yml/runs" in path:
            return json.dumps({"workflow_runs": [{"id": 7, "status": "completed", "conclusion": "failure", "head_sha": "e" * 40}]})
        if "/jobs" in path:
            return "Lint\tfailure\n"
        if path.startswith(f"repos/{REPO}/issues/31/events"):
            return json.dumps(_label_event("labeled", label, actor))
        if path.startswith(f"repos/{REPO}/collaborators/"):
            return json.dumps({"permission": PERMISSIONS[path.split("/")[4]]})
        return ""

    monkeypatch.setattr(gate, "_call_gh", fake_gh)
    assert gate.main(["--repo", REPO, "--trunk", "dev", "--all", "--dry-run"]) == 0
    out = capsys.readouterr().out
    for context in ("dev green", "main green"):
        assert f"#31 {context} @ {HEAD[:7]}: {state}" in out


def test_a_status_post_that_502s_is_not_tried_again(monkeypatch):
    """A dev green write is one try. A retry would post the payload from before the failure."""
    waits = _no_wait(monkeypatch)
    calls = {"n": 0}

    def fake_run(cmd, **_kwargs):
        calls["n"] += 1
        raise subprocess.CalledProcessError(1, cmd, stderr="gh: HTTP 502")

    monkeypatch.setattr(gate.subprocess, "run", fake_run)
    with pytest.raises(subprocess.CalledProcessError):
        gate.post_status(REPO, HEAD, "dev green",
                         gate.Status("success", "dev push CI is green at b507bc1"), "")
    assert calls["n"] == 1
    assert waits == []


def test_three_502s_for_one_of_two_pull_requests(monkeypatch, capsys):
    """One pull request's read fails three times. The other is posted. The run names the first."""
    waits = _no_wait(monkeypatch)
    good = "a" * 40
    posted: list[list[str]] = []
    calls: list[list[str]] = []
    hits = {"bad": 0}
    pull = {"number": 11, "state": "open", "merged": False,
            "head": {"sha": good, "ref": "fix/11-ok"}, "labels": [],
            "html_url": "https://github.com/lina-system/lina/pull/11"}

    def fake_run(cmd, **_kwargs):
        args = [str(part) for part in cmd]
        calls.append(args)
        if "POST" in args:
            posted.append(args)
            return _completed("")
        if "graphql" in args:
            return _completed(json.dumps({"data": {"repository": {"pullRequest": {
                "closingIssuesReferences": {"nodes": []}}}}}))
        path = next((part for part in args if part.startswith("repos/")), "")
        if "pulls?state=open" in path:
            return _completed(json.dumps(_listed(11, good)) + "\n" + json.dumps(_listed(12, "f" * 40)))
        if "/actions/workflows/ci.yml/runs" in path:
            return _completed(json.dumps({"workflow_runs": [{
                "id": 7, "status": "completed", "conclusion": "success", "head_sha": "e" * 40,
            }]}))
        if path == f"repos/{REPO}/commits/{'f' * 40}/status":
            hits["bad"] += 1
            raise subprocess.CalledProcessError(1, cmd, stderr="gh: HTTP 502")
        if path == f"repos/{REPO}/pulls/11":
            return _completed(json.dumps(pull))
        if path.startswith("repos/"):
            return _completed("")
        raise AssertionError(args)

    monkeypatch.setattr(gate.subprocess, "run", fake_run)
    assert gate.main(["--repo", REPO, "--trunk", "dev", "--all"]) == 1
    assert hits["bad"] == 3
    assert len(waits) == 2
    assert not any("/jobs" in part for args in calls for part in args)
    assert len(posted) == 2
    assert all(good in part for args in posted for part in args if part.startswith("repos/"))
    out = capsys.readouterr().out
    assert "Could not judge #12" in out
    assert "#12" not in out.replace("Could not judge #12", "")
    assert f"#11 dev green @ {good[:7]}:" in out


def test_a_failed_write_on_the_first_pull_request_still_posts_the_second(monkeypatch, capsys):
    first = "a" * 40
    second = "b" * 40
    posted: list[list[str]] = []
    writes = {"n": 0}

    def pull(number: int, sha: str) -> dict[str, Any]:
        return {"number": number, "state": "open", "merged": False,
                "head": {"sha": sha, "ref": f"fix/{number}-ok"}, "labels": [],
                "html_url": f"https://github.com/lina-system/lina/pull/{number}"}

    def fake_run(cmd, **_kwargs):
        args = [str(part) for part in cmd]
        if "POST" in args:
            writes["n"] += 1
            if writes["n"] == 1:
                raise subprocess.CalledProcessError(1, cmd, stderr="gh: HTTP 502")
            posted.append(args)
            return _completed("")
        if "graphql" in args:
            return _completed(json.dumps({"data": {"repository": {"pullRequest": {
                "closingIssuesReferences": {"nodes": []}}}}}))
        path = next((part for part in args if part.startswith("repos/")), "")
        if "pulls?state=open" in path:
            return _completed(json.dumps(_listed(11, first)) + "\n" + json.dumps(_listed(12, second)))
        if "/actions/workflows/ci.yml/runs" in path:
            return _completed(json.dumps({"workflow_runs": [{
                "id": 7, "status": "completed", "conclusion": "success", "head_sha": "e" * 40,
            }]}))
        if path == f"repos/{REPO}/pulls/11":
            return _completed(json.dumps(pull(11, first)))
        if path == f"repos/{REPO}/pulls/12":
            return _completed(json.dumps(pull(12, second)))
        if path.startswith("repos/"):
            return _completed("")
        raise AssertionError(args)

    monkeypatch.setattr(gate.subprocess, "run", fake_run)
    assert gate.main(["--repo", REPO, "--trunk", "dev", "--all"]) == 1
    assert writes["n"] == 4
    assert len(posted) == 3
    assert "context=main green" in posted[0]
    assert f"repos/{REPO}/statuses/{first}" in posted[0]
    assert all(f"repos/{REPO}/statuses/{second}" in args for args in posted[1:])
    captured = capsys.readouterr()
    assert "Could not judge #11" in captured.out
    assert "gh: HTTP 502" in captured.err


@pytest.mark.parametrize("missing", [None, "dev green", "main green"])
def test_an_unchanged_status_is_not_posted_again(monkeypatch, missing):
    dev = "e" * 40
    posted: list[tuple[str, ...]] = []
    pull = {"number": 83, "state": "open", "merged": False,
            "head": {"sha": HEAD, "ref": "fix/83-status"}, "labels": [],
            "html_url": "https://github.com/lina-system/lina/pull/83"}
    dev_description = f"dev push CI is green at {dev[:7]}"
    review_description = f"Waiting for automated review of {HEAD[:7]}"
    linked_description = "No 'Closes #n': link an issue, or add the 'no-issue' label"
    freeze_description = "Manifesto and architecture files unchanged"
    other_url = "https://github.com/lina-system/lina/actions/runs/1"
    unchanged_dev = {"context": "dev green", "state": "success", "description": dev_description,
                     "target_url": other_url}
    unchanged_freeze = {"context": "Manifesto freeze", "state": "success",
                        "description": freeze_description, "target_url": other_url}
    changed_description = {"context": "Automated review", "state": "pending",
                           "description": "stale review text", "target_url": pull["html_url"]}
    changed_state = {"context": "Linked issue", "state": "success", "description": linked_description,
                     "target_url": pull["html_url"]}
    rows = [unchanged_freeze, changed_description, changed_state]
    rows.extend(dict(unchanged_dev, context=name) for name in ("dev green", "main green") if name != missing)

    def latest(_repo: str, _trunk: str):
        return {"conclusion": "success", "head_sha": dev}, frozenset()

    def fake_gh(*args: str) -> str:
        if "POST" in args:
            posted.append(args)
            return ""
        if "graphql" in args:
            return json.dumps({"data": {"repository": {"pullRequest": {"closingIssuesReferences": {
                "nodes": []}}}}})
        path = next((arg for arg in args if arg.startswith("repos/")), "")
        if path == f"repos/{REPO}/pulls/83":
            return json.dumps(pull)
        if path == f"repos/{REPO}/commits/{HEAD}/status":
            return "\n".join(json.dumps(row) for row in rows)
        if "/check-runs" in path or path.startswith(f"repos/{REPO}/pulls/83/") or path.startswith(
                f"repos/{REPO}/issues/83/"):
            return ""
        raise AssertionError(args)

    monkeypatch.setattr(gate, "latest_dev_run", latest)
    monkeypatch.setattr(gate, "_call_gh", fake_gh)
    assert gate.main(["--repo", REPO, "--trunk", "dev", "--pr", "83"]) == 0
    contexts = [arg.removeprefix("context=") for args in posted for arg in args
                if arg.startswith("context=")]
    assert contexts == ([missing] if missing else []) + ["Automated review", "Linked issue"]
    assert f"description={review_description}" in posted[-2]
    assert f"description={linked_description}" in posted[-1]
    assert all(pull["html_url"] in arg for args in posted for arg in args if arg.startswith("target_url="))


def test_failed_pr_status_posts_log_stderr_and_continue(monkeypatch, capsys):
    first = "1" * 40
    second = "2" * 40
    dev_sha = "e" * 40
    posted: list[tuple[str, ...]] = []

    def fake_gh(*args: str) -> str:
        if "POST" in args:
            if any(first in arg for arg in args):
                raise subprocess.CalledProcessError(1, args, stderr="gh: Validation Failed\n")
            posted.append(args)
            return ""
        path = next((arg for arg in args if arg.startswith("repos/")), "")
        if "pulls?state=open" in path:
            return "\n".join(json.dumps(pull) for pull in (_listed(10, first), _listed(11, second)))
        if "/actions/workflows/ci.yml/runs" in path:
            return json.dumps({"workflow_runs": [{
                "id": 7, "status": "completed", "conclusion": "success", "head_sha": dev_sha,
            }]})
        if path in (f"repos/{REPO}/commits/{first}/status",
                    f"repos/{REPO}/commits/{second}/status"):
            return json.dumps({"context": "main green", "state": "pending"})
        raise AssertionError(args)

    monkeypatch.setattr(gate, "_call_gh", fake_gh)
    assert gate.main(["--repo", REPO, "--trunk", "dev", "--all"]) == 1
    assert posted == [(
        "api", "-X", "POST", f"repos/{REPO}/statuses/{second}",
        "-f", "state=success", "-f", f"context={context}",
        "-f", f"description=dev push CI is green at {dev_sha[:7]}", "-f", f"target_url={_listed(11, second)['html_url']}",
    ) for context in ("dev green", "main green")]
    captured = capsys.readouterr()
    assert "Could not judge #10" in captured.out
    assert "gh: Validation Failed" in captured.err
    assert "#11 dev green @" in captured.out


WORKFLOW = SCRIPT.parents[2] / ".github" / "workflows" / "codex-review-gate.yml"


def _gate_arguments(tmp_path: Path, workflow_run: dict[str, Any], trunk: str) -> list[str] | None:
    """The real step of codex-review-gate.yml, rendered for a workflow_run event and run in bash
    with a stand-in gate script: the arguments it is started with, or None when it starts none."""
    from ruamel.yaml import YAML

    from tests.ci import _gha_expr

    step = YAML(typ="safe").load(WORKFLOW.read_text())["jobs"]["gates"]["steps"][1]
    context = {"github": {"event": {"workflow_run": workflow_run, "repository": {"default_branch": trunk}}, "repository": REPO,
                          "server_url": "https://github.com", "run_id": 1, "token": "t"}}
    env = {name: _gha_expr.to_string(_gha_expr.render(value, context)) for name, value in step["env"].items()}
    gate_dir = tmp_path / "scripts" / "ci"
    gate_dir.mkdir(parents=True)
    (gate_dir / "codex_review_gate.py").write_text("")
    stub = tmp_path / "bin"
    stub.mkdir()
    (stub / "python3").write_text('#!/bin/sh\nshift\nprintf "%s\\n" "$@" > "$ARGS_FILE"\n')
    (stub / "python3").chmod(0o755)
    args_file = tmp_path / "args"
    done = subprocess.run(["bash", "-e", "-c", step["run"]], cwd=tmp_path, check=True, env={
        **env, "PATH": f"{stub}:/usr/bin:/bin", "ARGS_FILE": str(args_file)})
    assert done.returncode == 0
    return args_file.read_text().split("\n")[:-1] if args_file.exists() else None


@pytest.mark.parametrize("trunk,event,branch,pulls,which", [
    ("dev", "push", "dev", [], ["--all"]),
    ("main", "push", "main", [], ["--all"]),
    ("main", "push", "dev", [], None),
    ("dev", "pull_request", "fix/7-x", [{"number": 7}], ["--pr", "7"]),
    ("dev", "schedule", "dev", [], None),
    ("dev", "push", "main", [], None),
])
def test_only_a_trunk_push_ci_run_sweeps_every_pull_request(tmp_path, trunk, event, branch, pulls, which):
    """Regression for #451: every finished CI run swept every open pull request."""
    run = {"name": "CI", "id": 9, "event": event, "head_branch": branch, "pull_requests": pulls}
    started = _gate_arguments(tmp_path, run, trunk)
    if started:
        assert started[2:4] == ["--trunk", trunk]
    assert (started and started[4:-2]) == which


@pytest.mark.parametrize("branch", ["main", "feature"])
def test_quick_sweeps_only_main_pushes(tmp_path, branch):
    run = {"name": "Quick", "id": 9, "event": "push", "head_branch": branch, "pull_requests": []}
    started = _gate_arguments(tmp_path, run, "main")
    assert (started and started[4:-2]) == (["--all"] if branch == "main" else None)


def _group(workflow_run: dict[str, Any], run_id: int) -> str:
    from ruamel.yaml import YAML

    from tests.ci import _gha_expr

    group = YAML(typ="safe").load(WORKFLOW.read_text())["concurrency"]["group"]
    return _gha_expr.render(group, {"github": {"event": {"workflow_run": workflow_run, "repository": {"default_branch": "dev"}}, "run_id": run_id}})


def test_a_ci_run_that_judges_nothing_never_shares_a_group_with_a_sweep_or_a_pull_request():
    """A pending run is replaced by a newer one of its group. A dev sweep and a pull request's run
    must only be replaced by a run that does the same work (#451)."""
    def ci(event: str, branch: str, pulls: list[dict[str, Any]]) -> dict[str, Any]:
        return {"name": "CI", "event": event, "head_branch": branch, "pull_requests": pulls}

    sweep = [_group(ci("push", "dev", []), run) for run in (1, 2)]
    pull = [_group(ci("pull_request", "fix/7-x", [{"number": 7}]), run) for run in (3, 4)]
    signal = _group({"name": "Merge gate signal", "pull_requests": [{"number": 7}]}, 5)
    other = _group(ci("pull_request", "fix/8-x", [{"number": 8}]), 6)
    nothing = [_group(ci("schedule", "dev", []), run) for run in (7, 8)]
    assert sweep == ["merge-gates-all"] * 2
    assert pull == [signal] * 2 != [other] * 2
    assert len({*nothing, sweep[0], pull[0]}) == 4


@pytest.mark.parametrize("failing,which", [
    ("pulls?state=open", ["--all"]),
    ("workflows/ci.yml/runs", ["--pr", "11"]),
])
def test_a_failed_shared_read_says_ghs_error_and_judges_none(monkeypatch, capsys, failing, which):
    """The reads every pull request needs: their failure names its cause and posts nothing."""
    posted: list[str] = []

    def fake_run(cmd, **_kwargs):
        text = " ".join(cmd)
        if "POST" in text:
            posted.append(text)
        if failing in text:
            raise subprocess.CalledProcessError(1, cmd, stderr="gh: API rate limit exceeded (HTTP 403)")
        if "pulls?state=open" in text:
            return _completed(json.dumps({"number": 11}) + "\n")
        raise AssertionError(cmd)

    monkeypatch.setattr(gate.subprocess, "run", fake_run)
    assert gate.main(["--repo", REPO, "--trunk", "dev", *which]) == 1
    out = capsys.readouterr()
    assert "API rate limit exceeded (HTTP 403)" in out.err
    assert "judged none" in out.out
    assert posted == []


@pytest.mark.parametrize("label,other", DOCUMENTS.values(), ids=DOCUMENTS.keys())
def test_document_decision_belongs_to_one_review_round(monkeypatch, label, other):
    """The administrator who opened the PR can record the owner's decision for this revision."""
    pull = {"number": 7, "user": {"login": "owner"}, "state": "open", "head": {"sha": HEAD, "ref": "docs/7-text"},
            "labels": [{"name": label}], "changed_files": 1}
    when = "2026-01-01T00:00:00Z"
    events = [dict(_label_event("labeled", label, "owner"), id=10, created_at=when)]
    files = [_file("docs/" + label.split("-")[0].upper() + ".ko.md")]
    comment = {"id": 20, "user": {"login": "owner"}, "body": ""}
    comments = [comment]

    def get(path):
        if path.endswith("/pulls/7"):
            return pull
        assert path.endswith("/collaborators/owner/permission")
        return {"permission": "admin"}

    def listing(path):
        return {"pulls/7/files": files, "issues/7/events": events, "issues/7/comments": comments,
                "pulls/7/comments": [], "pulls/7/reviews": []}[path.split("?", 1)[0].removeprefix(f"repos/{REPO}/")]

    monkeypatch.setattr(gate, "gh_json", get)
    monkeypatch.setattr(gate, "_gh_list", listing)
    monkeypatch.setattr(gate, "_head_check_runs", lambda *_: [])
    details = {"closingIssuesReferences": {"nodes": []}}
    monkeypatch.setattr(gate, "_gh_graphql", lambda *_a, **_k: {"pullRequest": details})
    dev = ({"conclusion": "success", "head_sha": OLD}, frozenset())

    def verdict():
        _, statuses, _ = gate.judge(REPO, 7, dev, trunk="dev")
        return statuses[gate.FREEZE_CONTEXT].state

    assert verdict() == "failure"
    comment.update(_record(7, label, 10, 20))
    receipt = comment["body"]
    for replacement in (receipt.replace("#7", "#8"), receipt.replace(label, other), receipt.replace(HEAD, OLD),
                        receipt.replace(REPO, "example/project"), "Approved"):
        comment["body"] = replacement
        assert verdict() == "failure"
    comment["body"] = receipt
    comment["user"] = {"login": "maintainer"}
    assert verdict() == "failure"
    comment["user"] = {"login": "owner"}
    comment["updated_at"] = "2026-01-02T00:00:00Z"
    assert verdict() == "failure"
    comment["updated_at"] = comment["created_at"]
    events[0]["created_at"] = "2026-01-01T00:00:02Z"
    assert verdict() == "failure"
    events[0]["created_at"] = when
    assert verdict() == "success"
    pull["head"]["sha"] = OLD
    assert verdict() == "failure"
    pull["head"]["sha"] = HEAD
    comment["body"] = receipt
    comments.clear()
    assert verdict() == "failure"
    comments.append({**comment, "id": None})
    assert verdict() == "failure"
    comments[:] = [comment]
    assert verdict() == "success"
    files.append(_file("docs/" + other.split("-")[0].upper() + ".md"))
    pull["changed_files"] = 2
    pull["labels"].append({"name": other})
    events.append(dict(_label_event("labeled", other, "owner"), id=11, created_at=when))
    assert verdict() == "failure"
    files.pop()
    pull["changed_files"] = 1
    pull["labels"] = []
    events.append(dict(_label_event("unlabeled", label, "owner"), id=12))
    assert verdict() == "failure"
    pull["html_url"] = "https://example.org/pull/7"
    posted = []
    monkeypatch.setattr(gate, "latest_dev_run", lambda _repo, _trunk: dev)
    monkeypatch.setattr(gate, "_latest_posted", lambda *_: {})
    monkeypatch.setattr(gate, "post_status", lambda repo, sha, context, status, url: posted.append((sha, context, status.state)))
    assert gate.main(["--repo", REPO, "--trunk", "dev", "--pr", "7"]) == 0
    assert (HEAD, gate.FREEZE_CONTEXT, "failure") in posted
    assert {sha for sha, _, _ in posted} == {HEAD}
    pull["labels"] = [{"name": label}]
    events.append(dict(_label_event("labeled", label, "owner"), id=13, created_at=when))
    assert verdict() == "failure"
    comments.append(_record(7, label, 13, 22))
    assert verdict() == "success"
    pull["changed_files"] = 2
    assert verdict() == "failure"


def _large_pr_judge(monkeypatch, *, file_count: int, changed_files: int, base_docs: list[dict[str, Any]],
                    head_docs: list[dict[str, Any]], base_root: list[dict[str, Any]] | None = None,
                    head_root: list[dict[str, Any]] | None = None, root_truncated: bool = False,
                    docs_truncated: bool = False, merge_base: str = "1" * 40,
                    labels: list[str] | None = None, events: list[dict[str, Any]] | None = None,
                    comments: list[dict[str, Any]] | None = None) -> tuple[gate.Status, list[str]]:
    base_sha = "2" * 40
    base_docs_sha = "3" * 40
    head_docs_sha = "4" * 40
    pull = {"number": 2206, "state": "open", "merged": False, "base": {"sha": base_sha},
            "head": {"sha": HEAD, "ref": "refactor/2206-layout"},
            "labels": [{"name": name} for name in (labels or [])],
            "changed_files": changed_files}
    files = [_file(f"src/f{i}.rs") for i in range(file_count)]
    reads: list[str] = []
    trees = {
        merge_base: {"truncated": root_truncated, "tree": base_root if base_root is not None else [
            {"path": "docs", "type": "tree", "mode": "040000", "sha": base_docs_sha},
        ]},
        HEAD: {"truncated": False, "tree": head_root if head_root is not None else [
            {"path": "docs", "type": "tree", "mode": "040000", "sha": head_docs_sha},
        ]},
        base_docs_sha: {"truncated": docs_truncated, "tree": base_docs},
        head_docs_sha: {"truncated": False, "tree": head_docs},
    }

    def get(path: str) -> Any:
        reads.append(path)
        if path.endswith("/pulls/2206"):
            return pull
        if path == f"repos/{REPO}/compare/{base_sha}...{HEAD}":
            return {"merge_base_commit": {"sha": merge_base} if merge_base else {}}
        if "/git/trees/" in path:
            return trees[path.split("/trees/")[1]]
        if path.endswith("/collaborators/owner/permission"):
            return {"permission": "admin"}
        raise AssertionError(path)

    def listing(path: str) -> list[dict[str, Any]]:
        reads.append(path)
        key = path.split("?", 1)[0].removeprefix(f"repos/{REPO}/")
        return {
            "pulls/2206/files": files,
            "issues/2206/events": events or [],
            "issues/2206/comments": comments or [],
            "pulls/2206/comments": [],
            "pulls/2206/reviews": [],
        }[key]

    monkeypatch.setattr(gate, "gh_json", get)
    monkeypatch.setattr(gate, "_gh_list", listing)
    monkeypatch.setattr(gate, "_head_check_runs", lambda *_: [])
    monkeypatch.setattr(gate, "_gh_graphql", lambda *_a, **_k: {"pullRequest": {"closingIssuesReferences": {"nodes": []}}})
    dev = ({"conclusion": "success", "head_sha": OLD}, frozenset())
    _, statuses, _ = gate.judge(REPO, 2206, dev, trunk="main")
    return statuses[gate.FREEZE_CONTEXT], reads


def test_large_pr_with_unchanged_frozen_trees_passes_freeze(monkeypatch):
    docs = [
        {"path": "MANIFESTO.md", "type": "blob", "mode": "100644", "sha": "a" * 40},
        {"path": "ARCHITECTURE.md", "type": "blob", "mode": "100644", "sha": "b" * 40},
    ]
    status, reads = _large_pr_judge(monkeypatch, file_count=3000, changed_files=8890, base_docs=docs, head_docs=docs,
                                    labels=["manifesto-approved"])
    assert status == gate.Status("success", "Manifesto and architecture files unchanged")
    assert not any("/events" in r or "/collaborators/" in r for r in reads)


@pytest.mark.parametrize("change", ["modified", "added", "deleted"])
def test_large_pr_with_changed_frozen_tree_requires_owner_approval(monkeypatch, change):
    orig = {"path": "MANIFESTO.md", "type": "blob", "mode": "100644", "sha": "a" * 40}
    edited = {"path": "MANIFESTO.md", "type": "blob", "mode": "100644", "sha": "f" * 40}
    base_docs, head_docs = {
        "modified": ([orig], [edited]),
        "added": ([], [orig]),
        "deleted": ([orig], []),
    }[change]
    status, _ = _large_pr_judge(monkeypatch, file_count=3000, changed_files=8890, base_docs=base_docs, head_docs=head_docs)
    assert status.state == "failure"
    assert "manifesto-approved" in status.description

    when = "2026-01-01T00:00:00Z"
    events = [dict(_label_event("labeled", "manifesto-approved", "owner"), id=10, created_at=when)]
    comments = [_record(2206, "manifesto-approved", 10, 20)]
    status, _ = _large_pr_judge(monkeypatch, file_count=3000, changed_files=8890, base_docs=base_docs, head_docs=head_docs,
                                labels=["manifesto-approved"], events=events, comments=comments)
    assert status.state == "success"


@pytest.mark.parametrize("case", [
    {"root_truncated": True},
    {"docs_truncated": True},
    {"merge_base": ""},
], ids=["root truncated", "docs truncated", "missing merge base"])
def test_large_pr_tree_fallback_fails_closed_on_incomplete_tree(monkeypatch, case):
    docs = [{"path": "MANIFESTO.md", "type": "blob", "mode": "100644", "sha": "a" * 40}]
    status, _ = _large_pr_judge(monkeypatch, file_count=3000, changed_files=8890, base_docs=docs, head_docs=docs, **case)
    assert status == gate.Status("failure", "Incomplete pull request file list")


def test_partial_file_list_below_cap_fails_closed_without_tree_reads(monkeypatch):
    docs = [{"path": "MANIFESTO.md", "type": "blob", "mode": "100644", "sha": "a" * 40}]
    status, reads = _large_pr_judge(monkeypatch, file_count=1, changed_files=2, base_docs=docs, head_docs=docs)
    assert status == gate.Status("failure", "Incomplete pull request file list")
    assert not any("/compare/" in r or "/git/trees/" in r for r in reads)
