"""scripts/ci/flaky_checks.py: a check that failed and then passed on one tree is recorded once, with its tests, and a
test recorded twice within a week gets one Upkeep issue."""

from __future__ import annotations

import re
import urllib.error
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from scripts.ci import flaky_checks
from scripts.ci.flaky_checks import LEDGER_TITLE, failed_tests, record

NOW = datetime(2026, 12, 19, 12, tzinfo=timezone.utc)
LOGS = {
    11: "2026-12-18T08:20:01.1Z test desk::work_search_finds_related_work ... FAILED\n"
        "2026-12-18T08:20:01.2Z test desk::other ... ok\n",
    12: "##[error]Process completed with exit code 100.\n",
    21: "test desk::work_search_finds_related_work ... FAILED\n",
    23: "test desk::other ... ok\n##[error]The operation was canceled.\n",
    61: "test desk::work_search_finds_related_work ... FAILED\n",
}


class Repo:
    """The GitHub API of one repository: CI runs with their jobs per attempt, issues and their comments."""

    def __init__(self):
        self.runs: dict[int, dict] = {}
        self.jobs: dict[tuple[int, int], list[dict]] = {}
        self.issues: list[dict] = []
        self.comments: dict[int, list[dict]] = {}
        self.annotations: dict[int, str] = {}
        self.unlisted: set[int] = set()
        self.listing_lags = False

    def open_issue(self, body, number=None):
        number = number or 100 + len(self.issues)
        issue = {**body, "number": number, "state": "open", "html_url": f"https://issue/{number}"}
        self.issues.append(issue)
        return issue

    def before_create(self, body):
        pass

    def before_comment(self, issue):
        pass

    def run(self, run_id, tree, conclusion, jobs_per_attempt, event="push", branch="main"):
        self.runs[run_id] = {"id": run_id, "run_attempt": len(jobs_per_attempt), "conclusion": conclusion,
                             "event": event, "head_branch": branch, "workflow_id": 7, "created_at": "2026-12-18T10:00:00Z",
                             "head_commit": {"tree_id": tree}, "html_url": f"https://ci/{run_id}"}
        for attempt, jobs in enumerate(jobs_per_attempt, 1):
            self.jobs[(run_id, attempt)] = [
                {"id": job_id, "name": name, "conclusion": result, "completed_at": "2026-12-18T08:20:00Z"}
                for job_id, name, result in jobs]

    def __call__(self, path, method="GET", body=None):
        route, _, query = path.partition("?")
        parts = route.split("/")
        params = dict(p.split("=", 1) for p in query.split("&") if "=" in p)
        page = int(params.get("page", 1))
        if method == "POST" and route.endswith("/issues"):
            self.before_create(body)
            issue = self.open_issue(body)
            if self.listing_lags:
                self.unlisted.add(issue["number"])
            return issue
        if method == "POST":
            self.before_comment(int(parts[-2]))
            self.comments.setdefault(int(parts[-2]), []).append(body)
            return body
        if method == "PATCH":
            next(i for i in self.issues if i["number"] == int(parts[-1]))["state"] = body["state"]
            return None
        if route.endswith("/comments"):
            return list(self.comments.get(int(parts[-2]), []))[(page - 1) * 100:page * 100]
        if page > 1:
            return {"jobs": [], "workflow_runs": []} if "actions" in route else []
        if route.endswith("/annotations"):
            return [{"message": self.annotations[int(parts[-2])]}] if int(parts[-2]) in self.annotations else []
        if route.endswith("/milestones"):
            return [{"title": "Rolling", "number": 9}]
        if route.endswith("/issues"):
            return sorted((i for i in self.issues if (params.get("state") == "all" or i["state"] == "open")
                           and i["number"] not in self.unlisted),
                          key=lambda i: i["number"])
        if route.endswith("/jobs"):
            return {"jobs": self.jobs[(int(parts[-4]), int(parts[-2]))]}
        if route.endswith("/runs"):
            return {"workflow_runs": [r for r in self.runs.values() if r["conclusion"] == params["status"]]}
        return self.runs[int(parts[-1])]


def _record(repo, run_id):
    return record(repo, LOGS.__getitem__, "o/r", run_id, NOW)


def test_the_test_names_of_each_runners_failure_lines():
    log = ("2026-12-18T08:20:01.1Z test a::b ... FAILED\n"
           "FAILED tests/ci/test_x.py::test_y - AssertionError\n"
           "(fail) provider login > refreshes [12.30ms]\n"
           "  1) [phone] › tests/talk.spec.ts:22:3 › a to-do opens ─────\n"
           "not ok 3 - ledger keeps order\n"
           "test a::b ... FAILED\n"
           "test a::c ... ok\n")
    assert failed_tests(log) == ["a::b", "tests/ci/test_x.py::test_y", "provider login > refreshes",
                                 "tests/talk.spec.ts:22:3 › a to-do opens", "ledger keeps order"]


