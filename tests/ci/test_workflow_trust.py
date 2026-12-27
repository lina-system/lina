"""Keep the dangerous-trigger exceptions limited to trusted repository code."""

from pathlib import Path

import pytest
from ruamel.yaml import YAML

from tests.ci import _gha_expr as gha

_WORKFLOWS = Path(__file__).resolve().parents[2] / ".github/workflows"
_DEFAULT_BRANCH = "${{ github.event.repository.default_branch }}"


@pytest.mark.parametrize("workflow,sources,checkouts", [
    ("auto-revert", {"CI", "Quick"}, {
        **dict.fromkeys(("investigate", "search", "publish", "verify", "finish"), "scripts/ci"),
        "sweep": "scripts/ci/codex_review_gate.py",
    }),
    ("codex-review-gate", {"CI", "Quick", "Merge gate signal"}, {"gates": "scripts/ci/codex_review_gate.py"}),
    ("flaky-checks", {"CI"}, {"record": "scripts/ci/flaky_checks.py"}),
    ("nightly-ci", {"CI", "Release"}, {"report": "scripts/ci/nightly_issue.py"}),
    ("scope-canary", {"CI"}, {}),
])
def test_privileged_events_only_load_default_branch_code(workflow, sources, checkouts):
    spec = YAML(typ="safe").load(_WORKFLOWS / f"{workflow}.yml")
    triggers = {"workflow_run"}
    if workflow == "codex-review-gate":
        triggers.update(("issue_comment", "pull_request_review"))
    assert set(spec["on"]) == triggers
    assert spec["on"]["workflow_run"]["types"] == ["completed"]
    assert set(spec["on"]["workflow_run"]["workflows"]) == sources
    assert spec["permissions"] == {}

    loaded = {}
    for name, job in spec["jobs"].items():
        if "uses" in job:
            # The pinned canary checks out the caller on workflow_run, with no ref override.
            assert (workflow, name) == ("scope-canary", "canary")
            assert "secrets" not in job
            continue
        for step in job["steps"]:
            # Event data goes through the environment, never into shell source.
            assert "${{" not in step.get("run", "")
            if "uses" not in step:
                continue
            action = step["uses"].split("@")[0]
            if action == "actions/create-github-app-token":
                assert workflow == "auto-revert" and name in {"publish", "finish"}
                continue
            assert action == "actions/checkout"
            assert name not in loaded
            inputs = step["with"]
            assert inputs["persist-credentials"] is False
            assert set(inputs) <= {"ref", "fetch-depth", "sparse-checkout", "sparse-checkout-cone-mode",
                                   "persist-credentials"}
            # workflow_run defaults to the trunk SHA. A review event can point at a PR merge.
            if "ref" in inputs or triggers != {"workflow_run"}:
                assert inputs["ref"] == _DEFAULT_BRANCH
            loaded[name] = inputs["sparse-checkout"].strip()
            if loaded[name].endswith(".py"):
                assert inputs["sparse-checkout-cone-mode"] is False
    assert loaded == checkouts


@pytest.mark.parametrize("changes,starts", [
    ({}, True), ({"conclusion": "timed_out"}, True),
    ({"head_branch": "feature"}, False), ({"event": "pull_request"}, False),
    ({"event": "workflow_dispatch"}, False), ({"event": "schedule"}, False),
    ({"path": ".github/workflows/other.yml"}, False), ({"conclusion": "success"}, False),
])
def test_canary_only_follows_failed_default_branch_ci_pushes(changes, starts):
    spec = YAML(typ="safe").load(_WORKFLOWS / "scope-canary.yml")
    assert spec["on"]["workflow_run"]["branches"] == ["main"]
    run = {"event": "push", "path": ".github/workflows/ci.yml", "head_branch": "main",
           "conclusion": "failure", **changes}
    ctx = {"github": {"event": {"repository": {"default_branch": "main"}, "workflow_run": run}}}
    assert gha.condition(spec["jobs"]["detect"]["if"], ctx) is starts


def test_canary_uses_the_detected_run_and_a_fixed_classifier():
    jobs = YAML(typ="safe").load(_WORKFLOWS / "scope-canary.yml")["jobs"]
    [inspect] = jobs["detect"]["steps"]
    assert inspect["env"]["RUN_ID"] == "${{ github.event.workflow_run.id }}"
    canary = jobs["canary"]
    assert canary["needs"] == "detect"
    assert canary["with"]["failed_run_id"] == "${{ needs.detect.outputs.run_id }}"
    assert canary["with"]["base_branch"] == "main"
    assert canary["with"]["classifier_cmd"] == (
        "EVENT_NAME=pull_request GITHUB_OUTPUT= python3 scripts/ci/classify_changes.py"
    )
