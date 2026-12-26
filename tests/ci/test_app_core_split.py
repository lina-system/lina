"""The app and the core each run on their own paths (scripts/ci/classify_changes.py, ci.yml).

An ordinary app-only PR skips the Rust suites. Its queue entry also needs Linux x64.
A change to the core starts no app job.
"""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from tests.ci import _gha_expr as gha

_REPO = Path(__file__).resolve().parents[2]
_APP_CHECK = {"app", "app_shard"}
_APP_JOBS = _APP_CHECK | {"app-glasses"}
_CORE_JOBS = {"rust", "rust-macos", "rust-arm64", "helper-macos"}
_TALK_JOB = {"core-talk-smoke", "core-talk"}


def _lanes(paths: list[str], event: str) -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if k not in ("GITHUB_OUTPUT", "GITHUB_EVENT_PATH")}
    env["EVENT_NAME"] = event
    out = subprocess.run([sys.executable, str(_REPO / "scripts/ci/classify_changes.py")],
                         input="".join(f"{p}\n" for p in paths), capture_output=True, text=True,
                         env=env, cwd=_REPO, check=True, timeout=120)
    return dict(line.split("=", 1) for line in out.stdout.splitlines() if "=" in line)


def _started(paths: list[str], event: str, detect: str = "success") -> set[str]:
    """The app and core jobs of ci.yml whose ``if:`` is true for this diff."""
    jobs = YAML(typ="safe").load((_REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8-sig"))["jobs"]
    outputs = _lanes(paths, event) if detect == "success" else {}
    ctx = {"github": {"event_name": event},
           "needs": {"detect": {"result": detect, "outputs": outputs}},
           "__status__": {"cancelled": False, "always": True}}
    return {name for name in _APP_JOBS | _CORE_JOBS | _TALK_JOB if gha.condition(jobs[name].get("if"), ctx)}


@pytest.mark.parametrize(("event", "rust_jobs"), [("pull_request", set()), ("merge_group", {"rust"})])
def test_an_app_change_adds_only_linux_rust_in_the_queue(event, rust_jobs):
    assert _started(["apps/web/src/app.tsx"], event) == _APP_CHECK | {"core-talk-smoke"} | rust_jobs
    assert _started(["apps/glasses/src/lens.sim.ts"], event) == _APP_JOBS | {"core-talk-smoke"} | rust_jobs


def test_platform_specific_app_code_runs_full_suites_before_merge():
    paths = ["apps/web/src/app.tsx", "apps/native/app/src/macos.rs"]
    assert _started(paths, "pull_request") == _APP_JOBS | _CORE_JOBS | _TALK_JOB
    assert _started(paths, "merge_group") == _APP_CHECK | {"rust", "core-talk-smoke"}


@pytest.mark.parametrize("event", ["pull_request", "merge_group"])
@pytest.mark.parametrize("path", [
    "apps/client/src/words.ts", "apps/web/src/data/synthetic-source.ts", "apps/web/src/fixtures/synthetic.ts",
    "apps/client/src/model/todos.ts", "apps/web/src/screens/talk.tsx", "apps/scripts/version.ts",
])
def test_shared_lens_inputs_run_the_simulator(path: str, event: str) -> None:
    rust_jobs = {"rust"} if event == "merge_group" else set()
    assert _started([path], event) == _APP_JOBS | {"core-talk-smoke"} | rust_jobs


@pytest.mark.parametrize("event", ["pull_request", "merge_group"])
def test_a_core_change_starts_no_app_job(event):
    started = _started(["core/src/lib.rs"], event)
    assert "rust" in started
    assert not started & _APP_JOBS


@pytest.mark.parametrize("event", ["pull_request", "merge_group"])
def test_a_schema_change_starts_both_sides(event):
    assert _started(["contracts/openapi/goals.yaml"], event) == _APP_JOBS | {"rust", "core-talk-smoke"}


def test_a_failed_detect_skips_neither_required_side():
    assert {"rust", "app"} <= _started(["apps/web/src/app.tsx"], "pull_request", detect="failure")


@pytest.mark.parametrize("event", ["pull_request", "merge_group"])
def test_a_talk_route_change_starts_the_real_core_browser_test_and_no_app_job(event):
    started = _started(["core/src/adapters/serve/talk.rs"], event)
    assert {"rust", "core-talk-smoke"} <= started
    assert not started & _APP_JOBS


@pytest.mark.parametrize("event", ["pull_request", "merge_group"])
def test_another_core_change_starts_no_real_core_browser_test(event):
    assert not _TALK_JOB & _started(["core/src/store.rs"], event)


def test_a_failed_detect_still_runs_the_real_core_browser_test():
    assert "core-talk-smoke" in _started(["README.md"], "pull_request", detect="failure")