def test_a_rerun_and_a_push_of_the_same_tree_are_recorded_and_the_repeat_gets_one_issue():
    repo = Repo()
    # A rerun: attempt 1 failed in Linux workspace (hash:1/3) and Core talk (browser), attempt 2 passed.
    repo.run(1, "tree-a", "success", [
        [(11, "Linux workspace (hash:1/3)", "failure"), (12, "Core talk (browser)", "failure"), (13, "Lint", "success")],
        [(14, "Linux workspace (hash:1/3)", "success"), (15, "Core talk (browser)", "success"), (16, "Lint", "success")],
    ])
    assert len(_record(repo, 1)) == 2
    [ledger] = repo.issues
    assert ledger["title"] == LEDGER_TITLE
    first = "".join(c["body"] for c in repo.comments[100])
    assert "desk::work_search_finds_related_work" in first and "(the log names no test)" in first

    # Recording the same run again writes nothing new.
    assert _record(repo, 1) == []

    # Only a later push of tree-b can establish that the failed check recovered.
    repo.run(2, "tree-b", "failure", [[(21, "Linux workspace (hash:1/3)", "failure")]])
    repo.run(3, "tree-c", "success", [[(31, "Linux workspace (hash:1/3)", "success")]])
    assert _record(repo, 3) == []
    repo.run(4, "tree-b", "success", [[(41, "Linux workspace (hash:1/3)", "success")]])
    wrote = _record(repo, 4)
    [upkeep] = repo.issues[1:]
    assert upkeep["title"] == "ci: flaky desk::work_search_finds_related_work"
    assert upkeep["milestone"] == 9 and "## Done when" in upkeep["body"]
    assert any(line.startswith("issue #101") for line in wrote)

    # A third record of the same test opens no second issue.
    repo.run(5, "tree-b", "success", [[(51, "Linux workspace (hash:1/3)", "success")]])
    repo.run(6, "tree-d", "success", [
        [(61, "Linux workspace (hash:1/3)", "failure")], [(62, "Linux workspace (hash:1/3)", "success")]])
    _record(repo, 6)
    assert len(repo.issues) == 2


def test_a_check_that_failed_on_both_trees_or_a_failed_run_is_not_flaky():
    repo = Repo()
    repo.run(1, "tree-a", "failure", [[(11, "Linux workspace (hash:1/3)", "failure")], [(12, "Linux workspace (hash:1/3)", "failure")]])
    assert _record(repo, 1) == []
    repo.run(2, "tree-a", "success", [[(21, "Lint", "success")]])
    assert _record(repo, 2) == []
    assert repo.issues == []


def test_two_recorders_that_open_a_ledger_at_once_write_into_the_oldest_one():
    repo = Repo()
    # Another tree's recorder opened its ledger (#50) just before this one opens #100.
    repo.before_create = lambda body: body["title"] == LEDGER_TITLE and repo.open_issue(body, number=50)
    repo.run(1, "tree-a", "success", [[(11, "Linux workspace (hash:1/3)", "failure")], [(12, "Linux workspace (hash:1/3)", "success")]])
    _record(repo, 1)
    [(rival, rival_state), (mine, mine_state)] = [(i["number"], i["state"]) for i in repo.issues]
    assert (rival, rival_state, mine_state) == (50, "open", "closed")
    assert 50 in repo.comments and mine not in repo.comments


def test_a_ledger_the_issue_list_does_not_show_yet_still_gets_the_record():
    repo = Repo()
    # GitHub lists a new issue some seconds after creating it.
    repo.listing_lags = True
    repo.run(1, "tree-a", "success", [[(11, "Linux workspace (hash:1/3)", "failure")], [(12, "Linux workspace (hash:1/3)", "success")]])
    _record(repo, 1)
    [ledger] = repo.issues
    assert ledger["state"] == "open" and ledger["number"] in repo.comments


def test_a_ledger_past_a_thousand_comments_still_records_each_job_once():
    repo = Repo()
    repo.run(1, "tree-a", "success", [[(11, "Linux workspace (hash:1/3)", "failure")], [(12, "Linux workspace (hash:1/3)", "success")]])
    _record(repo, 1)
    [ledger] = repo.issues
    repo.comments[ledger["number"]][:0] = [{"body": "a reply"}] * 1000
    assert _record(repo, 1) == []


