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
    assert {"pull_request", "merge_group"} <= workflow["on"].keys()
    job = workflow["jobs"]["pr-ok"]
    assert job["name"] == "PR OK"
    assert set(job["needs"]) == {*_REQUIRED, *_FLAGS}
    assert set(_FLAGS.values()) <= workflow["jobs"]["detect"]["outputs"].keys()
    return job


def needs_for(*selected):
    outputs = {flag: "true" if job in selected else "false" for job, flag in _FLAGS.items()}
    return {
        "detect": {"result": "success", "outputs": outputs},
        "lint": {"result": "success"},
        **{job: {"result": "success" if job in selected else "skipped"} for job in _FLAGS},
    }


@pytest.mark.parametrize("event", ["pull_request", "merge_group"])
@pytest.mark.parametrize("result", ["success", "skipped", "failure", "cancelled"])
def test_gate_runs_even_after_unsuccessful_dependencies(gate, event, result):
    needs = needs_for(*_FLAGS)
    needs["app"]["result"] = result
    status = {
        "always": True,
        "success": result == "success",
        "failure": result == "failure",
        "cancelled": result == "cancelled",
    }
    context = {"github": {"event_name": event}, "needs": needs, "__status__": status}
    assert gha.condition(gate["if"], context)
    # Without an explicit status check Actions implicitly requires success().
    status["always"] = False
    assert not gha.condition(gate["if"], context)


def run_gate(gate, tmp_path, needs, event="pull_request"):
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
        env={**os.environ, "NEEDS": payload, "GITHUB_EVENT_NAME": event},
        text=True,
        capture_output=True,
    )


@pytest.mark.parametrize("event,tested,result,accepted", [
    ("merge_group", ["Browser service"], "skipped", True),
    ("merge_group", ["Browser task suite"], "skipped", False),
    ("merge_group", ["Browser service"], "cancelled", False),
    ("pull_request", ["Browser service"], "skipped", False),
])
def test_only_queue_entries_can_reuse_the_same_check(gate, tmp_path, event, tested, result, accepted):
    needs = needs_for("browser-service")
    needs["detect"]["outputs"]["tested"] = json.dumps(tested)
    needs["browser-service"]["result"] = result
    assert (run_gate(gate, tmp_path, needs, event).returncode == 0) == accepted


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
