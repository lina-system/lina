"""Replay the required PR OK check with the results GitHub supplies to its runner."""

import json
import os
import subprocess
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from tests.ci import _gha_expr as gha

_WORKFLOW = Path(__file__).resolve().parents[2] / ".github/workflows/ci.yml"
_FLAGS = {
    "ci-scripts": "ci_scripts",
    "storage": "ci_scripts",
    "app": "app",
    "app-glasses": "glasses",
    "helper-macos": "helper",
    "browser": "browser",
    "browser-service": "browser_service",
}
_REQUIRED = ("detect", "lint")


@pytest.fixture(scope="module")
def gate():
    workflow = YAML(typ="safe").load(_WORKFLOW)
    assert "pull_request" in workflow["on"]
    assert "merge_group" not in workflow["on"]
    assert "tested" not in workflow["jobs"]["detect"]["outputs"]
    job = workflow["jobs"]["pr-ok"]
    assert job["name"] == "PR OK"
    assert set(job["needs"]) == {*_REQUIRED, *_FLAGS}
    assert set(_FLAGS.values()) <= workflow["jobs"]["detect"]["outputs"].keys()
    return job


def needs_for(*selected):
    """One flag can select several jobs. Naming one of them selects them all."""
    flags = {_FLAGS[job] for job in selected}
    selected = {job for job, flag in _FLAGS.items() if flag in flags}
    outputs = {flag: "true" if flag in flags else "false" for flag in _FLAGS.values()}
    return {
        "detect": {"result": "success", "outputs": outputs},
        "lint": {"result": "success"},
        **{job: {"result": "success" if job in selected else "skipped"} for job in _FLAGS},
    }


@pytest.mark.parametrize("result", ["success", "skipped", "failure", "cancelled"])
def test_gate_runs_even_after_unsuccessful_dependencies(gate, result):
    needs = needs_for(*_FLAGS)
    needs["app"]["result"] = result
    status = {
        "always": True,
        "success": result == "success",
        "failure": result == "failure",
        "cancelled": result == "cancelled",
    }
    context = {"github": {"event_name": "pull_request"}, "needs": needs, "__status__": status}
    assert gha.condition(gate["if"], context)
    # Without an explicit status check Actions implicitly requires success().
    status["always"] = False
    assert not gha.condition(gate["if"], context)


def run_gate(gate, tmp_path, needs):
    (step,) = gate["steps"]
    assert step.get("shell", "bash") == "bash"
    context = {"needs": needs, "__status__": {"success": True, "always": True}}
    assert gha.condition(step.get("if"), context)
    assert not step.get("continue-on-error", False)
    assert not gate.get("continue-on-error", False)
    env = {**gate.get("env", {}), **step.get("env", {})}
    payload = gha.render(env["NEEDS"], context)
    assert json.loads(payload) == needs
    return subprocess.run(
        ["bash", "-eo", "pipefail", "-c", gha.render(step["run"], context)],
        cwd=tmp_path,
        env={**os.environ, "NEEDS": payload, "GITHUB_EVENT_NAME": "pull_request"},
        text=True,
        capture_output=True,
    )


def test_prior_success_cannot_authorize_a_selected_job_skip(gate, tmp_path):
    needs = needs_for("browser-service")
    needs["detect"]["outputs"]["tested"] = json.dumps(["Browser service"])
    needs["browser-service"]["result"] = "skipped"
    assert run_gate(gate, tmp_path, needs).returncode != 0


@pytest.mark.parametrize("selected", [(), tuple(_FLAGS), *((job,) for job in _FLAGS)])
def test_accepts_success_and_expected_skips(gate, tmp_path, selected):
    run = run_gate(gate, tmp_path, needs_for(*selected))
    assert run.returncode == 0, run.stdout + run.stderr


@pytest.mark.parametrize("job", [*_REQUIRED, *_FLAGS])
@pytest.mark.parametrize("result", ["failure", "cancelled", "skipped"])
def test_required_or_selected_job_must_succeed(gate, tmp_path, job, result):
    needs = needs_for(*_FLAGS)
    needs[job]["result"] = result
    assert run_gate(gate, tmp_path, needs).returncode != 0


@pytest.mark.parametrize("job", _FLAGS)
@pytest.mark.parametrize("result", ["success", "failure", "cancelled"])
def test_unselected_job_must_be_skipped(gate, tmp_path, job, result):
    needs = needs_for()
    needs[job]["result"] = result
    assert run_gate(gate, tmp_path, needs).returncode != 0


@pytest.mark.parametrize("job", [*_REQUIRED, *_FLAGS])
def test_missing_job_fails_even_when_unselected(gate, tmp_path, job):
    needs = needs_for()
    del needs[job]
    assert run_gate(gate, tmp_path, needs).returncode != 0


@pytest.mark.parametrize("flag", _FLAGS.values())
def test_missing_flag_cannot_authorize_a_skip(gate, tmp_path, flag):
    needs = needs_for()
    del needs["detect"]["outputs"][flag]
    assert run_gate(gate, tmp_path, needs).returncode != 0
