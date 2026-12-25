"""The parallel Rust test run takes its binaries from cargo's own build messages
(scripts/ci/cargo_test_parallel.py)."""

from __future__ import annotations

import json
import os
import select
import shlex
import subprocess
import sys
import threading
import tomllib
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from scripts.ci import cargo_test_parallel
from scripts.ci.cargo_test_parallel import _run, binaries, engine_targets, finished, ignored, schedule
from tests.ci import _gha_expr as gha


def test_engine_targets_include_nested_gates_but_exclude_whole_targets(tmp_path: Path) -> None:
    (tmp_path / "Cargo.toml").write_text('[[test]]\nname="whole"\nrequired-features=["engine"]\n')
    tests = tmp_path / "tests"
    (tests / "mixed").mkdir(parents=True)
    (tests / "mixed.rs").write_text("mod nested;")
    (tests / "mixed/nested.rs").write_text('#[cfg(feature="engine")]\n#[test] fn live() {}')
    (tests / "whole.rs").write_text('#![cfg(feature = "engine")]')
    (tests / "ordinary.rs").write_text("#[test] fn default_case() {}")
    assert engine_targets(tmp_path) == ["mixed"]


def test_engine_jobs_cover_full_targets_and_feature_gated_cases() -> None:
    root = Path(__file__).resolve().parents[2]
    core = root / "core"
    manifest = tomllib.loads((core / "Cargo.toml").read_text())
    full = {t["name"] for t in manifest["test"] if "engine" in t.get("required-features", [])}
    jobs = YAML(typ="safe").load((root / ".github/workflows/ci.yml").read_text())["jobs"]
    whole = set()
    extra = False
    for job in ("engine_talk", "engine_only", "goal_shard"):
        assert jobs[job]["needs"] == "detect"
        for step in jobs[job]["steps"]:
            for line in step.get("run", "").splitlines():
                args = shlex.split(line)
                if args[:2] != ["python3", "scripts/ci/cargo_test_parallel.py"]:
                    continue
                if not gha.condition(step.get("if"), {"github": {"job": job}}):
                    continue
                if "--engine-only" in args:
                    assert job == "engine_only"
                    extra = True
                else:
                    assert job == ("engine_talk" if "engine_talk" in args else "goal_shard")
                    assert args[args.index("--features") + 1] == "engine"
                    whole.update(args[i + 1] for i, arg in enumerate(args) if arg == "--test")
    assert whole == full
    assert extra and engine_targets(core)


def _artifact(name: str, *, test: bool, executable: str | None, package: str = "lina-core", manifest_dir: str | None = None) -> str:
    folder = manifest_dir or ("core" if package == "lina-core" else package)
    return json.dumps({"reason": "compiler-artifact", "manifest_path": f"/repo/{folder}/Cargo.toml",
                       "target": {"name": name}, "profile": {"test": test}, "executable": executable})


def test_every_test_binary_cargo_built_runs_once_from_its_package_folder():
    messages = [
        _artifact("serde", test=False, executable=None),
        _artifact("lina-core", test=False, executable="/repo/target/debug/lina-core"),
        _artifact("lina_core", test=True, executable="/repo/target/debug/deps/lina_core-1"),
        _artifact("store", test=True, executable="/repo/target/debug/deps/store-2"),
        _artifact("entry", test=True, executable="/repo/target/debug/deps/entry-3", package="lina-mock-magpie", manifest_dir="tests/mock-gateway"),
        json.dumps({"reason": "build-finished", "success": True}),
    ]
    assert binaries(messages) == [
        ("lina-core lina_core", "/repo/target/debug/deps/lina_core-1", "/repo/core"),
        ("lina-core store", "/repo/target/debug/deps/store-2", "/repo/core"),
        ("mock-gateway entry", "/repo/target/debug/deps/entry-3", "/repo/tests/mock-gateway"),
    ]


def test_long_goal_binaries_get_the_first_two_slots_even_when_built_last() -> None:
    built = binaries([
        _artifact(name, test=True, executable=f"/bin/{name}")
        for name in ("contract", "voice", "goal_suite")
    ])
    parallel, after = schedule(built)
    assert {run[1] for run in parallel[:2]} == {"/bin/goal_suite", "/bin/voice"}
    assert sorted(parallel) == sorted((*binary, []) for binary in built)
    assert after == []


