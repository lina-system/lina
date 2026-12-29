"""The macOS helper runs whenever its inputs change, including on ordinary PRs."""

from __future__ import annotations

from pathlib import Path

import pytest
from ruamel.yaml import YAML

from scripts.ci.classify_changes import classify
from tests.ci import _gha_expr as gha

_REPO = Path(__file__).resolve().parents[2]


@pytest.mark.parametrize("path,selected", [
    ("services/helper/macos/unlock/Makefile", True),
    ("services/helper/macos/app/Sources/HelperApp/main.swift", True),
    ("services/helper/macos/tools/sign.py", True),
    ("services/helper/macos/tools/tests/test_install.py", True),
    ("services/helper/macos/AGENTS.md", False),
    ("contracts/masking/inputs.json", True),
    ("services/helper/macos/README.md", False),
    ("README.md", False),
    (".github/blob-size-allowlist.txt", False),
    ("apps/web/src/app.tsx", False),
])
def test_helper_job_follows_its_own_flag_without_a_full_run(path, selected):
    jobs = YAML(typ="safe").load((_REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8-sig"))["jobs"]
    job = jobs["helper-macos"]
    assert "detect" in job["needs"]
    assert job["runs-on"].startswith("macos-")
    assert jobs["detect"]["outputs"]["helper"] == "${{ steps.classify.outputs.helper }}"
    outputs = {"helper": str(classify([path])["helper"]).lower(), "full": "false", "dev_red_fix": "false"}
    ctx = {"github": {"event_name": "pull_request"},
           "needs": {"detect": {"result": "success", "outputs": outputs}},
           "__status__": {"cancelled": False, "always": True}}
    assert gha.condition(job["if"], ctx) is selected


def test_helper_tool_failure_blocks_the_pr(tmp_path):
    import subprocess

    jobs = YAML(typ="safe").load(_REPO / ".github/workflows/ci.yml")["jobs"]
    job = jobs["helper-macos"]
    assert "helper-macos" in jobs["pr-ok"]["needs"]
    assert not job.get("continue-on-error")
    step, = [s for s in job["steps"] if "unittest discover" in s.get("run", "")]
    assert step["working-directory"] == "services/helper/macos"
    assert not step.get("if") and not step.get("continue-on-error")
    suite = tmp_path / "tools/tests"
    suite.mkdir(parents=True)
    (suite / "test_broken.py").write_text(
        "import unittest\nclass Broken(unittest.TestCase):\n    def test_tool(self): self.fail('tool failed')\n"
    )
    result = subprocess.run(["bash", "-eo", "pipefail", "-c", step["run"]], cwd=tmp_path,
                            capture_output=True, text=True, timeout=15)
    assert result.returncode == 1 and "AssertionError: tool failed" in result.stderr


def test_workspace_check_blocks_macos_on_failure(tmp_path):
    import subprocess

    job = YAML(typ="safe").load(_REPO / ".github/workflows/ci.yml")["jobs"]["helper-macos"]
    [step] = [s for s in job["steps"] if "cargo check" in s.get("run", "")]
    assert not step.get("if") and not step.get("continue-on-error")
    script = 'cargo() { echo "$*"; return 7; }\n' + step["run"]
    result = subprocess.run(["bash", "-ec", script], cwd=tmp_path, capture_output=True, text=True)
    assert result.returncode == 7
    assert result.stdout.strip() == "check --manifest-path crates/Cargo.toml --workspace --tests --locked"
