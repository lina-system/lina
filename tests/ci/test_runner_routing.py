"""Which runner a job of ci.yml and lcm-x.yml asks for (docs/ci.md, "Runners").

The Linux jobs may run on the project's own runners, and only for the project's own runs.
Each case renders the real ``runs-on`` of the real workflow files.
"""

from __future__ import annotations

from pathlib import Path

import pytest

import hermes_yaml as yaml

from tests.ci import _gha_expr as gha

REPO = Path(__file__).resolve().parents[2]
OWN = ["self-hosted", "linux", "x64", "lina-ci"]
HOSTED = "ubuntu-24.04"
ACTORS = '["owner", "queue[bot]"]'
SHARDS = [f"linux-{n}" for n in range(1, 9)]
ROUTED = {
    "ci.yml": {"detect": ["detect"], "lint": ["lint"], "rust": ["rust"], "linux": SHARDS, "linux-result": ["linux-result"],
               "catalog": ["catalog"], "diff-checks": ["diff-checks"], "prune-check": ["prune-check"],
               "ocx-omo": ["ocx-omo"], "uv-lockfile": ["uv-lockfile"]},
    "lcm-x.yml": {"subtree": ["lcm-x-subtree"], "tests": ["lcm-x-tests"], "tests-postgres": ["lcm-x-tests-postgres"]},
}
ALL_KEYS = [key for jobs in ROUTED.values() for keys in jobs.values() for key in keys]
# Linux jobs that never use the project's runners: the upgrade suites install with the real
# installer and may need Docker, which those runners do not have.
GITHUB_ONLY_LINUX = {("ci.yml", "upgrade")}


def _jobs(name: str) -> dict:
    return yaml.safe_load((REPO / ".github" / "workflows" / name).read_text(encoding="utf-8"))["jobs"]


def _context(event: str, *, actor: str = "owner", trigger: str | None = None, author: str = "owner",
             head: str = "o/r", ref: str = "refs/heads/dev", actors: str | None = ACTORS,
             keys: list[str] | None = None, key: str = "lint") -> dict:
    github = {"event_name": event, "repository": "o/r", "actor": actor,
              "triggering_actor": trigger or actor, "ref": ref, "event": {}}
    if event == "pull_request":
        github["event"] = {"pull_request": {"head": {"repo": {"full_name": head}}, "user": {"login": author}}}
    listed = ALL_KEYS if keys is None else keys
    variables = {} if actors is None else {"LINA_CI_TRUSTED_ACTORS": actors,
                                           "LINA_CI_SELF_HOSTED_JOBS": "[" + ", ".join(f'"{k}"' for k in listed) + "]"}
    slice_ = int(key.rsplit("-", 1)[1]) if key in SHARDS else 1
    return {"github": github, "vars": variables, "matrix": {"slice": slice_}}


def _routed():
    for workflow, jobs in ROUTED.items():
        for job, keys in jobs.items():
            for key in keys:
                yield pytest.param(workflow, job, key, id=f"{workflow}:{key}")


def _runner(workflow: str, job: str, key: str, event: str, **kwargs) -> object:
    return gha.render(_jobs(workflow)[job]["runs-on"], _context(event, key=key, **kwargs))


@pytest.mark.parametrize("workflow, job, key", _routed())
def test_the_projects_own_runs_use_the_projects_runners(workflow, job, key):
    assert _runner(workflow, job, key, "pull_request") == OWN
    assert _runner(workflow, job, key, "push") == OWN
    assert _runner(workflow, job, key, "merge_group", actor="queue[bot]") == OWN
    assert _runner(workflow, job, key, "workflow_dispatch") == OWN


@pytest.mark.parametrize("workflow, job, key", _routed())
def test_anyone_elses_run_stays_on_a_github_runner(workflow, job, key):
    assert _runner(workflow, job, key, "pull_request", head="stranger/r") == HOSTED
    assert _runner(workflow, job, key, "pull_request", author="stranger") == HOSTED
    assert _runner(workflow, job, key, "pull_request", actor="stranger") == HOSTED
    assert _runner(workflow, job, key, "pull_request", trigger="stranger") == HOSTED
    assert _runner(workflow, job, key, "push", actor="stranger") == HOSTED
    assert _runner(workflow, job, key, "workflow_dispatch", ref="refs/heads/other") == HOSTED


@pytest.mark.parametrize("workflow, job, key", _routed())
def test_the_variables_switch_routing_off(workflow, job, key):
    assert _runner(workflow, job, key, "pull_request", actors=None) == HOSTED
    assert _runner(workflow, job, key, "pull_request", keys=[]) == HOSTED
    assert _runner(workflow, job, key, "pull_request", keys=[k for k in ALL_KEYS if k != key]) == HOSTED
    assert _runner(workflow, job, key, "pull_request", keys=[key]) == OWN


def test_every_other_job_names_a_github_runner_outright():
    for workflow, routed in ROUTED.items():
        for job, body in _jobs(workflow).items():
            if job not in routed:
                want = HOSTED if (workflow, job) in GITHUB_ONLY_LINUX else "macos-latest"
                assert body["runs-on"] == want, f"{workflow}:{job}"


def test_the_test_jobs_check_for_pgvector_on_the_projects_runners():
    for workflow, job in (("ci.yml", "linux"), ("lcm-x.yml", "tests"), ("lcm-x.yml", "tests-postgres")):
        steps = [s for s in _jobs(workflow)[job]["steps"] if "pgvector" in s.get("name", "")]
        assert len(steps) == 1, f"{workflow}:{job}"
        assert steps[0]["if"] == "runner.environment == 'self-hosted'"
        assert "vector.control" in steps[0]["run"]
