"""The parallel Rust test run leaves no test target out (scripts/ci/cargo_test_parallel.py)."""

from __future__ import annotations

from scripts.ci.cargo_test_parallel import units


def _target(name: str, kind: str, *, test: bool = True, doctest: bool = False) -> dict:
    return {"name": name, "kind": [kind], "test": test, "doctest": doctest}


_METADATA = {"packages": [
    {"name": "core", "targets": [
        _target("core", "lib", doctest=True), _target("core", "bin"), _target("runner", "bin"),
        _target("build-script-build", "custom-build", test=False),
        _target("store", "test"), _target("talk", "test")]},
    {"name": "reader", "targets": [_target("reader", "bin")]},
    {"name": "host", "targets": [_target("host", "bin", test=False), _target("host", "test")]},
]}


def test_every_test_target_of_the_workspace_runs_exactly_once():
    assert units(_METADATA, None) == [
        ["--package", "core", "--lib", "--bins"],
        ["--package", "core", "--test", "store"],
        ["--package", "core", "--test", "talk"],
        ["--package", "core", "--doc"],
        ["--package", "reader", "--bins"],
        ["--package", "host", "--test", "host"],
    ]


def test_a_package_selection_runs_that_package_alone():
    assert units(_METADATA, ["reader"]) == [["--package", "reader", "--bins"]]
