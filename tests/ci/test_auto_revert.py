"""Only an isolated, independently reproduced failure may authorize a repair."""

import json
import subprocess
from dataclasses import replace
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from scripts.ci import revert_run
from scripts.ci.auto_revert import Merge, blocker, reproduction
from tests.ci._gha_expr import condition, evaluate
from tests.ci.test_nightly_issue import Repo

WORKFLOWS = Path(__file__).resolve().parents[2] / ".github/workflows"
RUN = {"event": "push", "head_branch": "main", "head_sha": "merge", "run_number": 20,
       "run_attempt": 1, "conclusion": "failure", "path": ".github/workflows/ci.yml"}
GREEN = {**RUN, "run_number": 10, "head_sha": "parent", "conclusion": "success"}
MERGE = Merge("merge", ("parent", "topic"), (42,), ("apps/a",))


@pytest.mark.parametrize("change", ["none", "tip", "retry", "diagnostic", "repair"])
def test_recheck_evidence_and_test_the_repair(monkeypatch, change):
    run = {**RUN, "id": 7}
    probes = []

    def api(path):
        if "git/ref/" in path:
            return {"object": {"sha": "later" if change == "tip" and probes else "merge"}}
        if "workflows/" in path:
            return {"workflow_runs": [{**GREEN, "run_number": 1, "head_sha": "old"}, GREEN]}
        if "/attempts/" in path:
            return {"jobs": [{"name": "Lint", "conclusion": "failure"}]}
        assert path == "repos/o/r/actions/runs/7"
        return {**run, "run_attempt": 3 if change == "retry" else 2, "status": "completed"}

    def probe(api, repo, branch, sha, job):
        assert (repo, branch, job) == ("o/r", "main", "Lint")
        probes.append(sha)
        return "failure" if sha == "merge" or change == "repair" else ""

    def search(green, tip, check, evidence):
        assert (green, tip, evidence) == ("parent", "merge", "failure")
        assert check([tip]) == [evidence]
        return tip

    monkeypatch.setattr(revert_run, "search", search)
    monkeypatch.setattr(revert_run.revert_probe, "probe", probe)
    monkeypatch.setattr(revert_run.revert_probe, "signature",
                        lambda api, repo, run_id, attempt, job: "other" if change == "diagnostic" and attempt == 2 else "failure")
    if change in {"tip", "retry", "diagnostic"}:
        with pytest.raises(revert_run.Unproved):
            revert_run.identify(api, "o/r", run)
        assert probes == (["merge"] if change == "tip" else [])
        return
    assert revert_run.identify(api, "o/r", run) == "merge"
    if change == "repair":
        with pytest.raises(revert_run.Unproved, match="still fails"):
            revert_run.verify_repair(api, "o/r", run, "repair")
    else:
        revert_run.verify_repair(api, "o/r", run, "repair")
    assert probes == ["merge", "repair"]


@pytest.mark.parametrize("change", ["none", "head", "base", "fork", "ready", "moved", "refused"])
def test_auto_merge_only_for_the_verified_draft(monkeypatch, change):
    sha = "a" * 40
    monkeypatch.setenv("SHA", sha)
    monkeypatch.setenv("PULL", "43")
    writes = []

    def api(path, method="GET", body=None):
        if path.endswith("/pulls/43"):
            return {"node_id": "PR", "state": "open", "draft": True,
                    "base": {"repo": {"full_name": "o/r"}, "ref": "main", "sha": "later" if change == "base" else "merge"},
                    "head": {"repo": {"full_name": "fork/r" if change == "fork" else "o/r"},
                             "ref": "revert/main-merge", "sha": "other" if change == "head" else sha}}
        if path.endswith("/git/ref/heads/main"):
            return {"object": {"sha": "later" if writes and change == "moved" else "merge"}}
        assert path == "graphql" and method == "POST"
        writes.append(body["variables"])
        if len(writes) == 1:
            assert "markPullRequestReadyForReview" in body["query"]
            pr = {"id": "PR", "isDraft": change == "ready", "headRefOid": sha}
            return {"data": {"markPullRequestReadyForReview": {"pullRequest": pr}}}
        assert "expectedHeadOid:$sha" in body["query"] and "mergeMethod:MERGE" in body["query"]
        request = None if change == "refused" else {"mergeMethod": "MERGE"}
        pr = {"id": "PR", "headRefOid": sha, "autoMergeRequest": request}
        return {"data": {"enablePullRequestAutoMerge": {"pullRequest": pr}}}

    if change == "none":
        revert_run.finish(api, "o/r", RUN)
    else:
        with pytest.raises(revert_run.Unproved):
            revert_run.finish(api, "o/r", RUN)
    count = 2 if change in {"none", "refused"} else int(change in {"ready", "moved"})
    assert writes == [{"id": "PR"}, {"id": "PR", "sha": sha}][:count]