LISTING = "the_listing_of_2000_files_and_200_commits_takes_at_most_half_again_the_bare_tree"


def test_the_listing_timing_test_runs_alone_after_the_other_binaries():
    forge = ("lina-core forge", "/repo/target/debug/deps/forge-1", "/repo/core")
    store = ("lina-core store", "/repo/target/debug/deps/store-2", "/repo/core")
    parallel, after = schedule([forge, store])
    assert parallel == [
        (*forge, ["--skip", LISTING]),
        (*store, []),
    ]
    assert after == [(*forge, [LISTING, "--exact"])]


def test_an_alone_run_that_matched_no_test_fails():
    ran = b"test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 17 filtered out"
    none = b"test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 18 filtered out"
    assert finished(0, ran, [LISTING, "--exact"]) == 0
    assert finished(0, none, [LISTING, "--exact"]) == 1
    assert finished(0, b"test result: ok. 10 passed; 0 failed", ["--skip", LISTING]) == 0


def test_an_exact_batch_must_pass_every_selected_test() -> None:
    partial = b"test first ... ok\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 1 filtered out"
    assert finished(0, partial, ["--exact", "first", "second"]) == 1
    assert finished(0, partial, ["--exact", "second"]) == 1
    assert finished(0, partial, ["--exact", "first"]) == 0
    assert finished(0, b"test first - should panic ... ok\n", ["--exact", "first"]) == 0


def test_empty_exact_selection_cannot_pass_by_running_the_whole_binary() -> None:
    all_tests = b"test first ... ok\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 filtered out"
    assert finished(0, all_tests, ["--exact"]) == 1


def test_nested_harness_cannot_add_or_satisfy_an_exact_case() -> None:
    output = (b"running 1 test\nrunning 1 test\ntest smoke ... ok\n"
              b"test result: ok. 1 passed; 0 failed; 0 ignored;\n"
              b"test repository ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored;\n")
    assert finished(0, output, ["--exact", "repository"]) == 0
    assert finished(0, output, ["--exact", "repository", "smoke"]) == 1


def test_exact_batch_counts_a_sibling_finishing_during_a_child_run() -> None:
    output = (b"running 2 tests\nrunning 1 test\ntest sibling ... ok\ntest smoke ... ok\n"
              b"test result: ok. 1 passed; 0 failed; 0 ignored;\n"
              b"test repository ... ok\ntest result: ok. 2 passed; 0 failed; 0 ignored;\n")
    assert finished(0, output, ["--exact", "repository", "sibling"]) == 0
    assert finished(0, output, ["--exact", "repository"]) == 1


def test_a_build_without_the_forge_binary_runs_nothing_after_the_batch():
    entry = ("mock-gateway entry", "/repo/target/debug/deps/entry-3", "/repo/tests/mock-gateway")
    parallel, after = schedule([entry])
    assert parallel == [(*entry, [])]
    assert after == []


def test_a_binary_that_ignored_a_test_fails_and_one_that_ran_them_all_does_not():
    ran = b"running 2 tests\ntest a ... ok\ntest b ... ok\n\ntest result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n"
    skipped = (b"running 2 tests\ntest a ... ok\ntest b ... ignored, needs a store\n\n"
               b"test result: ok. 1 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.01s\n")
    assert (ignored(ran), finished(0, ran, [])) == (0, 0)
    assert (ignored(skipped), finished(0, skipped, [])) == (1, 1)
    # A binary's unit tests and a second harness each print a result line: every one counts.
    assert ignored(skipped + ran + skipped) == 2


def test_run_keeps_stderr_out_of_exact_libtest_stdout(tmp_path: Path) -> None:
    script = (
        "import sys; "
        "sys.stdout.write('test alpha ... '); sys.stdout.flush(); "
        "sys.stderr.write('lina-node: took run\\n'); sys.stderr.flush(); "
        "sys.stdout.write('ok\\n\\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\\n')"
    )
    binary = tmp_path / "fake_test"
    binary.write_text(f"#!/bin/sh\nexec {shlex.quote(sys.executable)} -c {shlex.quote(script)}\n")
    binary.chmod(0o755)
    _, code, _, output = _run(("lina-core fake", str(binary), str(tmp_path), ["--exact", "alpha"]))
    assert code == 0
    assert b"lina-node: took run" in output


