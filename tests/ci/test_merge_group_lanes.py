"""Queue rollback keeps path selection, including full checks on unknown diffs."""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest
from ruamel.yaml import YAML

_REPO = Path(__file__).resolve().parents[2]
_CLASSIFIER = _REPO / "scripts" / "ci" / "classify_changes.py"
_ALL = {"helper", "app", "glasses", "browser", "browser_service", "ci_scripts", "full"}


def test_queue_rollback_still_receives_pinned_merge_group_diffs():
    yaml = YAML(typ="safe")
    ci = yaml.load((_REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8-sig"))
    assert "checks_requested" in ci["on"]["merge_group"]["types"]
    assert {"main", "dev"} <= set(ci["on"]["merge_group"]["branches"])
    action = yaml.load((_REPO / ".github/actions/detect-changes/action.yml").read_text(encoding="utf-8-sig"))
    env = next(step for step in action["runs"]["steps"] if step["id"] == "classify")["env"]
    assert env["BASE_SHA"] == "${{ github.event.pull_request.base.sha || github.event.merge_group.base_sha }}"
    assert env["HEAD_SHA"] == "${{ github.event.pull_request.head.sha || github.event.merge_group.head_sha }}"


@pytest.mark.parametrize("paths,selected", [
    (["README.md", "docs/development/ci.md"], set()),
    (["services/helper/macos/Makefile"], {"helper"}),
    (["contracts/masking/inputs.json"], {"helper"}),
    (["apps/native/app/src/macos.rs", "apps/scripts/keychain.py"], {"app"}),
    (["apps/glasses/src/lens.ts"], {"app", "glasses"}),
    (["services/browser/src/main.ts"], {"browser", "browser_service"}),
    (["tests/browser/src/gate.ts"], {"browser", "browser_service"}),
    (["tests/ci/test_merge_group_lanes.py"], {"ci_scripts"}),
    ([".github/workflows/ci.yml"], _ALL),
    (["scripts/ci/queue_tested.py"], _ALL),
    (["rust-toolchain.toml"], _ALL),
    ([], _ALL),
    ([f"docs/{i}.md" for i in range(300)], _ALL),
])
def test_queue_entry_starts_exactly_the_selected_lanes(paths, selected, tmp_path):
    env = {k: v for k, v in os.environ.items() if k != "GITHUB_EVENT_PATH"}
    output = tmp_path / "output"
    env.update(EVENT_NAME="merge_group", GITHUB_OUTPUT=str(output))
    out = subprocess.run([sys.executable, str(_CLASSIFIER)], input="\n".join(paths) + "\n",
                         capture_output=True, text=True, env=env, cwd=_REPO, check=True, timeout=120)
    assert output.read_text(encoding="utf-8") == out.stdout
    assert set(out.stdout.splitlines()) == {
        f"{lane}={str(lane in selected).lower()}" for lane in _ALL | {"dev_red_fix"}
    }