def test_only_publish_and_finish_can_mint_app_tokens():
    workflow = YAML(typ="safe").load(WORKFLOWS / "auto-revert.yml")
    assert workflow["permissions"] == {}
    jobs = workflow["jobs"]
    for name, job in jobs.items():
        assert job["permissions"].get("contents") in (None, "read")
        tokens = [step for step in job["steps"] if "create-github-app-token" in step.get("uses", "")]
        assert len(tokens) == int(name in {"publish", "finish"})
        if tokens:
            assert job["permissions"] == {"contents": "read"}
            assert job["steps"][0]["with"]["persist-credentials"] is False
            assert "ref" not in job["steps"][0]["with"]
    assert jobs["verify"]["needs"] == "publish"
    assert jobs["verify"]["permissions"] == {"contents": "read", "actions": "write"}
    assert set(jobs["finish"]["needs"]) == {"publish", "verify"}
    for result in ("success", "skipped", "failure", "cancelled"):
        ctx = {"needs": {"publish": {"result": "success"}, "verify": {"result": result}},
               "__status__": {"always": True}}
        assert condition(jobs["finish"]["if"], ctx) is (result == "success")


def test_only_the_previous_run_of_the_same_kind_can_clear_the_first_parent():
    assert blocker(RUN, [RUN, GREEN], MERGE) is None
    nightly = {**RUN, "event": "schedule"}
    assert blocker(nightly, [GREEN], MERGE)
    assert blocker(nightly, [{**GREEN, "event": "schedule"}], MERGE) is None
    for change in ({"head_sha": "older"}, {"head_sha": "topic"}, {"conclusion": "failure"},
                   {"conclusion": None}, {"head_branch": "dev"}):
        assert blocker(RUN, [{**GREEN, **change}], MERGE)
    assert blocker(RUN, [GREEN, {**RUN, "run_number": 16}], MERGE)


@pytest.mark.parametrize(("change", "reason"), [
    ({"parents": ("parent",)}, "merge"), ({"pulls": ()}, "PR"), ({"pulls": (42, 43)}, "PR"),
    ({"tip": "later"}, "depend"), ({"paths": ()}, "clean"),
    ({"paths": ("new.sql", "storage/postgres/migrations/old.sql")}, "migration"),
    ({"paths": (".github/workflows/quick.yml",)}, "workflow"),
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
    ({"event": "workflow_dispatch"}, False), ({"event": "workflow_call"}, False),
    ({"head_branch": "dev"}, False), ({"head_branch": "feature/1-x"}, False), ({"conclusion": "success"}, False),
    ({"run_attempt": 2}, False), ({"path": ".github/workflows/other.yml"}, False),
])
@pytest.mark.parametrize("default", ["main", "dev"])
def test_only_the_initial_trunk_failure_can_request_a_retry(change, starts, default):
    """The trunk is the default branch: dev until the rename, main after it. Both names start the workflow."""
    workflow = YAML(typ="safe").load((WORKFLOWS / "auto-revert.yml").read_text())
    trigger = workflow["on"]["workflow_run"]
    assert trigger["workflows"] == ["CI", "Quick"] and trigger["types"] == ["completed"]
    assert set(trigger["branches"]) == {"dev", "main"}
    swap = {"main": default, "dev": "main" if default == "dev" else "dev"}
    run = {**RUN, **change}
    run["head_branch"] = swap.get(run["head_branch"], run["head_branch"])
    ctx = {"github": {"event": {"workflow_run": run, "repository": {"default_branch": default}}}}
    assert condition(workflow["jobs"]["investigate"]["if"], ctx) is starts
    run["path"] = change.get("path", ".github/workflows/quick.yml")
    assert condition(workflow["jobs"]["investigate"]["if"], ctx) is (starts and default == "main" and run["event"] == "push")


