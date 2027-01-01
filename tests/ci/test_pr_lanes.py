"""PR detection pins both ends of the diff and runs all lanes on unknown diffs."""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest
from ruamel.yaml import YAML

_REPO = Path(__file__).resolve().parents[2]
_CLASSIFIER = _REPO / "scripts" / "ci" / "classify_changes.py"
_ALL = {"helper", "app", "glasses", "browser", "browser_service", "ci_scripts", "full"}


def test_pull_request_diffs_pin_the_event_base_and_head():
    yaml = YAML(typ="safe")
    ci = yaml.load((_REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8-sig"))
    assert {"main", "dev"} <= set(ci["on"]["pull_request"]["branches"])
    action = yaml.load((_REPO / ".github/actions/detect-changes/action.yml").read_text(encoding="utf-8-sig"))
    env = next(step for step in action["runs"]["steps"] if step["id"] == "classify")["env"]
    assert env["BASE_SHA"] == "${{ github.event.pull_request.base.sha }}"
    assert env["HEAD_SHA"] == "${{ github.event.pull_request.head.sha }}"


@pytest.mark.parametrize("paths,selected", [
    (["README.md", "docs/development/ci.md"], set()),
    ([".design-map/map.json", ".design-map/decisions.json", ".design-map/POLICY.md",
      ".design-map/evidence/psyche-ci.json", "docs/DESIGN-MAP.md"], set()),
    ([".design-map/map.json", "apps/web/src/kept-drafts.ts"], {"app"}),
    ([".github/workflows/verify-card.yml"], _ALL),
    (["services/helper/macos/guide.md"], set()),
    (["services/helper/macos/Makefile"], _ALL),
    (["contracts/masking/inputs.json"], {"helper"}),
    (["apps/native/app/src/macos.rs", "apps/scripts/keychain.py"], _ALL),
    (["apps/glasses/src/lens.ts"], {"app", "glasses"}),
    (["services/browser/src/main.ts"], {"browser", "browser_service"}),
    (["tests/browser/src/gate.ts"], {"browser", "browser_service"}),
    (["tests/ci/test_pr_ok.py"], {"ci_scripts"}),
    (["crates/Cargo.toml"], {"ci_scripts"}),
    (["crates/Cargo.lock"], {"ci_scripts"}),
    (["crates/lina-api/src/lib.rs"], {"ci_scripts"}),
    (["apps/lina-core/src/main.rs"], {"ci_scripts"}),
    (["apps/lina-telegram/tests/cli.rs"], {"ci_scripts"}),
    (["apps/lina-telegram/Cargo.toml"], {"ci_scripts"}),
    (["apps/lina-telegram/src/main.rs", "apps/web/src/app.tsx"], {"ci_scripts", "app"}),
    ([".github/workflows/ci.yml"], _ALL),
    (["scripts/ci/classify_changes.py"], _ALL),
    (["rust-toolchain.toml"], _ALL),
    ([], _ALL),
    ([f"docs/{i}.md" for i in range(300)], _ALL),
])
def test_pull_request_starts_exactly_the_selected_lanes(paths, selected, tmp_path):
    env = {k: v for k, v in os.environ.items() if k != "GITHUB_EVENT_PATH"}
    output = tmp_path / "output"
    env.update(EVENT_NAME="pull_request", GITHUB_OUTPUT=str(output))
    out = subprocess.run([sys.executable, str(_CLASSIFIER)], input="\n".join(paths) + "\n",
                         capture_output=True, text=True, env=env, cwd=_REPO, check=True, timeout=120)
    assert output.read_text(encoding="utf-8") == out.stdout
    assert set(out.stdout.splitlines()) == {
        f"{lane}={str(lane in selected).lower()}" for lane in _ALL | {"dev_red_fix"}
    }


def test_scope_canary_reports_only_failed_selective_lanes(tmp_path):
    yaml = YAML(typ="safe")
    jobs = yaml.load(_REPO / ".github/workflows/ci.yml")["jobs"]
    canary = yaml.load(_REPO / ".github/workflows/scope-canary.yml")["jobs"]
    (inspect,) = canary["detect"]["steps"]
    output = tmp_path / "output"

    def lanes(results):
        # Simulate two pages of the run's jobs. Use CI's display names as GitHub does.
        rows = [{"name": jobs[key]["name"], "conclusion": result} for key, result in results.items()]
        pages = "\n".join(json.dumps({"jobs": page}) for page in (rows[:2], rows[2:]))
        subprocess.run(
            ["bash", "-c", 'gh() { echo "$PAGES"; }\n' + inspect["run"]],
            env={**os.environ, "GITHUB_OUTPUT": str(output), "GITHUB_REPOSITORY": "org/repo",
                 "RUN_ID": "42", "PAGES": pages},
            check=True, cwd=tmp_path,
        )
        return json.loads(dict(line.split("=", 1) for line in output.read_text().splitlines())["lanes"])

    assert lanes({"lint": "failure", "browser": "success", "app": "skipped"}) == []
    failed = lanes({"app": "failure", "ci-scripts": "timed_out", "app-glasses": "failure",
                    "browser": "cancelled", "browser-service": "failure", "helper-macos": "failure"})
    assert sorted(failed) == sorted(_ALL - {"full"})

    result = subprocess.run(
        ["bash", "-c", canary["canary"]["with"]["classifier_cmd"]], cwd=_REPO,
        input="apps/web/src/kept-drafts.ts\n", text=True, capture_output=True, check=True,
        env={**os.environ, "EVENT_NAME": "workflow_run", "GITHUB_EVENT_PATH": "", "GITHUB_OUTPUT": ""},
    )
    flags = dict(line.split("=", 1) for line in result.stdout.splitlines())
    assert {lane for lane in failed if flags[lane] == "true"} == {"app"}
