"""scripts/ci/cancel_dequeued.py: a deleted queue branch stops its runs that are still going, and nothing else."""

from __future__ import annotations

import subprocess

from scripts.ci.cancel_dequeued import cancel

BRANCH = "gh-readonly-queue/dev/pr-1934-e711823"
OWN_RUN = "99"
DELETED_AT = "2026-12-23T22:25:43Z"


class Repo:
    def __init__(self, runs, finished_meanwhile=()):
        self.runs = runs
        self.finished = set(finished_meanwhile)
        self.cancelled: list[int] = []

    def __call__(self, path, method="GET"):
        if method == "POST":
            run_id = int(path.split("/")[-2])
            if run_id in self.finished:
                raise subprocess.CalledProcessError(1, "gh", stderr="gh: Cannot cancel a workflow run that is completed. (HTTP 409)")
            self.cancelled.append(run_id)
            return None
        if path.endswith(f"/actions/runs/{OWN_RUN}"):
            return {"created_at": DELETED_AT}
        branch = path.split("branch=")[1].split("&")[0]
        return {"workflow_runs": [r for r in self.runs if r["head_branch"] == branch]}


def run(run_id, status, branch=BRANCH, event="merge_group", created_at="2026-12-23T21:44:12Z"):
    return {"id": run_id, "status": status, "head_branch": branch, "event": event, "created_at": created_at}


def test_a_deleted_queue_branch_cancels_only_its_running_runs():
    repo = Repo([run(1, "in_progress"), run(2, "queued"), run(3, "completed"),
                 run(4, "in_progress", branch="gh-readonly-queue/dev/pr-1963-abc"), run(5, "waiting")],
                finished_meanwhile={5})
    assert cancel(repo, "o/r", BRANCH, OWN_RUN) == [1, 2]
    assert repo.cancelled == [1, 2]


def test_an_entry_queued_again_on_the_same_base_keeps_its_new_runs():
    repo = Repo([run(1, "in_progress"), run(2, "queued", created_at=DELETED_AT),
                 run(3, "queued", created_at="2026-12-23T22:29:04Z")])
    assert cancel(repo, "o/r", BRANCH, OWN_RUN) == [1]
    assert repo.cancelled == [1]


def test_another_branch_cancels_nothing():
    repo = Repo([run(1, "in_progress", branch="feat/x")])
    assert cancel(repo, "o/r", "feat/x", OWN_RUN) == []
    assert repo.cancelled == []