@pytest.mark.parametrize(("result", "event", "branch", "sweeps"), [
    ("success", "push", "main", True), ("failure", "push", "main", True),
    ("cancelled", "push", "main", True), ("skipped", "push", "main", False), ("success", "schedule", "main", False),
    ("success", "push", "dev", False),
])
def test_sweep_after_main_retry_even_if_reporting_failed(result, event, branch, sweeps):
    workflow = YAML(typ="safe").load((WORKFLOWS / "auto-revert.yml").read_text())
    sweep = workflow["jobs"]["sweep"]
    ctx = {"github": {"event": {"workflow_run": {"id": 42, "event": event, "head_branch": branch, "head_sha": "untrusted"},
                                "repository": {"default_branch": "main"}}},
           "needs": {"investigate": {"result": result}}, "__status__": {"always": True, "success": result == "success"}}
    assert sweep["needs"] == "investigate"
    assert condition(sweep["if"], ctx) is sweeps
    assert evaluate(sweep["steps"][0]["with"]["ref"], ctx) == "main"
    assert evaluate(sweep["steps"][-1]["env"]["INVESTIGATED_RUN_ID"], ctx) == 42
    assert evaluate(sweep["steps"][-1]["env"]["INVESTIGATED_SHA"], ctx) == ctx["github"]["event"]["workflow_run"]["head_sha"]


def test_sweep_propagates_gate_failure(tmp_path):
    workflow = YAML(typ="safe").load((WORKFLOWS / "auto-revert.yml").read_text())
    sweep = workflow["jobs"]["sweep"]
    step = sweep["steps"][-1]
    assert not sweep.get("continue-on-error") and not step.get("continue-on-error")
    script = """python3() { printf '%s\\n' "$@"; return 17; }\n""" + step["run"]
    result = subprocess.run(["bash", "-e", "-c", script], cwd=tmp_path, capture_output=True, text=True,
                            env={"GITHUB_REPOSITORY": "o/r"})
    assert result.stdout.splitlines()[:6] == ["scripts/ci/codex_review_gate.py", "--repo", "o/r", "--trunk", "main", "--all"]
    assert result.returncode == 17


@pytest.mark.parametrize(("changes", "reports"), [
    ({}, False), ({"run_attempt": 2}, True), ({"conclusion": "success"}, True),
    ({"path": ".github/workflows/release.yml"}, True), ({"event": "push"}, False),
    ({"head_branch": "dev"}, True),
])
def test_nightly_report_leaves_only_the_first_ci_failure_to_auto_revert(changes, reports):
    workflow = YAML(typ="safe").load((WORKFLOWS / "nightly-ci.yml").read_text())
    ctx = {"github": {"event": {"workflow_run": {**RUN, "event": "schedule", **changes},
                                "repository": {"default_branch": "main"}}}}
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


@pytest.mark.parametrize("workflow", ["CI", "Quick"])
def test_main_push_retries_only_failed_jobs_even_after_another_merge(tmp_path, monkeypatch, workflow):
    repo = Repo()
    repo.run(7, "failure", ["Build"], event="push", workflow=workflow)
    run = {**repo.runs[7], "path": f".github/workflows/{workflow.lower()}.yml"}
    event = tmp_path / "event.json"
    event.write_text(json.dumps({"workflow_run": run}))
    output = tmp_path / "output"
    retries = []

    def api(path, method="GET", body=None):
        if path == "repos/o/r/actions/runs/7/rerun-failed-jobs" and method == "POST":
            retries.append(path)
            repo.runs[7].update(run_attempt=2, status="completed")
            return None
        return repo(path, method, body)

    monkeypatch.setenv("GITHUB_REPOSITORY", "o/r")
    monkeypatch.setenv("GITHUB_EVENT_PATH", str(event))
    monkeypatch.setenv("GITHUB_OUTPUT", str(output))
    monkeypatch.setattr(revert_run, "_gh", api)
    monkeypatch.setattr(revert_run, "candidate", lambda *_: replace(MERGE, tip="later"))
    monkeypatch.setattr(revert_run.time, "sleep", lambda seconds: None)
    monkeypatch.setattr(revert_run.sys, "argv", ["revert_run", "investigate"])
    revert_run.main()
    assert "manually" in repo.comments[-1][1]
    revert_run.main()  # A replay of the first event sees the existing retry.
    assert len(retries) == 1
    assert output.read_text().splitlines() == ["issue=500", "issue=500"]
    monkeypatch.setattr(revert_run.sys, "argv", ["revert_run", "publish"])
    revert_run.main()  # No publication even if invoked directly without a pull output.


