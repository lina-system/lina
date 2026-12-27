"""Replay dispatch through the reusable jobs."""

import subprocess
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from scripts.ci.revert_probe import JOBS, QUICK
from tests.ci import _gha_expr as gha

_DIR = Path(__file__).resolve().parents[2] / ".github/workflows"
_PROBE = YAML(typ="safe").load(_DIR / "revert-probe.yml")
_CI = YAML(typ="safe").load(_DIR / "ci.yml")
_SHA = "ab" * 20
_GITHUB = {"event_name": "workflow_dispatch", "run_id": 123, "ref": "refs/heads/main"}
_STATUS = {"always": True, "cancelled": False}


def test_probe_cannot_authorize_release_or_replace_a_pending_main_run():
    required = {"type": "string", "required": True}
    assert set(_PROBE["on"]) == {"workflow_dispatch"}
    assert _PROBE["name"] != _CI["name"]
    assert _CI["on"]["workflow_dispatch"] is None
    assert _CI["on"]["workflow_call"] == {"inputs": {"target": required, "probe_job": required}}
    inputs = _PROBE["on"]["workflow_dispatch"]["inputs"]
    assert set(inputs) == {"target", "probe_job"}
    for spec in inputs.values():
        assert required.items() <= spec.items()
    assert _PROBE["permissions"] == {"contents": "read"}
    assert "concurrency" not in _PROBE
    group = _CI["concurrency"]["group"]
    normal = gha.render(group, {"github": _GITHUB})
    assert normal == gha.render(group, {"github": {**_GITHUB, "event_name": "push"}})
    groups = {gha.render(group, {"github": {**_GITHUB, "run_id": run_id},
                                 "inputs": {"target": _SHA, "probe_job": "Lint"}}) for run_id in (123, 124)}
    assert len(groups) == 2 and normal not in groups


@pytest.mark.parametrize("name", sorted(JOBS))
def test_only_the_requested_job_runs_at_the_target_without_secrets(name):
    inputs = {"probe_job": name, "target": _SHA}
    dispatch = {"inputs": inputs, "github": _GITHUB}
    [caller] = [job for job in _PROBE["jobs"].values() if gha.condition(job.get("if"), dispatch)]
    assert "secrets" not in caller
    assert all(value == "read" for value in caller.get("permissions", {}).values())
    filename, prefix = ("quick.yml", "Quick proof") if name in QUICK else ("ci.yml", "Probe")
    assert caller["uses"] == f"./.github/workflows/{filename}"
    assert caller["name"] == prefix
    workflow = YAML(typ="safe").load(_DIR / filename)
    called = {key: gha.render(expr, dispatch) for key, expr in caller["with"].items()}
    assert called == inputs
    ctx = {"github": _GITHUB, "inputs": called, "__status__": _STATUS,
           "needs": {"detect": {"result": "skipped", "outputs": {}}},
           "secrets": {"PERSONAL_DATA_NAMES": "must stay private"}}
    [job] = [job for job in workflow["jobs"].values() if gha.condition(job.get("if"), ctx)]
    assert job.get("permissions", workflow["permissions"]) == {"contents": "read"}
    if "needs" in job:
        assert job["needs"] == "detect" and "!cancelled()" in job["if"]
        assert not gha.condition(job["if"], {**ctx, "__status__": {"cancelled": True}})
    if "strategy" in job:
        matrix = job["strategy"]["matrix"]
        assert set(matrix) == {"part"}
        [part] = gha.render(matrix["part"], ctx)
        ctx["matrix"] = {"part": part}
    assert gha.render(job["name"], ctx) == name
    validate, checkout, *steps = job["steps"]
    assert gha.condition(validate["if"], ctx)
    assert validate["working-directory"] == "."
    assert gha.render(validate["env"]["TARGET"], ctx) == _SHA
    for target in (_SHA, "main", _SHA[:-1], _SHA + "0", ""):
        run = subprocess.run([validate["shell"], "-ec", validate["run"]], env={"TARGET": target}, check=False)
        assert (run.returncode == 0) == (target == _SHA)
    assert checkout["uses"].startswith("actions/checkout@") and "if" not in checkout
    assert checkout["with"]["persist-credentials"] is False
    assert gha.render(checkout["with"]["ref"], ctx) == _SHA
    for step in steps:
        assert not step.get("uses", "").startswith("actions/checkout@")
        if "PERSONAL_DATA_NAMES" in step.get("env", {}):
            expr = step["env"]["PERSONAL_DATA_NAMES"]
            assert gha.render(expr, ctx) == ""
            assert gha.render(expr, {**ctx, "inputs": {}}) == "must stay private"
