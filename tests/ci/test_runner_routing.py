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
SHARDS = [f"linux-{n}" for n in range(1, 9)]
HEAVY = OWN + ["lina-ci-heavy"]
# Long jobs: on the project's runners they may take only the runners that carry the heavy label.
HEAVY_KEYS = {"lcm-x-tests", "lcm-x-tests-postgres", *SHARDS}
HOSTED = "ubuntu-24.04"
ACTORS = '["owner", "queue[bot]"]'
ROUTED = {
    "ci.yml": {"detect": ["detect"], "lint": ["lint"], "rust": ["rust"], "rust-turn-host": ["rust-turn-host"],
               "ci-scripts": ["ci-scripts"], "linux": SHARDS, "linux-result": ["linux-result"],
               "macos-result": ["macos-result"],
               "diff-checks": ["diff-checks"], "uv-lockfile": ["uv-lockfile"]},
    "lcm-x.yml": {"subtree": ["lcm-x-subtree"], "tests": ["lcm-x-tests"], "tests-postgres": ["lcm-x-tests-postgres"]},
}
ALL_KEYS = [key for jobs in ROUTED.values() for keys in jobs.values() for key in keys]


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


def _own(key: str) -> list[str]:
    return HEAVY if key in HEAVY_KEYS else OWN


@pytest.mark.parametrize("workflow, job, key", _routed())
def test_the_projects_own_runs_use_the_projects_runners(workflow, job, key):
    assert _runner(workflow, job, key, "pull_request") == _own(key)
    assert _runner(workflow, job, key, "push") == _own(key)
    assert _runner(workflow, job, key, "merge_group", actor="queue[bot]") == _own(key)
    assert _runner(workflow, job, key, "workflow_dispatch") == _own(key)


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
    assert _runner(workflow, job, key, "pull_request", keys=[key]) == _own(key)


def test_every_other_job_names_a_github_runner_outright():
    # Every such job is a macOS job, except machine-needs and parity: Docker, systemd and tmux exist only on
    # GitHub's image.
    for workflow, routed in ROUTED.items():
        for job, body in _jobs(workflow).items():
            if job not in routed:
                expected = HOSTED if workflow == "ci.yml" and job in ("machine-needs", "parity") else "macos-latest"
                assert body["runs-on"] == expected, f"{workflow}:{job}"


def test_the_test_jobs_check_for_pgvector_on_the_projects_runners():
    for workflow, job in (("ci.yml", "linux"), ("lcm-x.yml", "tests"), ("lcm-x.yml", "tests-postgres")):
        steps = [s for s in _jobs(workflow)[job]["steps"] if "pgvector" in s.get("name", "")]
        assert len(steps) == 1, f"{workflow}:{job}"
        assert steps[0]["if"] == "runner.environment == 'self-hosted'"
        assert "vector.control" in steps[0]["run"]


def test_only_the_long_jobs_ask_for_the_heavy_label():
    for workflow, routed in ROUTED.items():
        for job, keys in routed.items():
            for key in keys:
                asked = _runner(workflow, job, key, "pull_request")
                assert ("lina-ci-heavy" in asked) == (key in HEAVY_KEYS), f"{workflow}:{key}"
                assert _runner(workflow, job, key, "pull_request", head="stranger/r") == HOSTED
