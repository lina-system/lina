"""Which runner a job of ci.yml asks for (docs/ci.md, "Runners").

The Linux jobs may run on the project's own runners, and only for the project's own runs.
Each case renders the real ``runs-on`` of the real workflow files.
"""

from __future__ import annotations

from pathlib import Path

import pytest

from ruamel.yaml import YAML

from tests.ci import _gha_expr as gha

REPO = Path(__file__).resolve().parents[2]
X64 = (["self-hosted", "linux", "x64", "lina-ci"], "ubuntu-24.04")
ARM64 = (["self-hosted", "linux", "arm64", "lina-ci"], "ubuntu-24.04-arm")
ACTORS = '["owner", "queue[bot]"]'
# Each routed job has its own project label set and GitHub fallback, by architecture.
ROUTED = {
    "ci.yml": {
        "detect": ["detect"], "lint": ["lint"], "rust": ["rust"], "diff-checks": ["diff-checks"],
        "rust-arm64": ["rust-arm64"], "app-arm64": ["app-arm64"],
        "binaries-x64": ["binaries-x64"], "binaries-arm64": ["binaries-arm64"],
    },
    "engine.yml": {"test": ["engine-tests"]},
}
X64_HEAVY = (["self-hosted", "linux", "x64", "lina-ci", "lina-ci-heavy"], "ubuntu-24.04")
ARCH = {"rust-arm64": ARM64, "app-arm64": ARM64, "binaries-arm64": ARM64, "test": X64_HEAVY}
ALL_KEYS = [key for jobs in ROUTED.values() for keys in jobs.values() for key in keys]


def _own(job: str) -> list[str]:
    return ARCH.get(job, X64)[0]


def _hosted(job: str) -> str:
    return ARCH.get(job, X64)[1]


def _jobs(name: str) -> dict:
    return YAML(typ="safe").load((REPO / ".github" / "workflows" / name).read_text(encoding="utf-8"))["jobs"]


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
    return {"github": github, "vars": variables}


def _routed():
    for workflow, jobs in ROUTED.items():
        for job, keys in jobs.items():
            for key in keys:
                yield pytest.param(workflow, job, key, id=f"{workflow}:{key}")


def _runner(workflow: str, job: str, key: str, event: str, **kwargs) -> object:
    return gha.render(_jobs(workflow)[job]["runs-on"], _context(event, key=key, **kwargs))


@pytest.mark.parametrize("workflow, job, key", list(_routed()))
def test_the_projects_own_runs_use_the_projects_runners(workflow, job, key):
    assert _runner(workflow, job, key, "pull_request") == _own(job)
    assert _runner(workflow, job, key, "push") == _own(job)
    assert _runner(workflow, job, key, "merge_group", actor="queue[bot]") == _own(job)
    assert _runner(workflow, job, key, "workflow_dispatch") == _own(job)


@pytest.mark.parametrize("workflow, job, key", list(_routed()))
def test_anyone_elses_run_stays_on_a_github_runner(workflow, job, key):
    assert _runner(workflow, job, key, "pull_request", head="stranger/r") == _hosted(job)
    assert _runner(workflow, job, key, "pull_request", author="stranger") == _hosted(job)
    assert _runner(workflow, job, key, "pull_request", actor="stranger") == _hosted(job)
    assert _runner(workflow, job, key, "pull_request", trigger="stranger") == _hosted(job)
    assert _runner(workflow, job, key, "push", actor="stranger") == _hosted(job)
    assert _runner(workflow, job, key, "workflow_dispatch", ref="refs/heads/other") == _hosted(job)


@pytest.mark.parametrize("workflow, job, key", list(_routed()))
def test_the_variables_switch_routing_off(workflow, job, key):
    assert _runner(workflow, job, key, "pull_request", actors=None) == _hosted(job)
    assert _runner(workflow, job, key, "pull_request", keys=[]) == _hosted(job)
    assert _runner(workflow, job, key, "pull_request", keys=[k for k in ALL_KEYS if k != key]) == _hosted(job)
    assert _runner(workflow, job, key, "pull_request", keys=[key]) == _own(job)


def test_every_other_job_names_a_github_runner_outright():
    # Every such job is a macOS job, except the app's two jobs, which install browser and
    # simulator packages with apt, CI script tests, which build a venv, and Engine contract, which needs bun.
    for workflow, routed in ROUTED.items():
        for job, body in _jobs(workflow).items():
            if job not in routed:
                if workflow == "engine.yml":
                    # The add-on rows name their GitHub runner in the matrix; Engine checks runs on GitHub's.
                    expected = "${{ matrix.os }}" if job == "native" else "ubuntu-24.04"
                else:
                    expected = "ubuntu-24.04" if job in ("app", "app-glasses", "ci-scripts", "engine_contract") else "macos-latest"
                assert body["runs-on"] == expected, f"{workflow}:{job}"



def test_the_hosted_only_engine_skips_stay_off_the_projects_runners():
    # Upstream tests that fail one run in a few on GitHub's runners skip themselves when LINA_HOSTED_RUNNER is 1
    # (docs/core/engine.md); on the project's runners they run.
    step = next(s for s in _jobs("engine.yml")["test"]["steps"] if s.get("name") == "Run the tests")
    value = step["env"]["LINA_HOSTED_RUNNER"]
    assert gha.render(value, {"runner": {"environment": "github-hosted"}}) == "1"
    assert gha.render(value, {"runner": {"environment": "self-hosted"}}) == ""
