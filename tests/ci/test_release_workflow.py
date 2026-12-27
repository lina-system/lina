"""Release checks still run on every supported event, but a tag cannot report a release."""

import os
import subprocess
from graphlib import TopologicalSorter
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from tests.ci._gha_expr import condition

WORKFLOW = Path(__file__).resolve().parents[2] / ".github/workflows/release.yml"


def _workflow():
    return YAML(typ="safe").load(WORKFLOW.read_text())


def _needs(job):
    needs = job.get("needs", [])
    return [needs] if isinstance(needs, str) else needs


@pytest.mark.parametrize("tail,status,accepted", [
    ("[]", 0, True),
    ("null", 0, False),
    ("{", 0, False),
    ("[]", 1, False),
    ('[{"title":"First release","state":"open","open_issues":1}]', 0, False),
])
def test_first_tag_checks_every_milestone_page(tmp_path, tail, status, accepted):
    steps = _workflow()["jobs"]["version"]["steps"]
    gate = next(step for step in steps if step.get("name") == "The release may be made")
    assert condition(gate["if"], {"github": {"ref_type": "tag"}})
    root = WORKFLOW.parents[2]
    for directory in ("scripts", ".github"):
        (tmp_path / directory).symlink_to(root / directory, target_is_directory=True)
    notes = tmp_path / "docs/releases/0.0.1.md"
    notes.parent.mkdir(parents=True)
    notes.write_text("Done: clean installation and restore passed.\n")
    # Shell functions keep this test offline and leave the checkout's refs untouched.
    setup = r"""
    gh() {
        [[ "$*" == "api --paginate repos/o/r/milestones?state=all&per_page=100" ]] || exit 9
        echo '[{"title":"First release","state":"closed","open_issues":0}]'
        echo "$TAIL"
        return "$STATUS"
    }
    git() {
        case "$1" in
            branch) echo main ;;
            tag) echo v0.0.1 ;;
            *) exit 9 ;;
        esac
    }
    """
    result = subprocess.run(
        ["bash", "-e", "-c", setup + gate["run"]], cwd=tmp_path,
        env=dict(os.environ, GITHUB_REF_NAME="v0.0.1", GITHUB_REPOSITORY="o/r",
                 GITHUB_SHA="abc", RUNNER_TEMP=str(tmp_path), TAIL=tail, STATUS=str(status)),
        text=True, capture_output=True,
    )
    assert (result.returncode == 0) == accepted, result.stderr


def _scheduled(jobs, event, ref_type, failed=None):
    """Apply the implicit success() gate to each job, assuming the other checks pass."""
    context = {"github": {"event_name": event, "ref_type": ref_type}}
    graph = {name: _needs(job) for name, job in jobs.items()}
    scheduled = set()
    for name in TopologicalSorter(graph).static_order():
        if all(dep in scheduled and dep != failed for dep in graph[name]) and condition(jobs[name].get("if"), context):
            scheduled.add(name)
    return scheduled


@pytest.mark.parametrize("event", ["pull_request", "workflow_dispatch"])
def test_branch_runs_check_the_app_and_public_text_with_the_resolved_version(event):
    workflow = _workflow()
    assert event in workflow["on"]
    jobs = workflow["jobs"]
    assert _scheduled(jobs, event, "branch") == {"version", "public-text", "app"}
    assert _scheduled(jobs, event, "branch", failed="version") == {"version"}


def test_only_release_pauses_its_schedule_and_the_report_stays_ready():
    report = YAML(typ="safe").load(WORKFLOW.with_name("nightly-ci.yml").read_text())
    workflow = _workflow()
    ci = YAML(typ="safe").load(WORKFLOW.with_name("ci.yml").read_text())
    assert set(workflow["on"]) == {"push", "pull_request", "workflow_dispatch"}
    assert ci["on"]["schedule"]
    assert ci["name"] in report["on"]["workflow_run"]["workflows"]
    assert workflow["name"] in report["on"]["workflow_run"]["workflows"]


@pytest.mark.parametrize("event", ["push", "workflow_dispatch"])
def test_even_a_tag_that_passes_all_checks_fails_until_server_releases_resume(event, tmp_path):
    workflow = _workflow()
    assert "v*" in workflow["on"]["push"]["tags"]
    jobs = workflow["jobs"]
    assert _scheduled(jobs, event, "tag") == {"version", "public-text", "app", "release-blocked"}
    for failed in ("public-text", "app"):
        assert "release-blocked" not in _scheduled(jobs, event, "tag", failed=failed)
    guard = jobs["release-blocked"]
    step, = guard["steps"]
    assert condition(step.get("if"), {"github": {"event_name": event, "ref_type": "tag"}})
    assert not guard.get("continue-on-error") and not step.get("continue-on-error")
    result = subprocess.run(["bash", "-e", "-c", step["run"]], cwd=tmp_path, capture_output=True, text=True)
    assert result.returncode == 1
    assert "::error::" in result.stdout