def test_two_recorders_that_write_the_same_test_at_once_open_its_upkeep_issue():
    repo = Repo()
    repo.run(1, "tree-a", "success", [[(11, "Linux workspace (hash:1/3)", "failure")], [(12, "Linux workspace (hash:1/3)", "success")]])
    repo.run(2, "tree-b", "failure", [[(21, "Linux workspace (hash:1/3)", "failure")]])
    repo.run(4, "tree-b", "success", [[(41, "Linux workspace (hash:1/3)", "success")]])
    repo.open_issue({"title": LEDGER_TITLE, "body": ""})

    # Tree b's recorder runs whole between tree a's read of the ledger and its comment.
    def rival(_issue):
        repo.before_comment = lambda _issue: None
        _record(repo, 4)

    repo.before_comment = rival
    _record(repo, 1)
    assert [i["title"] for i in repo.issues[1:]] == ["ci: flaky desk::work_search_finds_related_work"]


def test_a_rerun_opens_the_upkeep_issue_an_earlier_attempt_failed_to_open():
    repo = Repo()
    repo.run(1, "tree-a", "success", [[(11, "Linux workspace (hash:1/3)", "failure")], [(12, "Linux workspace (hash:1/3)", "success")]])
    _record(repo, 1)
    repo.run(2, "tree-b", "failure", [[(21, "Linux workspace (hash:1/3)", "failure")]])
    repo.run(4, "tree-b", "success", [[(41, "Linux workspace (hash:1/3)", "success")]])

    def unavailable(body):
        if body["title"] != LEDGER_TITLE:
            raise OSError("issues API unavailable")

    repo.before_create = unavailable
    try:
        _record(repo, 4)
    except OSError:
        pass
    repo.before_create = lambda body: None
    assert _record(repo, 4) == ["issue #101 for desk::work_search_finds_related_work"]


def test_the_test_names_of_node_tests_spec_report():
    log = ("2026-12-18T08:20:01.1Z \u2716 ledger keeps order (0.47ms)\n"
           "\u25b6 suite\n  \u2716 inner fails (0.03ms)\n\u2716 suite (0.11ms)\n"
           "\u2716 failing tests:\n\n"
           "test at toolbox/skills/a/scripts/x.test.mjs:2:1\n\x1b[31m\u2716 ledger keeps order (0.47ms)\x1b[39m\n"
           "  AssertionError [ERR_ASSERTION]: 1 == 2\n\n"
           "2026-12-18T08:20:01.2Z test at toolbox/skills/a/scripts/x.test.mjs:4:38\n"
           "2026-12-18T08:20:01.2Z \u2716 inner fails (0.03ms)\n")
    assert failed_tests(log) == ["ledger keeps order", "inner fails"]


def test_every_attempt_of_a_failed_run_of_the_same_tree_is_compared():
    repo = Repo()
    # Run 2 failed Rust tests in attempt 1 and Lint in attempt 2; run 4 passed both on the same tree.
    repo.run(2, "tree-b", "failure", [[(21, "Linux workspace (hash:1/3)", "failure")],
                                      [(22, "Linux workspace (hash:1/3)", "success"), (12, "Lint", "failure")]])
    repo.run(4, "tree-b", "success", [[(41, "Linux workspace (hash:1/3)", "success"), (42, "Lint", "success")]])
    wrote = _record(repo, 4)
    assert sorted(line.split(" (job")[0] for line in wrote) == ["ledger: Lint", "ledger: Linux workspace (hash:1/3)"]


@pytest.mark.parametrize("event", ["push", "pull_request"])
def test_a_check_that_recovered_in_an_attempt_before_the_last_is_recorded(event):
    repo = Repo()
    # Attempt 1 fails Rust tests and Lint, attempt 2 passes Rust tests but fails Lint, attempt 3 reruns only Lint.
    repo.run(1, "tree-a", "success", [[(11, "Linux workspace (hash:1/3)", "failure"), (12, "Lint", "failure")],
                                      [(14, "Linux workspace (hash:1/3)", "success"), (21, "Lint", "failure")],
                                      [(16, "Lint", "success")]], event=event)
    wrote = _record(repo, 1)
    ledger = sorted(line.split(" (job")[0] for line in wrote if line.startswith("ledger: "))
    assert ledger == ["ledger: Lint", "ledger: Lint", "ledger: Linux workspace (hash:1/3)"]



