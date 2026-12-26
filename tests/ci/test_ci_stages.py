"""Every CI job has a declared stage and expected time, and no stage passes its budget (.github/ci-stages.yml).

A job added or moved without its row, or a stage whose longest chain of jobs grows past its budget, fails here, so CI
cannot slowly grow back (docs/development/ci.md#stages-and-budgets).
"""

from __future__ import annotations

from pathlib import Path

import pytest
from ruamel.yaml import YAML

from tests.ci import _gha_expr as gha

_REPO = Path(__file__).resolve().parents[2]
_JOBS = YAML(typ="safe").load((_REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8-sig"))["jobs"]
_DECLARED = YAML(typ="safe").load((_REPO / ".github/ci-stages.yml").read_text(encoding="utf-8"))
_STAGES = ("pull_request", "push", "schedule")
_LANES = {lane: "true" for lane in ("helper", "ci_scripts", "app", "browser", "browser_service", "glasses")}


def started(event: str) -> set[str]:
    """The jobs an event starts when every lane is on, the dependencies succeed and nothing passed before."""
    ctx = {"github": {"event_name": event, "ref": "refs/heads/main"},
           "needs": {**{name: {"result": "success"} for name in _JOBS},
                     "detect": {"result": "success", "outputs": {**_LANES, "full": "true" if event in ("push", "schedule") else "false", "dev_red_fix": "false"}}},
           "__status__": {"cancelled": False, "always": True}}
    return {name for name, job in _JOBS.items() if gha.condition(job.get("if", "true"), ctx)}


def longest_chain(event: str) -> tuple[int, list[str]]:
    jobs, running, memo = _DECLARED["jobs"], started(event), {}

    def chain(name: str) -> tuple[int, list[str]]:
        if name not in memo:
            needs = _JOBS[name].get("needs", [])
            before = max((chain(n) for n in ([needs] if isinstance(needs, str) else needs) if n in running),
                         default=(0, []))
            memo[name] = (before[0] + jobs[name]["minutes"], [*before[1], name])
        return memo[name]

    return max(chain(name) for name in running)


def test_every_job_has_one_row_with_its_stages_and_expected_minutes():
    assert set(_DECLARED["jobs"]) == set(_JOBS)
    for name, row in _DECLARED["jobs"].items():
        assert set(row["stages"]) <= set(_STAGES), name
        job = _JOBS[name]
        if "uses" in job:
            called = YAML(typ="safe").load((_REPO / job["uses"]).read_text())["jobs"]
            limit = max(part["timeout-minutes"] for part in called.values())
        else:
            limit = job["timeout-minutes"]
        assert 0 < row["minutes"] <= min(15, limit), name


def test_pull_request_wait_and_job_limits():
    assert _DECLARED["pull_request_percentiles"] == {"p50": 15, "p90": 20}
    assert _DECLARED["budgets"]["pull_request"] <= 20
    assert set(_DECLARED["budgets"]) == set(_STAGES)
    for name in started("pull_request"):
        assert _JOBS[name]["timeout-minutes"] <= 15, name


@pytest.mark.parametrize("event", _STAGES)
def test_the_declared_stages_are_the_events_that_start_each_job(event):
    declared = {name for name, row in _DECLARED["jobs"].items() if event in row["stages"]}
    assert started(event) == declared


@pytest.mark.parametrize("event", _STAGES)
def test_no_stage_passes_its_budget(event):
    minutes, chain = longest_chain(event)
    assert minutes <= _DECLARED["budgets"][event], f"{event}: {minutes} min along {' -> '.join(chain)}"


def test_the_helper_is_the_only_macos_job_on_a_pull_request():
    assert {name for name in started("pull_request") if "macos" in str(_JOBS[name]["runs-on"])} == {"helper-macos"}