def test_candidate_restores_the_first_parent_on_a_new_branch_only(tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    git = revert_run.git
    git("init", "-b", "main")
    git("config", "user.name", "test")
    git("config", "user.email", "test@example.org")
    git("commit", "--allow-empty", "-m", "base")
    original = git("rev-parse", "HEAD^{tree}").strip()
    git("switch", "-c", "topic")
    Path("change").write_text("content")
    git("add", "change")
    git("commit", "-m", "change")
    git("switch", "main")
    git("merge", "--no-ff", "topic", "-m", "merge")
    sha = git("rev-parse", "HEAD").strip()
    side = git("rev-parse", "HEAD^2").strip()
    run = {**RUN, "event": "schedule", "head_sha": sha, "html_url": "https://ci/7"}
    writes = {}

    def api(path, method="GET", body=None):
        route = path.removeprefix("repos/o/r/")
        if method == "POST":
            writes[route] = body
            if route == "pulls":
                return {"number": 43, "base": {"sha": sha}, "head": {"sha": "inverse"}, "draft": True}
            return {"sha": "inverse"}
        if route == "git/ref/heads/main":
            return {"object": {"sha": sha}}
        return [{"number": 42, "merged_at": "today", "base": {"ref": "main"}, "merge_commit_sha": sha, "head": {"sha": side}},
                {"number": 41, "merged_at": "today", "base": {"ref": "dev"}, "merge_commit_sha": sha}]

    merge = revert_run.candidate(api, "o/r", run)
    assert merge.paths == ("change",) and merge.pulls == (42,)
    monkeypatch.setenv("ISSUE", "9")
    monkeypatch.setenv("PULL", "42")
    monkeypatch.setenv("CULPRIT", sha)
    monkeypatch.setenv("GITHUB_OUTPUT", str(tmp_path / "out"))
    revert_run.publish(api, "o/r", run)
    commit = writes["git/commits"]
    assert commit["tree"] == original and commit["parents"] == [sha]
    assert writes["git/refs"] == {"ref": f"refs/heads/revert/main-{sha}", "sha": "inverse"}
    assert writes["pulls"]["draft"] and writes["pulls"]["base"] == "main"
    assert "Closes #9" in writes["pulls"]["body"]
    assert writes["issues/43/labels"] == {"labels": ["main-red-fix"]}
    assert set(writes) == {"git/commits", "git/refs", "pulls", "issues/43/labels"}


@pytest.mark.parametrize(("repository", "branch", "acts"), [
    ({"default_branch": "main"}, "main", True), ({"default_branch": "dev"}, "dev", True), ({}, "main", True),
    ({"default_branch": "main"}, "dev", False), ({"default_branch": "dev"}, "main", False), ({}, "dev", False),
])
def test_only_a_run_of_the_default_branch_is_investigated(tmp_path, monkeypatch, repository, branch, acts):
    """A run of the former or a future trunk name is never reverted: only the default branch is (main without one)."""
    event = tmp_path / "event.json"
    event.write_text(json.dumps({"repository": repository, "workflow_run": {**RUN, "event": "schedule", "head_branch": branch}}))
    monkeypatch.setenv("GITHUB_REPOSITORY", "o/r")
    monkeypatch.setenv("GITHUB_EVENT_PATH", str(event))
    monkeypatch.setattr(revert_run.sys, "argv", ["revert_run", "publish"])
    published = []
    monkeypatch.setattr(revert_run, "publish", lambda api, repo, run: published.append(run["head_branch"]))
    revert_run.main()
    assert published == ([branch] if acts else [])
