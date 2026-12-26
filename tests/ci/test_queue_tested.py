"""A merge-queue entry skips only the jobs its pull request head already passed on the same tree
(scripts/ci/queue_tested.py, .github/workflows/ci.yml).
"""

from __future__ import annotations

import json
import os
import re
import subprocess
from itertools import product
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from scripts.ci.flaky_checks import GATES
from scripts.ci.queue_tested import passed_on_this_tree
from tests.ci import _gha_expr as gha

_REPO = Path(__file__).resolve().parents[2]
_JOBS = YAML(typ="safe").load((_REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8-sig"))["jobs"]
_ALL_LANES = {
    "glasses": "true",
    "core": "true", "macos": "true", "arm64": "true", "helper": "true", "ci_scripts": "true",
    "app": "true", "contract": "true", "engine": "true", "engine_rs": "true", "library": "true", "browser": "true", "talk": "true", "dev_red_fix": "false",
}
_ENGINE_NATIVE_JOBS = {"engine-native-linux-x64", "engine-native-linux-arm64", "engine-native-darwin-arm64"}
_ENGINE_TEST_JOBS = {
    "engine-test-lina", "engine-test-workspace", "engine-test-native-packages",
    "engine-test-coding-agent-singleton", "engine-test-coding-agent-runtime", "engine-test-coding-agent-native",
}
_ENGINE_JOBS = {"engine-check"} | _ENGINE_NATIVE_JOBS | _ENGINE_TEST_JOBS
_PARTS = {"engine_talk", "engine_only"}
_MACOS_JOBS = {key for key, job in _JOBS.items() if "macos" in str(job.get("runs-on"))}


def _api(*, parents=("dev", "head"), entry_tree="t-head", behind_by=0, runs=None, total=None):
    """The four answers ``passed_on_this_tree`` reads, for an entry of one up-to-date pull request."""
    runs = runs if runs is not None else [("Rust tests (Linux)", "success"), ("Rust tests (macOS)", "success")]
    answers = {
        "repos/o/r/git/commits/entry": {"parents": [{"sha": sha} for sha in parents], "tree": {"sha": entry_tree}},
        "repos/o/r/git/commits/head": {"parents": [], "tree": {"sha": "t-head"}},
        "repos/o/r/compare/dev...head": {"behind_by": behind_by},
    }
    listed = [{"name": name, "conclusion": conclusion, "app": {"slug": app}}
              for name, conclusion, *rest in runs for app in [rest[0] if rest else "github-actions"]]
    for page in range(1, len(listed) // 100 + 3):
        answers[f"repos/o/r/commits/head/check-runs?per_page=100&page={page}"] = {
            "total_count": len(listed) if total is None else total,
            "check_runs": listed[(page - 1) * 100:page * 100]}
    return answers.__getitem__


def _tested(**kwargs) -> list[str]:
    return passed_on_this_tree(_api(**kwargs), "o/r", "dev", "entry")


def test_an_entry_with_the_tree_of_a_green_head_lists_what_passed_there():
    assert _tested() == ["Rust tests (Linux)", "Rust tests (macOS)"]


@pytest.mark.parametrize("kwargs", [
    {"entry_tree": "t-merged"},               # the merge changed files: dev had commits the head lacks
    {"behind_by": 1},                         # same files, but the pull request run merged a dev the head lacks
    {"parents": ("dev", "head", "other")},
    {"parents": ("older-dev", "head")},       # an entry built on another entry, not on the dev head
    {"total": 3},                             # the list is shorter than its own count: the answer is partial
])
def test_any_other_entry_runs_everything(kwargs):
    assert _tested(**kwargs) == []


def test_a_check_counts_only_when_every_run_of_it_passed_and_actions_reported_it():
    runs = [("Rust tests (Linux)", "success"), ("Rust tests (Linux)", "failure"),
            ("Rust tests (macOS)", "skipped"), ("App (build, test and capture)", "success", "someone-else"),
            ("CI script tests", "success")]
    assert _tested(runs=runs) == ["CI script tests"]


def test_a_failure_on_a_later_page_of_check_runs_still_counts():
    runs = [("Lint", "success")] * 100 + [("Rust tests (macOS)", "success"), ("Rust tests (Linux)", "failure")]
    assert _tested(runs=runs) == ["Lint", "Rust tests (macOS)"]


def _started(tested: str, detect: str = "success", *, event: str = "merge_group", ref: str = "refs/heads/dev",
             lanes: dict[str, str] | None = None, native_result: str = "success", build_result: str = "success") -> set[str]:
    outputs = {**(_ALL_LANES if lanes is None else lanes), "tested": tested}
    ctx = {"github": {"event_name": event, "ref": ref},
           "needs": {
               "detect": {"result": detect, "outputs": outputs},
               "engine-native-linux-x64": {"result": native_result},
               "rust_macos_build": {"result": build_result},
           },
           "__status__": {"cancelled": False, "always": True}}
    return {key for key, job in _JOBS.items() if gha.condition(job.get("if", "true"), ctx)}


@pytest.mark.parametrize(("name", "worker"), [
    ("Rust tests (Linux)", "rust_shard"),
    ("Engine contract (goal)", "goal_shard"),
    ("Rust tests (macOS)", "rust_macos_shard"),
    ("Rust tests (Linux arm64)", "rust_arm64_shard"),
    ("App (build, test and capture)", "app_shard"),
])
def test_required_check_requires_every_partition(name: str, worker: str) -> None:
    [gate_id] = [key for key, job in _JOBS.items() if job["name"] == name]
    gate = _JOBS[gate_id]
    assert name in GATES
    assert set(gate["needs"]) == {"detect", worker}
    strategy = _JOBS[worker]["strategy"]
    assert strategy["fail-fast"] is False
    if worker != "app_shard":  # test_the_app_parts_run_every_browser_spec_once
        parts = strategy["matrix"]["partition"]
        assert len(parts) > 1
        assert sorted(parts) == [f"hash:{i}/{len(parts)}" for i in range(1, len(parts) + 1)]
        [selection] = [s["env"]["TEST_PARTITION"] for s in _JOBS[worker]["steps"] if "TEST_PARTITION" in s.get("env", {})]
        assert [gha.render(selection, {"matrix": {"partition": part}}) for part in parts] == parts
    for event in ("pull_request", "merge_group"):
        for tested, active, detect in (("[]", "true", "success"), ("[]", "false", "success"),
                                       (f'["{name}"]', "true", "success"), ("", "", "failure")):
            started = _started(tested, detect, event=event, lanes={"core": active, "contract": active, "macos": active, "arm64": active,
                                                                          "app": active})
            required = event == "merge_group" and name == "Rust tests (Linux)"
            expected = detect == "failure" or (tested == "[]" and (active == "true" or required))
            if name in ("Rust tests (macOS)", "Rust tests (Linux arm64)"):
                expected = expected and event == "merge_group"
            assert (worker in started) == (gate_id in started) == expected
    [step] = gate["steps"]
    for result in ("success", "failure", "cancelled", "skipped"):
        ctx = {
            "github": {"event_name": "merge_group"},
            "needs": {"detect": {"result": "success", "outputs": _ALL_LANES}, worker: {"result": result}},
            "__status__": {"always": True, "cancelled": result == "cancelled"},
        }
        assert gha.condition(gate["if"], ctx) and gha.condition(step["if"], ctx)
        env = {key: gha.to_string(gha.render(value, ctx)) for key, value in step["env"].items()}
        check = subprocess.run(["bash", "-e", "-c", step["run"]], env=env, check=False)
        assert check.returncode == (0 if result == "success" else 1)


@pytest.mark.parametrize("failing", [False, True])
def test_the_app_parts_run_every_browser_spec_once(failing: bool, tmp_path: Path) -> None:
    job = _JOBS["app_shard"]
    [step] = [s for s in job["steps"] if "npx playwright test" in s.get("run", "")]
    stubs = 'docker() { :; }\nip() { :; }\nsleep() { :; }\nnpx() { printf "%s\\n" "$@" > "$RUNNER_TEMP/args"; return "$FAIL"; }\n'
    chosen = []
    for part in job["strategy"]["matrix"]["part"]:
        env = {key: gha.to_string(gha.render(value, {"matrix": {"part": part}})) for key, value in step["env"].items()}
        result = subprocess.run(["bash", "-e", "-c", stubs + step["run"]], check=False, capture_output=True, timeout=30,
                                env={**os.environ, **env, "RUNNER_TEMP": str(tmp_path), "FAIL": str(int(failing))})
        assert result.returncode == int(failing), part
        chosen.append((tmp_path / "args").read_text(encoding="utf-8").splitlines()[4:])
    pattern, count = step["env"]["CORE_SPECS"], len(chosen) - 1
    assert chosen == [["--grep", pattern], *(["--grep-invert", pattern, f"--shard={i}/{count}"] for i in range(1, count + 1))]
    # Only the first part has a Rust toolchain and a Postgres for the specs that start a core.
    specs = (_REPO / "apps/web/tests").rglob("*.spec.ts")
    for spec in specs:
        assert bool(re.search(pattern, spec.name)) == ("owner-core" in spec.read_text(encoding="utf-8")), spec.name


def test_the_app_checks_and_tests_run_in_one_part() -> None:
    job = _JOBS["app_shard"]
    for command in ("npm run check:personal", "npm run generate", "npm test", "cargo --version"):
        [step] = [s for s in job["steps"] if s.get("run", "").startswith(command)]
        assert [p for p in job["strategy"]["matrix"]["part"] if gha.condition(step["if"], {"matrix": {"part": p}})] == ["core"], command


@pytest.mark.parametrize("worker", ["rust_shard", "rust_arm64_shard"])
def test_one_partition_runs_clippy(worker: str) -> None:
    job = _JOBS[worker]
    [clippy] = [step for step in job["steps"] if "cargo clippy" in step.get("run", "")]
    parts = range(len(job["strategy"]["matrix"]["partition"]))
    assert sum(gha.condition(clippy.get("if", "true"), {"strategy": {"job-index": i}}) for i in parts) == 1


@pytest.mark.parametrize("result", ["failure", "cancelled", "skipped"])
def test_without_a_macos_build_no_part_starts_and_the_required_check_still_judges_them(result: str) -> None:
    started = _started("[]", build_result=result)
    assert "rust_macos_shard" not in started
    assert "rust-macos" in started  # It fails on the skipped parts (test_required_check_requires_every_partition).


def test_the_queue_skips_exactly_the_jobs_named_as_passed():
    everything = _started("[]")
    assert {"rust", "rust-macos", "app", "helper-macos", "ci-scripts", "engine_contract", "engine_contract_goal"} | _ENGINE_JOBS <= everything
    assert everything - _started(
        '["Rust tests (macOS)", "App (build, test and capture)", "Engine contract", "Engine contract (goal)", "Engine checks", "Engine tests (lina)"]'
    ) == {"rust-macos", "rust_macos_build", "rust_macos_shard", "app", "app_shard", "engine_contract_goal", "goal_shard", "engine-check", "engine-test-lina"} | _PARTS


@pytest.mark.parametrize(("event", "detect", "lane", "tested", "skip"), [
    ("pull_request", "success", "true", "[]", False),
    ("merge_group", "success", "true", '["Engine contract (talk)"]', False),
    ("merge_group", "failure", "", "", False),
    ("merge_group", "failure", "false", '["Engine contract"]', False),
    ("pull_request", "success", "false", "[]", True),
    ("merge_group", "success", "true", '["Engine contract"]', True),
    ("push", "success", "true", "[]", True),
])
def test_engine_contract_verdict(event, detect, lane, tested, skip):
    [gate] = [job for job in _JOBS.values() if job["name"] == "Engine contract"]
    assert set(gate["needs"]) == {"detect", "installed_postgres", "rust-arm64", "core-talk", "core-talk-smoke",
                                  "app-glasses", "browser", "engine-check-rs", "binaries-x64", "binaries-arm64"} | _PARTS
    started = _started(tested, detect, event=event, lanes={**_ALL_LANES, "contract": lane})
    assert started & _PARTS == (set() if skip else _PARTS)
    step, _, _ = gate["steps"]
    for talk, extra in product(("success", "failure", "cancelled", "skipped"), repeat=2):
        ctx = {
            "github": {"event_name": event},
            "needs": {
                "detect": {"result": detect, "outputs": {"contract": lane, "tested": tested}},
                "engine_talk": {"result": talk}, "engine_only": {"result": extra},
            },
            "__status__": {"always": True, "cancelled": "cancelled" in (talk, extra)},
        }
        assert gha.condition(gate["if"], ctx) and gha.condition(step["if"], ctx)
        env = {key: gha.to_string(gha.render(value, ctx)) for key, value in step["env"].items()}
        result = subprocess.run(["bash", "-e", "-c", step["run"]], env=env, check=False)
        expected = talk == extra == "success" or (skip and talk == extra == "skipped")
        assert result.returncode == (0 if expected else 1), (talk, extra)


@pytest.mark.parametrize("event", ["merge_group", "pull_request", "push", "schedule"])
def test_the_store_tests_on_the_installed_postgres_judge_every_queue_entry(event: str) -> None:
    names = json.dumps([job["name"] for job in _JOBS.values()])
    nothing = {lane: "false" for lane in _ALL_LANES}
    queued = event == "merge_group"
    for started in (_started(names, event=event, lanes=nothing), _started("", "failure", event=event, lanes={})):
        assert ("installed_postgres" in started) == queued and "engine_contract" in started
    _, step, _ = _JOBS["engine_contract"]["steps"]
    for result in ("success", "failure", "cancelled", "skipped"):
        ctx = {"github": {"event_name": event}, "needs": {"installed_postgres": {"result": result}},
               "__status__": {"always": True, "cancelled": result == "cancelled"}}
        assert gha.condition(step["if"], ctx) == queued
        env = {key: gha.to_string(gha.render(value, ctx)) for key, value in step["env"].items()}
        assert (subprocess.run(["bash", "-e", "-c", step["run"]], env=env, check=False).returncode == 0) == (result == "success")


# macOS runners are few (lina#2003): a pull request skips its macOS jobs and its queue entry, the gate before the trunk,
# runs them. A red-fix pull request still runs them, so it can show that it fixes the trunk's red.
def test_macos_jobs_run_in_the_queue_and_not_on_the_pull_request():
    assert {"rust_macos_build", "rust_macos_shard", "helper-macos", "engine-native-darwin-arm64"} <= _MACOS_JOBS
    assert not _started("[]", event="pull_request") & _MACOS_JOBS
    assert _started("[]", event="merge_group") >= _MACOS_JOBS
    assert _started("[]", event="pull_request", lanes={**_ALL_LANES, "dev_red_fix": "true"}) >= _MACOS_JOBS
    assert _started("[]", event="workflow_dispatch") >= _MACOS_JOBS


def test_lint_runs_on_every_entry():
    names = [job["name"] for job in _JOBS.values()]
    assert {"lint", "detect"} <= _started(str(names).replace("'", '"'))


def test_queue_keeps_linux_and_selects_platform_rust_jobs_only_on_risk():
    platforms = {"rust-macos", "rust-arm64"}
    ordinary = {**_ALL_LANES, "core": "false", "macos": "false", "arm64": "false"}
    assert _started("[]", lanes=ordinary) & (platforms | {"rust"}) == {"rust"}
    assert platforms <= _started("[]")
    assert platforms <= _started("[]", "failure", lanes={})
    assert not platforms & _started("[]", event="pull_request")
    assert not platforms & _started("[]", "failure", event="pull_request", lanes={})
    assert not platforms & _started('["Rust tests (Linux arm64)", "Rust tests (macOS)"]')


def test_a_failed_detect_skips_nothing():
    ctx = {"github": {"event_name": "merge_group"},
           "needs": {"detect": {"result": "failure", "outputs": {}}, "engine-native-linux-x64": {"result": "success"}},
           "__status__": {"cancelled": False, "always": True}}
    assert {"rust", "rust-macos", "app", "ci-scripts", "engine_contract", "engine_contract_goal"} | _ENGINE_JOBS | _PARTS <= {
        key for key, job in _JOBS.items() if gha.condition(job.get("if", "true"), ctx)}


def test_push_to_dev_runs_only_post_merge_jobs_and_no_merge_queue_duplicates():
    assert _started("[]", event="push", lanes={**_ALL_LANES, "engine": "false"}) == {
        "detect", "test-image", "engine_contract",
        "rust-cache-linux", "rust-cache-contract",
    }
    assert _started("[]", event="push", lanes={**_ALL_LANES, "engine": "true"}) == {
        "detect", "test-image", "rust-cache-linux", "rust-cache-contract",
    } | _ENGINE_NATIVE_JOBS - {"engine-native-darwin-arm64"} | {"engine_contract"}


def _rust_cache(job: dict) -> dict | None:
    return next((step.get("with") or {} for step in job.get("steps", []) if "Swatinem/rust-cache@" in step.get("uses", "")), None)


def _cache_env(job: dict) -> dict:
    return {key: value for key, value in (job.get("env") or {}).items() if key.startswith(("CARGO", "RUST"))}


def _saves_rust_cache(job: dict, event: str) -> int:
    cache = _rust_cache(job)
    if cache is None:
        return 0
    saves = cache.get("save-if", True)
    matrix = ((job.get("strategy") or {}).get("matrix") or {}).get("partition")
    indices = range(len(matrix)) if matrix else (0,)
    if saves is True:
        return len(indices)
    return sum(
        gha.condition(saves, {"github": {"event_name": event}, "strategy": {"job-index": i}})
        for i in indices
    )


def _rust_cache_problems(jobs: dict) -> list[str]:
    queue = _started("[]")
    trunk_events = {event: _started("[]", event=event) for event in ("push", "schedule")}
    problems = []
    for key, job in jobs.items():
        if (cache := _rust_cache(job)) is None or key not in queue:
            continue
        for event in ("pull_request", "merge_group", "workflow_dispatch"):
            if _saves_rust_cache(job, event):
                problems.append(f"{key} saves {cache['shared-key']} on {event}")
        saved_by_trunk = any(
            _rust_cache(other)["shared-key"] == cache["shared-key"]
            and _cache_env(other) == _cache_env(job)
            and _saves_rust_cache(other, event) > 0
            for event, started in trunk_events.items()
            for name, other in jobs.items()
            if name in started and _rust_cache(other) is not None
        )
        if not saved_by_trunk:
            problems.append(f"{key} reads {cache['shared-key']} but no trunk run saves it with its environment")
    return problems


# A Rust cache saved by a pull request or queue entry sits on a ref no other run reads (lina#2003). Every key such a run
# reads is saved on the trunk, by a push or by the nightly run (which alone runs the macOS and arm64 jobs there), from a
# job whose Cargo environment (part of the cache key) is the same and whose save-if actually holds on that event.
def test_every_rust_cache_a_queue_entry_reads_is_saved_by_the_trunk_with_its_environment():
    assert _rust_cache_problems(_JOBS) == []


def test_rust_cache_check_rejects_a_trunk_job_whose_save_if_is_false():
    fake = {
        "rust_arm64_shard": {
            "env": _cache_env(_JOBS["rust_arm64_shard"]),
            "steps": [{"uses": "Swatinem/rust-cache@v2", "with": {
                "shared-key": "rust-arm64",
                "save-if": "${{ github.event_name == 'push' }}",
            }}],
        },
    }
    assert _rust_cache_problems({**_JOBS, **fake}) == [
        "rust_arm64_shard reads rust-arm64 but no trunk run saves it with its environment",
    ]


def test_arm64_cache_is_saved_once_nightly_and_binaries_jobs_drop_unused_caches():
    arm64 = _JOBS["rust_arm64_shard"]
    assert _saves_rust_cache(arm64, "schedule") == 1
    for event in ("pull_request", "merge_group", "workflow_dispatch", "push"):
        assert _saves_rust_cache(arm64, event) == 0, event
    cache = _rust_cache(arm64)
    [clippy] = [step for step in arm64["steps"] if "cargo clippy" in step.get("run", "")]
    for i in range(len(arm64["strategy"]["matrix"]["partition"])):
        ctx = {"github": {"event_name": "schedule"}, "strategy": {"job-index": i}}
        assert gha.condition(cache["save-if"], ctx) == gha.condition(clippy["if"], ctx)
    for key in ("binaries-x64", "binaries-arm64"):
        assert _rust_cache(_JOBS[key]) is None, key


# A push to the trunk runs no macOS job (lina#2003): its nightly run runs every check, macOS included, and a red one
# blocks a release tag (scripts/release/ci_passed.py). It runs the full talk suite instead of its smoke test and the
# browser task suite only when its files change. The cache-warming jobs only save the trunk's caches on a push.
def test_the_nightly_run_uses_full_talk_and_a_push_no_macos_job():
    assert _started("[]", event="schedule") == set(_JOBS) - {
        "quick-proof", "browser", "core-talk-smoke", "installed_postgres", "rust-cache-linux", "rust-cache-contract",
    }
    assert not _started("[]", event="push") & _MACOS_JOBS


@pytest.mark.parametrize("event", ["push", "schedule", "workflow_dispatch", "pull_request", "merge_group"])
def test_mac_worker_is_checked_on_every_native_run_but_uploaded_only_on_nightly_and_dispatch(event):
    job = _JOBS["engine-native-darwin-arm64"]
    for name in ("Build the Apple Silicon worker", "Check the unpacked worker and engine"):
        [step] = [s for s in job["steps"] if s.get("name") == name]
        assert gha.condition(step.get("if", "true"), {"github": {"event_name": event}})
    uploads = [step for step in job["steps"] if step.get("with", {}).get("name") == "lina-darwin-arm64"]
    [upload] = uploads
    assert gha.condition(upload["if"], {"github": {"event_name": event}}) == (event in {"schedule", "workflow_dispatch"})


def test_mac_archive_checks_both_unpacked_files_with_the_input_before_verify_arch(tmp_path):
    steps = _JOBS["engine-native-darwin-arm64"]["steps"]
    [check] = [s["run"] for s in steps if s.get("name") == "Check the unpacked worker and engine"]
    for path in ("target/release/lina-node", "agent-runtime/packages/coding-agent/dist/lina-agent-runtime"):
        binary = tmp_path / path
        binary.parent.mkdir(parents=True)
        binary.write_text('#!/bin/sh\n[ "$1" = --version ] && echo "${0##*/} version"\n', encoding="utf-8")
        binary.chmod(0o755)
    result = subprocess.run(
        ["bash", "-eo", "pipefail", "-c", 'lipo() { echo "$@"; }\n' + check],
        cwd=tmp_path, env={**os.environ, "RUNNER_TEMP": str(tmp_path)}, check=True, capture_output=True, text=True,
    )
    assert result.stdout.splitlines() == [
        "lina-node -verify_arch arm64", "lina-node version",
        "lina-agent-runtime -verify_arch arm64", "lina-agent-runtime version",
    ]


def test_engine_jobs_skip_cleanly_when_engine_lane_is_off():
    started = _started("[]", event="pull_request", lanes={**_ALL_LANES, "engine": "false"})
    assert not (started & _ENGINE_JOBS)


def test_engine_check_rs_follows_engine_rs_lane_and_skips_on_push():
    assert "engine-check-rs" in _started("[]", event="pull_request")
    assert "engine-check-rs" not in _started("[]", event="pull_request", lanes={**_ALL_LANES, "engine_rs": "false"})
    assert "engine-check-rs" not in _started('["Engine Rust checks"]', event="merge_group")
    assert "engine-check-rs" not in _started("[]", event="push")
    assert "engine-check-rs" in _started("[]", event="schedule")
    assert "engine-check-rs" in _started("[]", event="workflow_dispatch")


def test_engine_tests_skip_when_linux_native_build_fails():
    started = _started("[]", event="pull_request", native_result="failure")
    assert not (started & _ENGINE_TEST_JOBS)


def test_workflow_dispatch_runs_every_suite_in_full():
    assert _started("[]", event="workflow_dispatch", lanes={**_ALL_LANES, "full": "true"}) == set(_JOBS) - {"core-talk-smoke"}


def test_main_and_sensitive_pull_requests_run_the_nightly_suites_and_installed_postgres():
    full = {**_ALL_LANES, "full": "true"}
    nightly = _started("[]", event="schedule", lanes=full)
    for event in ("push", "pull_request"):
        jobs = _started("[]", event=event, ref="refs/heads/main" if event == "push" else "refs/pull/1/merge", lanes=full)
        assert (nightly - {"test-image"}) | {"installed_postgres", "browser"} <= jobs
        assert _MACOS_JOBS <= jobs
        step = _JOBS["engine_contract"]["steps"][1]
        assert gha.condition(step["if"], {"github": {"event_name": event}, "needs": {"detect": {"outputs": full}},
                                          "__status__": {"always": True}})


@pytest.mark.parametrize("event", ["schedule", "workflow_dispatch", "pull_request", "merge_group"])
def test_talk_regressions_fail_the_full_check_even_after_a_green_smoke(event: str, tmp_path: Path) -> None:
    full = event in {"schedule", "workflow_dispatch"}
    running = _started("[]", event=event) & {"core-talk", "core-talk-smoke"}
    assert running == ({"core-talk"} if full else {"core-talk-smoke"})
    [key] = running
    job = _JOBS[key]
    if event == "merge_group":
        assert key not in _started(f'["{job["name"]}"]')
    [step] = [s for s in job["steps"] if "LINA_AGENT_RUNTIME" in s.get("env", {})]
    # Inject one failed scenario at a time at the core boundary. Every selected failure must propagate.
    for script in ("reload-steer", "attach-reply", "reload-stream", "safe-retry"):
        result = subprocess.run(
            ["bash", "-e", "-c", 'function scripts/mock-core.sh { [[ "$1" != "$FAIL" ]]; }\njq() { return 0; }\n' + step["run"]],
            cwd=tmp_path, check=False, timeout=10,
            env={**os.environ, "GITHUB_JOB": key, "GITHUB_EVENT_NAME": event,
                 "RUNNER_TEMP": str(tmp_path), "FAIL": f"apps/web/tests/{script}.mock.json"},
        )
        assert result.returncode == int(full or script in {"reload-steer", "attach-reply"}), script


def test_dev_red_fix_pr_runs_platform_jobs_but_no_unrelated_artifacts():
    started = _started("[]", event="pull_request", lanes={**_ALL_LANES, "engine": "false", "dev_red_fix": "true"})
    assert {"rust-macos", "rust-arm64"} | _ENGINE_NATIVE_JOBS <= started
    assert not started & {"binaries-x64", "binaries-arm64"}
    assert "app-arm64" not in _JOBS


@pytest.mark.parametrize("event", ["pull_request", "merge_group"])
def test_targeted_checks_follow_their_own_lanes_and_reuse(event: str) -> None:
    targeted = {"app-glasses", "browser"}
    off = {**_ALL_LANES, "glasses": "false", "browser": "false"}
    assert _started("[]", event=event) - _started("[]", event=event, lanes=off) == targeted
    assert targeted <= _started("", "failure", event=event, lanes={})
    passed = '["App glasses lens (simulator)", "Browser task suite"]'
    assert not _started(passed, event=event) & targeted


@pytest.mark.parametrize("event", ["pull_request", "merge_group"])
def test_arm_tests_follow_queue_risk_and_preflight_repairs(event: str) -> None:
    off = {**_ALL_LANES, "arm64": "false"}
    assert "rust-arm64" not in _started("[]", event=event, lanes=off)
    assert ("rust-arm64" in _started("[]", event=event)) == (event == "merge_group")
    assert ("rust-arm64" in _started("", "failure", event=event, lanes={})) == (event == "merge_group")
    repair = {**off, "dev_red_fix": "true"}
    assert "rust-arm64" in _started("[]", event=event, lanes=repair)
    assert "rust-arm64" not in _started('["Rust tests (Linux arm64)"]', event=event, lanes=repair)
