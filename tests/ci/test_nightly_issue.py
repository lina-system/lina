"""scripts/ci/nightly_issue.py: one issue stays open while the trunk's nightly run is red, and the next green run closes it."""

from __future__ import annotations

from scripts.ci.nightly_issue import report


class Repo:
    def __init__(self):
        self.runs: dict[int, dict] = {}
        self.issues: list[dict] = []
        self.comments: list[tuple[int, str]] = []

    def run(self, run_id, conclusion, failed=(), event="schedule", workflow="CI", branch="main"):
        self.runs[run_id] = {"id": run_id, "name": workflow, "event": event, "conclusion": conclusion, "run_attempt": 1,
                             "head_branch": branch,
                             "head_sha": "abcdef1234", "html_url": f"https://ci/{run_id}",
                             "jobs": [{"name": n, "conclusion": "failure"} for n in failed] + [{"name": "Lint", "conclusion": "success"}]}

    def __call__(self, path, method="GET", body=None):
        route = path.split("?")[0]
        if "page=2" in path:
            return {"jobs": []} if route.endswith("/jobs") else []
        if method == "POST" and route.endswith("/issues"):
            issue = {**body, "number": 500 + len(self.issues), "state": "open"}
            self.issues.append(issue)
            return issue
        if method == "POST":
            self.comments.append((int(route.split("/")[-2]), body["body"]))
            return body
        if method == "PATCH":
            next(i for i in self.issues if i["number"] == int(route.split("/")[-1]))["state"] = body["state"]
            return None
        if route.endswith("/milestones"):
            return [{"title": "Upkeep (rolling)", "number": 9}]
        if route.endswith("/issues"):
            return [i for i in self.issues if i["state"] == "open"]
        if route.endswith("/jobs"):
            return {"jobs": self.runs[int(route.split("/")[-4])]["jobs"]}
        return self.runs[int(route.split("/")[-1])]


def test_red_nights_keep_one_issue_and_a_green_night_closes_it():
    repo = Repo()
    repo.run(1, "failure", failed=["Rust tests (macOS)"])
    assert report(repo, "o/r", 1) == "opened #500"
    [issue] = repo.issues
    assert issue["title"] == "CI: the nightly CI run on main is red" and issue["milestone"] == 9 and "`Rust tests (macOS)`" in issue["body"]
    repo.run(2, "failure", failed=["Engine add-on and binary (darwin-arm64)"])
    assert report(repo, "o/r", 2) == "commented on #500"
    assert len(repo.issues) == 1
    repo.run(3, "success")
    assert report(repo, "o/r", 3) == "closed #500"
    assert repo.issues[0]["state"] == "closed"
    repo.run(4, "success")
    assert report(repo, "o/r", 4) == "green, no issue open"


def test_a_run_that_is_not_nightly_changes_nothing():
    repo = Repo()
    repo.run(1, "failure", failed=["Lint"], event="push")
    assert report(repo, "o/r", 1) == "not a nightly run"
    assert repo.issues == [] and repo.comments == []


def test_a_green_night_of_one_workflow_leaves_the_other_workflows_issue_open():
    repo = Repo()
    repo.run(1, "failure", failed=["Engine (macos-arm64)"], workflow="Release")
    assert report(repo, "o/r", 1) == "opened #500"
    repo.run(2, "success", workflow="CI")
    assert report(repo, "o/r", 2) == "green, no issue open"
    assert repo.issues[0]["state"] == "open" and repo.issues[0]["title"] == "CI: the nightly Release run on main is red"
    repo.run(3, "success", workflow="Release")
    assert report(repo, "o/r", 3) == "closed #500"


def test_an_issue_opened_before_the_rename_stays_the_one_issue_until_main_is_green():
    repo = Repo()
    repo.run(1, "failure", failed=["Lint"], branch="dev")
    assert report(repo, "o/r", 1) == "opened #500"
    assert repo.issues[0]["title"] == "CI: the nightly CI run on dev is red"
    repo.run(2, "failure", failed=["Lint"])
    assert report(repo, "o/r", 2) == "commented on #500"
    assert len(repo.issues) == 1
    repo.run(3, "success")
    assert report(repo, "o/r", 3) == "closed #500"