def _calls(monkeypatch, *args: str, partition: str | None) -> list[list[str]]:
    """The commands a run starts, with one test binary whose case `alpha` is in the partition."""
    calls: list[list[str]] = []
    suite = {"package-name": "lina-node", "binary-name": "lina-node", "binary-path": "/repo/target/node", "cwd": "/repo",
             "status": "listed", "testcases": {"alpha": {"ignored": False, "filter-match": {"status": "matches"}}}}

    def run(command, **_kwargs):
        calls.append(command)
        out = json.dumps({"rust-suites": {"node": suite}}).encode() if "list" in command else b"test alpha ... ok\n"
        return subprocess.CompletedProcess(command, 0, stdout=out, stderr=b"")

    monkeypatch.setattr(cargo_test_parallel.subprocess, "run", run)
    monkeypatch.setattr(sys, "argv", ["cargo_test_parallel.py", "--jobs", "2", *args])
    monkeypatch.delenv("TEST_PARTITION", raising=False)
    if partition:
        monkeypatch.setenv("TEST_PARTITION", partition)
    assert cargo_test_parallel.main() == 0
    return calls


def test_the_run_that_writes_an_archive_runs_the_doc_tests_and_no_part_repeats_them(monkeypatch, tmp_path: Path) -> None:
    monkeypatch.chdir(tmp_path)
    docs, pack = _calls(monkeypatch, "--write-archive", "a.tar.zst", "--workspace", partition=None)
    assert docs == ["cargo", "test", "--locked", "--workspace", "--doc"]
    assert pack == ["cargo", "nextest", "archive", "--locked", "--workspace", "--archive-file", "a.tar.zst"]
    for part in ("hash:1/2", "hash:2/2"):
        listing, tests = _calls(monkeypatch, "--from-archive", "a.tar.zst", partition=part)
        assert listing[:3] == ["cargo", "nextest", "list"]
        assert listing[3:-4] == ["--archive-file", "a.tar.zst", "--extract-to", "."]
        assert listing[-4:-2] == ["--partition", part]
        assert tests == ["/repo/target/node", "--exact", "alpha"]
        assert (tmp_path / "target/tmp").is_dir()


def test_only_the_last_partition_runs_the_doc_tests(monkeypatch) -> None:
    ran = [part for part in ("hash:1/4", "hash:2/4", "hash:3/4", "hash:4/4")
           if any("--doc" in call for call in _calls(monkeypatch, "--workspace", partition=part))]
    assert ran == ["hash:4/4"]


def test_an_archive_is_never_written_for_one_partition(monkeypatch) -> None:
    with pytest.raises(SystemExit):
        _calls(monkeypatch, "--write-archive", "a.tar.zst", "--workspace", partition="hash:2/2")


def test_the_macos_archive_holds_the_whole_workspace() -> None:
    workflow = YAML(typ="safe").load((Path(__file__).resolve().parents[2] / ".github/workflows/ci.yml").read_text(encoding="utf-8-sig"))
    [script] = [step["run"] for step in workflow["jobs"]["rust_macos_build"]["steps"] if "--write-archive" in step.get("run", "")]
    commands = [line.strip() for line in script.splitlines() if not line.strip().startswith("#")]
    assert len(commands) == 2
    assert all(command.endswith(" --workspace --features lina-node/test-tools") or
               command == "cargo build --locked --workspace --bins --tests --features lina-node/test-tools" for command in commands)


@pytest.mark.parametrize(("partition", "extra"), [(None, []), ("hash:1/2", ["--workspace"])])
def test_an_archive_is_tested_only_by_partition_and_with_its_own_selection(monkeypatch, partition, extra) -> None:
    with pytest.raises(SystemExit):
        _calls(monkeypatch, "--from-archive", "a.tar.zst", *extra, partition=partition)


def _standin(tmp_path: Path, body: str) -> Path:
    binary = tmp_path / "fake_test"
    binary.write_text(f"#!/bin/sh\n{body}\n")
    binary.chmod(0o755)
    return binary


