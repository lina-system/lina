"""lina#1209: the upgrade suites run in CI on the classifier's ``e2e_upgrade`` lane.

The classifier has always said which pull requests touch the installer, the updater, the package
manager or the launchers, but no ``ci.yml`` job read that output, so ``tests/e2e/core/upgrade/``
ran nowhere. These tests replay the real classifier, the composite action and ``ci.yml``'s job
conditions, and the job's own ``run:`` step with ``scripts/run_tests.sh`` receipted.
"""

from __future__ import annotations

from pathlib import Path

import pytest

from tests.ci import workflow_steps
from tests.ci.test_catalog_lane_wiring import _jobs_that_run

ROOT = Path(__file__).resolve().parents[2]
UPGRADE_JOB = "upgrade"


@pytest.mark.parametrize("changed", [["scripts/install.sh"], ["hermes_cli/_launchers.py"], ["pm/install.py"]])
def test_an_installer_updater_or_pm_change_starts_the_upgrade_lane(changed):
    assert UPGRADE_JOB in _jobs_that_run(changed)


def test_a_document_change_does_not_start_the_upgrade_lane():
    assert UPGRADE_JOB not in _jobs_that_run(["docs/ci.md"])


def test_every_push_to_dev_starts_the_upgrade_lane():
    assert UPGRADE_JOB in _jobs_that_run([], event="push")


def test_the_lane_runs_every_upgrade_suite_and_lists_each_known_failure():
    job = _jobs_that_run(["scripts/install.sh"])[UPGRADE_JOB]
    steps = [s for s in job["body"]["steps"] if s.get("name") == "Run the upgrade suites"]
    assert len(steps) == 1

    selected: set[str] = set()
    for shard in job["body"]["strategy"]["matrix"]["shard"]:
        files = workflow_steps.selected_files(steps[0], {**job["ctx"], "matrix": {"shard": shard}}, ROOT)
        assert files and not files & selected, f"shard {shard} runs no file, or one another shard runs"
        selected |= files

    assert selected == {p.relative_to(ROOT).as_posix() for p in (ROOT / "tests/e2e/core/upgrade").rglob("test_*.py")}
    known = (ROOT / ".github/upgrade-known-failures.txt").read_text(encoding="utf-8").splitlines()
    for line in known:
        node, _, reason = line.partition("#")
        if node.strip():
            assert reason.strip(), f"known failure without a reason: {line}"
            assert node.split("::")[0].strip() in selected, f"known failure outside the lane: {line}"
