"""A red dev run needs a unique merge and a second failure on that merge."""

from dataclasses import replace
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from scripts.ci import revert_run
from scripts.ci.auto_revert import Merge, blocker, reproduction
from tests.ci._gha_expr import condition
from tests.ci.test_nightly_issue import Repo

WORKFLOWS = Path(__file__).resolve().parents[2] / ".github/workflows"
RUN = {"event": "push", "head_branch": "dev", "head_sha": "merge", "run_number": 20,
       "run_attempt": 1, "conclusion": "failure", "path": ".github/workflows/ci.yml"}
GREEN = {**RUN, "run_number": 10, "head_sha": "parent", "conclusion": "success"}
MERGE = Merge("merge", ("parent", "topic"), (42,), ("app/a",))


def test_only_the_previous_run_of_the_same_kind_can_clear_the_first_parent():
    assert blocker(RUN, [RUN, GREEN], MERGE) is None
    nightly = {**RUN, "event": "schedule"}
    assert blocker(nightly, [GREEN], MERGE)
    assert blocker(nightly, [{**GREEN, "event": "schedule"}], MERGE) is None
    for change in ({"head_sha": "older"}, {"head_sha": "topic"}, {"conclusion": "failure"},
                   {"conclusion": None}, {"head_branch": "main"}):
        assert blocker(RUN, [{**GREEN, **change}], MERGE)
    assert blocker(RUN, [GREEN, {**RUN, "run_number": 16}], MERGE)


@pytest.mark.parametrize(("change", "reason"), [
    ({"parents": ("parent",)}, "merge"), ({"pulls": ()}, "PR"), ({"pulls": (42, 43)}, "PR"),
    ({"tip": "later"}, "depend"), ({"paths": ()}, "clean"),
    ({"paths": ("new.sql", "services/store/migrations/old.sql")}, "migration"),
])
def test_no_candidate_when_unsafe(change, reason):
    assert reason in blocker(RUN, [GREEN], replace(MERGE, **change))


def test_reproduction_needs_the_same_failed_jobs_on_attempt_two():
    retry = {**RUN, "run_attempt": 2}
    assert reproduction(retry, {"Lint"}, {"Lint"}) is None
    assert "flaky" in reproduction({**retry, "conclusion": "success"}, {"Lint"}, set())
    assert reproduction(retry, {"Lint"}, {"Other"})
    assert reproduction(retry, {"Lint", "Build"}, {"Lint"})
    assert reproduction(retry, set(), set())
    assert reproduction(RUN, {"Lint"}, {"Lint"})
    assert reproduction({**retry, "conclusion": "cancelled"}, {"Lint"}, {"Lint"})


@pytest.mark.parametrize(("change", "starts"), [
    ({}, True), ({"event": "schedule"}, True), ({"event": "pull_request"}, False),
    ({"event": "workflow_dispatch"}, False), ({"event": "merge_group"}, False),
    ({"head_branch": "main"}, False), ({"conclusion": "success"}, False),
    ({"run_attempt": 2}, False), ({"path": ".github/workflows/other.yml"}, False),
])
def test_only_the_initial_dev_failure_can_request_a_retry(change, starts):
    workflow = YAML(typ="safe").load((WORKFLOWS / "auto-revert.yml").read_text())
    trigger = workflow["on"]["workflow_run"]
    assert trigger["workflows"] == ["CI"] and trigger["types"] == ["completed"]
    ctx = {"github": {"event": {"workflow_run": {**RUN, **change}}}}
    assert condition(workflow["jobs"]["investigate"]["if"], ctx) is starts


@pytest.mark.parametrize(("changes", "reports"), [
    ({}, False), ({"run_attempt": 2}, True), ({"conclusion": "success"}, True),
    ({"path": ".github/workflows/release.yml"}, True), ({"event": "push"}, False),
])
def test_nightly_report_leaves_only_the_first_ci_failure_to_auto_revert(changes, reports):
    workflow = YAML(typ="safe").load((WORKFLOWS / "nightly-ci.yml").read_text())
    ctx = {"github": {"event": {"workflow_run": {**RUN, "event": "schedule", **changes}}}}
    assert condition(workflow["jobs"]["report"]["if"], ctx) is reports


@pytest.mark.parametrize("event", ["push", "schedule"])
def test_attempts_share_an_issue_and_nightly_recovery_closes_it(event):
    repo = Repo()
    repo.run(7, "failure", ["Lint"], event=event)
    issue = revert_run.track(repo, "o/r", repo.runs[7])
    assert revert_run.track(repo, "o/r", repo.runs[7]) == issue
    assert len(repo.issues) == 1 and repo.comments[0][0] == issue
    if event == "schedule":
        repo.run(7, "success")
        revert_run.report(repo, "o/r", 7)
        assert repo.issues[0]["state"] == "closed"


@pytest.mark.parametrize(("changes", "eligible"), [
    ({}, True), ({"head_sha": "different"}, False), ({"run_attempt": 3}, False),
    ({"conclusion": "success"}, False),
])
def test_rerun_cannot_authorize_a_different_commit_or_a_later_attempt(monkeypatch, changes, eligible):
    run = {**RUN, "id": 7}
    attempts = [run]

    def api(path, method="GET"):
        if path.partition("?")[0].endswith("/jobs"):
            return {"jobs": [{"name": "Lint", "conclusion": "failure"}]}
        if method == "POST" and path.endswith("/rerun-failed-jobs"):
            attempts.append({**run, "run_attempt": 2, "status": "completed", **changes})
            return None
        return attempts[-1]

    monkeypatch.setattr(revert_run.time, "sleep", lambda seconds: None)
    assert (revert_run.retry_once(api, "o/r", run) is None) is eligible
    assert len(attempts) == 2


def test_candidate_restores_the_first_parent_on_a_new_branch_only(tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    git = revert_run.git
    git("init", "-b", "dev")
    git("config", "user.name", "test")
    git("config", "user.email", "test@example.org")
    git("commit", "--allow-empty", "-m", "base")
    original = git("rev-parse", "HEAD^{tree}").strip()
    git("switch", "-c", "topic")
    Path("change").write_text("content")
    git("add", "change")
    git("commit", "-m", "change")
    git("switch", "dev")
    git("merge", "--no-ff", "topic", "-m", "merge")
    sha = git("rev-parse", "HEAD").strip()
    run = {**RUN, "head_sha": sha, "html_url": "https://ci/7"}
    writes = {}

    def api(path, method="GET", body=None):
        route = path.removeprefix("repos/o/r/")
        if method == "POST":
            writes[route] = body
            if route == "pulls":
                return {"number": 43, "base": {"sha": sha}, "head": {"sha": "inverse"}}
            return {"sha": "inverse"}
        if route == "git/ref/heads/dev":
            return {"object": {"sha": sha}}
        return [{"number": 42, "merged_at": "today", "base": {"ref": "dev"}, "merge_commit_sha": sha}]

    merge = revert_run.candidate(api, "o/r", run)
    assert merge.paths == ("change",) and merge.pulls == (42,)
    monkeypatch.setenv("ISSUE", "9")
    monkeypatch.setenv("PULL", "42")
    revert_run.publish(api, "o/r", run)
    commit = writes["git/commits"]
    assert commit["tree"] == original and commit["parents"] == [sha]
    assert writes["git/refs"] == {"ref": f"refs/heads/revert/dev-{sha}", "sha": "inverse"}
    assert writes["pulls"]["draft"] and writes["pulls"]["base"] == "dev"
    assert "Closes #9" in writes["pulls"]["body"]
    assert set(writes) == {"git/commits", "git/refs", "pulls", "issues/43/labels"}