def _main_standin(monkeypatch, tmp_path: Path, binary: Path, *args: str) -> int:
    monkeypatch.setattr(cargo_test_parallel, "build", lambda _selection: [("pkg fake", str(binary), str(tmp_path))])
    monkeypatch.setattr(sys, "argv", ["cargo_test_parallel.py", "--jobs", "1", *args, "--test", "standin"])
    monkeypatch.delenv("TEST_PARTITION", raising=False)
    codes: list[int] = []
    thread = threading.Thread(target=lambda: codes.append(cargo_test_parallel.main()), daemon=True)
    thread.start()
    thread.join(20)
    assert codes, "the script still waits for the binary"
    return codes[0]


def test_a_hung_binary_is_named_with_its_output_so_far_and_the_script_exits_1(tmp_path: Path, monkeypatch, capsys) -> None:
    binary = _standin(tmp_path, "printf 'running 1 test\\n'\nprintf 'test hangs ... \\n'\nprintf 'partial-output\\n'\nexec sleep 60")
    code = _main_standin(monkeypatch, tmp_path, binary, "--limit", "2")
    printed = capsys.readouterr().out
    assert code == 1
    assert "pkg fake" in printed
    assert "--limit 2" in printed
    assert "partial-output" in printed
    assert "hangs" in printed


def _until_closed(reader: int) -> bytes:
    seen = b""
    while select.select([reader], [], [], 10)[0]:
        chunk = os.read(reader, 64)
        if not chunk:
            return seen
        seen += chunk
    pytest.fail(f"a child still holds the pipe after {seen!r}")


@pytest.mark.parametrize("own_session", [False, True])
def test_a_child_started_by_a_hung_binary_is_gone_afterwards(tmp_path: Path, monkeypatch, own_session: bool) -> None:
    monkeypatch.setattr(cargo_test_parallel, "CLEANUP", 0.0)
    fifo = tmp_path / "child"
    os.mkfifo(fifo)
    child = f"import os, time; {own_session} and os.setsid(); os.write(1, b'up'); time.sleep(60)"
    binary = _standin(tmp_path, f"{sys.executable} -c {shlex.quote(child)} > {shlex.quote(str(fifo))} &\nwait")
    # Only the child holds the write end, so the pipe ends when the child does.
    reader = os.open(fifo, os.O_RDONLY | os.O_NONBLOCK)
    try:
        assert _main_standin(monkeypatch, tmp_path, binary, "--limit", "3") == 1
        assert _until_closed(reader) == b"up"
    finally:
        os.close(reader)


def test_a_child_that_cleans_up_after_the_binary_may_finish(tmp_path: Path, monkeypatch) -> None:
    fifo = tmp_path / "child"
    os.mkfifo(fifo)
    child = "import os, sys, time; os.setsid(); os.write(1, b'up'); sys.stdin.read(); time.sleep(0.5); os.write(1, b' cleaned')"
    binary = _standin(tmp_path, f"sleep 60 | {sys.executable} -c {shlex.quote(child)} > {shlex.quote(str(fifo))}")
    reader = os.open(fifo, os.O_RDONLY | os.O_NONBLOCK)
    try:
        assert _main_standin(monkeypatch, tmp_path, binary, "--limit", "3") == 1
        assert _until_closed(reader) == b"up cleaned"
    finally:
        os.close(reader)


def test_the_unfinished_tests_are_named_whether_libtest_runs_one_or_several_at_a_time() -> None:
    output = (b"running 4 tests\ntest quick ... ok\ntest slow has been running for over 60 seconds\n"
              b"test stuck has been running for over 60 seconds\ntest slow ... ok\ntest alone ... ")
    assert cargo_test_parallel.unfinished(output) == ["alone", "stuck"]


def test_a_binary_within_the_limit_passes_as_before(tmp_path: Path, monkeypatch) -> None:
    binary = _standin(
        tmp_path,
        "printf 'test alpha ... ok\\n\\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\\n'",
    )
    assert _main_standin(monkeypatch, tmp_path, binary, "--limit", "5") == 0


def test_a_hung_binary_whose_child_holds_the_pipe_does_not_block_the_script(tmp_path: Path, monkeypatch, capsys) -> None:
    binary = _standin(tmp_path, "printf 'partial-output\\n'\nsleep 60 &\nwait")
    code = _main_standin(monkeypatch, tmp_path, binary, "--limit", "2")
    printed = capsys.readouterr().out
    assert code == 1
    assert "pkg fake" in printed
    assert "partial-output" in printed