def test_a_log_that_cannot_be_read_fails_the_run_instead_of_recording_no_tests(monkeypatch):
    class Unavailable:
        def open(self, request, timeout):
            raise urllib.error.HTTPError(request.full_url, 503, "Service Unavailable", {}, None)

    monkeypatch.setenv("GH_TOKEN", "t")
    monkeypatch.setattr(urllib.request, "build_opener", lambda *handlers: Unavailable())
    repo = Repo()
    repo.run(1, "tree-a", "success", [[(11, "Linux workspace (hash:1/3)", "failure")], [(12, "Linux workspace (hash:1/3)", "success")]])
    with pytest.raises(urllib.error.HTTPError):
        record(repo, flaky_checks._job_log("o/r"), "o/r", 1, NOW)
    assert not any(repo.comments.values())

    # The next run of the workflow, with the log readable, records the job with its tests.
    _record(repo, 1)
    assert "desk::work_search_finds_related_work" in "".join(c["body"] for c in sum(repo.comments.values(), []))


def test_a_failure_after_the_pass_on_the_same_tree_is_not_recorded():
    repo = Repo()
    repo.run(4, "tree-b", "success", [[(41, "Linux workspace (hash:1/3)", "success")]])
    repo.run(2, "tree-b", "failure", [[(21, "Linux workspace (hash:1/3)", "failure")]])
    repo.jobs[(4, 1)][0]["completed_at"] = "2026-12-18T09:10:00Z"
    repo.jobs[(2, 1)][0]["completed_at"] = "2026-12-18T10:10:00Z"
    assert _record(repo, 4) == []


def test_one_test_flaky_on_two_platforms_gets_one_upkeep_issue():
    repo = Repo()
    repo.run(1, "tree-a", "success", [[(11, "Linux workspace (hash:1/3)", "failure")], [(12, "Linux workspace (hash:1/3)", "success")]])
    _record(repo, 1)
    repo.run(6, "tree-d", "success", [[(61, "macOS workspace (hash:1/2)", "failure")], [(62, "macOS workspace (hash:1/2)", "success")]])
    _record(repo, 6)
    [upkeep] = repo.issues[1:]
    assert upkeep["title"] == "ci: flaky desk::work_search_finds_related_work"
    assert "Linux workspace (hash:1/3)" in upkeep["body"] and "macOS workspace (hash:1/2)" in upkeep["body"]


def test_a_job_that_failed_in_a_cancelled_run_of_the_same_tree_is_recorded():
    repo = Repo()
    repo.run(2, "tree-b", "cancelled", [[(21, "Linux workspace (hash:1/3)", "failure"), (22, "Lint", "cancelled")]])
    repo.run(4, "tree-b", "success", [[(41, "Linux workspace (hash:1/3)", "success"), (42, "Lint", "success")]])
    assert [line.split(" (job")[0] for line in _record(repo, 4)] == ["ledger: Linux workspace (hash:1/3)"]


def test_the_runs_of_a_forge_merge_candidate_write_no_issue():
    repo = Repo()
    # The request failed, the recheck of the same tree passed when its failed job ran again, then its merge passed on `main` too.
    asked = {"event": "workflow_dispatch"}
    repo.run(1, "tree-a", "failure", [[(11, "Linux workspace (hash:1/3)", "failure")]], branch="lina-checks-a", **asked)
    repo.run(2, "tree-a", "success", [[(12, "Linux workspace (hash:1/3)", "failure")], [(13, "Linux workspace (hash:1/3)", "success")]],
             branch="lina-checks-a-2", **asked)
    repo.run(3, "tree-a", "success", [[(31, "Linux workspace (hash:1/3)", "success")]], event="push")
    assert _record(repo, 2) == [] and _record(repo, 3) == []
    assert repo.issues == []
    # Any other run somebody starts by hand still counts.
    repo.run(4, "tree-b", "failure", [[(21, "Linux workspace (hash:1/3)", "failure")]], **asked)
    repo.run(5, "tree-b", "success", [[(41, "Linux workspace (hash:1/3)", "success")]], **asked)
    assert [line.split(" (job")[0] for line in _record(repo, 5)] == ["ledger: Linux workspace (hash:1/3)"]


def test_pull_request_runs_are_compared_only_with_their_own_attempts():
    repo = Repo()
    # Two runs of one branch head: the merges they tested differ when the base moved in between.
    repo.run(2, "tree-b", "failure", [[(21, "Linux workspace (hash:1/3)", "failure")]], event="pull_request")
    repo.run(4, "tree-b", "success", [[(41, "Linux workspace (hash:1/3)", "success")]], event="pull_request")
    assert _record(repo, 4) == []
    repo.run(5, "tree-b", "success", [[(41, "Linux workspace (hash:1/3)", "success")]])
    assert _record(repo, 5) == []
    # A rerun tests the same merge.
    repo.run(1, "tree-a", "success", [[(11, "Linux workspace (hash:1/3)", "failure")], [(12, "Linux workspace (hash:1/3)", "success")]],
             event="pull_request")
    assert [line.split(" (job")[0] for line in _record(repo, 1)] == ["ledger: Linux workspace (hash:1/3)"]


