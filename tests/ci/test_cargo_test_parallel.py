"""The parallel Rust test run takes its binaries from cargo's own build messages
(scripts/ci/cargo_test_parallel.py)."""

from __future__ import annotations

import json

from scripts.ci.cargo_test_parallel import binaries, finished, ignored, schedule


def _artifact(name: str, *, test: bool, executable: str | None, package: str = "lina-core") -> str:
    return json.dumps({"reason": "compiler-artifact", "manifest_path": f"/repo/crates/{package}/Cargo.toml",
                       "target": {"name": name}, "profile": {"test": test}, "executable": executable})


def test_every_test_binary_cargo_built_runs_once_from_its_package_folder():
    messages = [
        _artifact("serde", test=False, executable=None),
        _artifact("lina-core", test=False, executable="/repo/target/debug/lina-core"),
        _artifact("lina_core", test=True, executable="/repo/target/debug/deps/lina_core-1"),
        _artifact("store", test=True, executable="/repo/target/debug/deps/store-2"),
        _artifact("entry", test=True, executable="/repo/target/debug/deps/entry-3", package="lina-mock-magpie"),
        json.dumps({"reason": "build-finished", "success": True}),
    ]
    assert binaries(messages) == [
        ("lina-core lina_core", "/repo/target/debug/deps/lina_core-1", "/repo/crates/lina-core"),
        ("lina-core store", "/repo/target/debug/deps/store-2", "/repo/crates/lina-core"),
        ("lina-mock-magpie entry", "/repo/target/debug/deps/entry-3", "/repo/crates/lina-mock-magpie"),
    ]


LISTING = "the_listing_of_2000_files_and_200_commits_takes_at_most_half_again_the_bare_tree"


def test_the_listing_timing_test_runs_alone_after_the_other_binaries():
    forge = ("lina-core forge", "/repo/target/debug/deps/forge-1", "/repo/crates/lina-core")
    store = ("lina-core store", "/repo/target/debug/deps/store-2", "/repo/crates/lina-core")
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


def test_a_build_without_the_forge_binary_runs_nothing_after_the_batch():
    entry = ("lina-mock-magpie entry", "/repo/target/debug/deps/entry-3", "/repo/crates/lina-mock-magpie")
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
