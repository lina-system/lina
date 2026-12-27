"""The shared workflows and the toolkit they fetch must move together."""

import subprocess
from pathlib import Path

import pytest
from ruamel.yaml import YAML

_WORKFLOWS = Path(__file__).resolve().parents[2] / ".github/workflows"
_KIT = "thisisjun786/design-map"
# The shared kit has no release tags. Review the three pins as a set on upgrades.
_CARDS = "031ea62d0aa07b44edec1a5a3ffb9ccbab3987a3"
_LINT_AND_CANARY = "a5b4d6192d34bc99f97092aaf49ed9e5d6405fce"
_REVIEW = "d3f623f5050fbd187c9dcfc6569576a75c6e8a15"


def test_ci_fetches_the_same_toolkit_as_verify_card(tmp_path):
    lint = YAML(typ="safe").load(_WORKFLOWS / "ci.yml")["jobs"]["lint"]
    [step] = [s for s in lint["steps"] if s.get("name") == "Design map integrity and generated doc sync"]
    assert "if" not in step and not step.get("continue-on-error")
    # Follow the revision from fetch to the CLI invocation without using the network.
    stubs = r"""
    git() {
        case "$3" in
            fetch) printf 'fetch %s %s %s\n' "$2" "${@: -2}" ;;
            checkout) printf 'checkout %s %s\n' "$2" "${@: -1}" ;;
        esac
    }
    node() { printf 'node %s\n' "$*"; }
    """
    result = subprocess.run(["bash", "-ec", stubs + step["run"]], cwd=tmp_path,
                            env={"RUNNER_TEMP": str(tmp_path), **step.get("env", {})},
                            capture_output=True, text=True, check=True)
    kit = tmp_path / "design-map"
    assert result.stdout.splitlines() == [
        f"fetch {kit} https://github.com/{_KIT}.git {_CARDS}",
        f"checkout {kit} FETCH_HEAD",
        f"node {kit}/bin/design-map.mjs check --dir . --check-doc",
    ]


@pytest.mark.parametrize("workflow,job,pin", [
    ("verify-card", "verify-card", _CARDS),
    ("lint-workflows", "lint-workflows", _LINT_AND_CANARY),
    ("review-gate", "review", _REVIEW),
    ("scope-canary", "canary", _LINT_AND_CANARY),
])
def test_design_map_caller_and_toolkit_use_the_reviewed_revision(workflow, job, pin):
    caller = YAML(typ="safe").load(_WORKFLOWS / f"{workflow}.yml")["jobs"][job]
    assert caller["uses"] == f"{_KIT}/.github/workflows/reusable-{workflow}.yml@{pin}"
    # The workflow linter downloads its tools directly and has no design_map_ref input.
    if workflow != "lint-workflows":
        assert caller["with"]["design_map_ref"] == pin