def test_unrelated_events_neither_record_retries_nor_supply_failures_to_pushes():
    repo = Repo()
    repo.run(1, "tree-a", "success", [[(11, "Lint", "failure")], [(12, "Lint", "success")]], event="other")
    repo.run(2, "tree-a", "failure", [[(21, "Lint", "failure")]], event="other")
    repo.run(3, "tree-a", "success", [[(31, "Lint", "success")]])
    assert _record(repo, 1) == []
    assert _record(repo, 3) == []
    assert repo.issues == []


def test_a_gate_over_cancelled_or_failed_parts_is_not_recorded_itself():
    repo = Repo()
    # The run was cancelled and each gate over its cancelled parts failed.
    repo.run(2, "tree-b", "cancelled", [[(22, "App tests (unit)", "cancelled"),
                                         (12, "App (build, test and capture)", "failure"),
                                         (14, "PR OK", "failure")]])
    repo.run(4, "tree-b", "success", [[(41, "App tests (unit)", "success"),
                                       (42, "App (build, test and capture)", "success"),
                                       (44, "PR OK", "success")]])
    assert _record(repo, 4) == []

    # A part that failed is recorded once, with its test, and its gate is not.
    repo.run(5, "tree-e", "failure", [[(21, "App tests (unit)", "failure"),
                                       (12, "App (build, test and capture)", "failure"),
                                       (14, "PR OK", "failure")]])
    repo.run(6, "tree-e", "success", [[(51, "App tests (unit)", "success"),
                                       (52, "App (build, test and capture)", "success"),
                                       (54, "PR OK", "success")]])
    assert _record(repo, 6) == ["ledger: App tests (unit) (job 21, tests ['desk::work_search_finds_related_work'])"]


def test_a_part_that_hit_its_time_limit_is_recorded_and_one_cancelled_with_its_run_is_not():
    repo = Repo()
    # GitHub concludes both as cancelled; only the job's annotation tells them apart.
    repo.run(2, "tree-b", "failure", [[(23, "App tests (browser-1)", "cancelled"),
                                       (24, "App tests (browser-2)", "cancelled"),
                                       (12, "App (build, test and capture)", "failure")]])
    repo.annotations = {23: "The job has exceeded the maximum execution time of 30m0s",
                        24: "The run was canceled by @github-actions[bot]."}
    repo.run(4, "tree-b", "success", [[(41, "App tests (browser-1)", "success"),
                                       (42, "App tests (browser-2)", "success"),
                                       (43, "App (build, test and capture)", "success")]])
    assert _record(repo, 4) == ["ledger: App tests (browser-1) (job 23, tests [])"]


def _only_reads_results(job):
    return all("uses" not in step and (
        re.search(r"needs\.\w+\.result", str(step.get("env")))
        or (step.get("env") == {"NEEDS": "${{ toJSON(needs) }}"} and '.get("result")' in step["run"])
    ) for step in job["steps"])


def test_of_all_failed_ci_jobs_only_those_that_just_read_the_result_of_others_are_not_recorded():
    workflow = Path(__file__).resolve().parents[2] / ".github/workflows/ci.yml"
    jobs = []
    for job in YAML(typ="safe").load(workflow.read_text(encoding="utf-8-sig"))["jobs"].values():
        if "uses" in job:
            called = workflow.parents[2] / job["uses"]
            for part in YAML(typ="safe").load(called.read_text(encoding="utf-8-sig"))["jobs"].values():
                jobs.append({**part, "name": f"{job['name']} / {part['name']}"})
        else:
            jobs.append(job)
    repo = Repo()
    repo.run(2, "tree-b", "failure", [[(200 + i, job["name"], "failure") for i, job in enumerate(jobs)]])
    repo.run(4, "tree-b", "success", [[(400 + i, job["name"], "success") for i, job in enumerate(jobs)]])
    record(repo, lambda job: "", "o/r", 4, NOW)
    recorded = {entry["check"] for entry in flaky_checks.records(sum(repo.comments.values(), []))}
    readers = {job["name"] for job in jobs if _only_reads_results(job)}
    assert {job["name"] for job in jobs} - recorded == readers == flaky_checks.GATES
