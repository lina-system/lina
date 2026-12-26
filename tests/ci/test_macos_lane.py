"""The macOS helper runs whenever its inputs change, including on ordinary PRs."""

from __future__ import annotations

from pathlib import Path

import pytest
from ruamel.yaml import YAML

from scripts.ci.classify_changes import classify
from tests.ci import _gha_expr as gha

_REPO = Path(__file__).resolve().parents[2]


@pytest.mark.parametrize("event", ["pull_request", "merge_group"])
@pytest.mark.parametrize("path,selected", [
    ("services/helper/macos/unlock/Makefile", True),
    ("services/helper/macos/app/Sources/HelperApp/main.swift", True),
    ("contracts/masking/inputs.json", True),
    ("services/helper/macos/README.md", False),
    ("README.md", False),
    (".github/blob-size-allowlist.txt", False),
    ("apps/web/src/app.tsx", False),
])
def test_helper_job_follows_its_own_flag_without_a_full_run(event, path, selected):
    jobs = YAML(typ="safe").load((_REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8-sig"))["jobs"]
    job = jobs["helper-macos"]
    assert "detect" in job["needs"]
    assert job["runs-on"].startswith("macos-")
    assert jobs["detect"]["outputs"]["helper"] == "${{ steps.classify.outputs.helper }}"
    outputs = {"helper": str(classify([path])["helper"]).lower(), "full": "false", "dev_red_fix": "false", "tested": "[]"}
    ctx = {"github": {"event_name": event},
           "needs": {"detect": {"result": "success", "outputs": outputs}},
           "__status__": {"cancelled": False, "always": True}}
    assert gha.condition(job["if"], ctx) is selected
