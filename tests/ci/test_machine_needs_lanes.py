"""Every need a test can declare is promised by a CI job (tests/_fixtures/machine_needs.py).

``needs("docker")`` skips a test where the machine has no Docker. If no lane promised Docker,
the test would be skipped on every lane and every check would stay green, so: every need is
promised (``--provides``) by some job of ci.yml, every promise names a known need, the job
that runs the Docker, systemd and tmux tests selects every file declaring them, and its
result gates the required Linux check.
"""

from __future__ import annotations

import re
from pathlib import Path

import pytest

from scripts.ci.list_needs_tests import files_needing
from tests._fixtures.machine_needs import NEEDS
from tests.ci import workflow_steps

ROOT = Path(__file__).resolve().parents[2]
_PROVIDES = re.compile(r"--provides[ =]([^\s\"']+)")
# What only GitHub's image has; the machine-needs job runs the tests that declare these.
_GITHUB_IMAGE_ONLY = {"docker", "systemd", "tmux"}


def _jobs() -> dict:
    yaml = pytest.importorskip("hermes_yaml")
    return yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8-sig"))["jobs"]


def _promised_by(job: dict) -> set[str]:
    return {
        need
        for step in job.get("steps", [])
        for value in _PROVIDES.findall(step.get("run", ""))
        for need in value.split(",")
    }


def test_every_need_is_promised_by_a_job_and_every_promise_is_a_known_need():
    promised = {name: _promised_by(job) for name, job in _jobs().items()}
    every = set().union(*promised.values())

    assert set(NEEDS) - every == set(), "a need no lane promises is skipped on every lane"
    assert every - set(NEEDS) == set(), promised


def _needs_job_run_step(jobs: dict) -> dict:
    steps = [s for s in jobs["machine-needs"]["steps"] if "--provides" in s.get("run", "")]
    assert len(steps) == 1, "missing/ambiguous machine-needs test step"
    return steps[0]


def test_the_machine_needs_job_runs_every_file_declaring_its_needs_on_the_slices_condition():
    jobs = _jobs()
    job = jobs["machine-needs"]
    assert job["if"] == jobs["linux"]["if"]
    assert _GITHUB_IMAGE_ONLY <= _promised_by(job)

    ctx = {"needs": {"detect": {"result": "success", "outputs": {"python": "true"}}}}
    selected = workflow_steps.selected_files(_needs_job_run_step(jobs), ctx, ROOT)
    expected = {p.relative_to(ROOT).as_posix() for p in files_needing(_GITHUB_IMAGE_ONLY, ROOT / "tests")}

    assert expected, "no test file declares docker, systemd or tmux"
    assert selected == expected


@pytest.mark.parametrize("python, needs_result, passes", [
    ("true", "success", True),
    ("true", "failure", False),
    ("true", "skipped", False),
    ("false", "skipped", True),
])
def test_the_machine_needs_job_gates_the_required_linux_check(python, needs_result, passes):
    jobs = _jobs()
    aggregate = next(j for j in jobs.values() if j.get("name") == "Python tests (Linux)")
    assert "machine-needs" in aggregate["needs"]
    step = next(s for s in aggregate["steps"] if s.get("name", "").startswith("Every Linux slice"))
    ctx = {"needs": {
        "detect": {"result": "success", "outputs": {"python": python, "rust": "false", "catalog": "false"}},
        "linux": {"result": "success" if python == "true" else "skipped"},
        "catalog": {"result": "skipped"},
        "machine-needs": {"result": needs_result},
    }}
    if passes:
        workflow_steps.outputs(step, ctx)
    else:
        with pytest.raises(AssertionError):
            workflow_steps.outputs(step, ctx)
