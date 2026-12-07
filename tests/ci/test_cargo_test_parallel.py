"""The parallel Rust test run takes its binaries from cargo's own build messages
(scripts/ci/cargo_test_parallel.py)."""

from __future__ import annotations

import json

from scripts.ci.cargo_test_parallel import binaries


def _artifact(name: str, *, test: bool, executable: str | None, package: str = "lina-core") -> str:
    return json.dumps({"reason": "compiler-artifact", "manifest_path": f"/repo/crates/{package}/Cargo.toml",
                       "target": {"name": name}, "profile": {"test": test}, "executable": executable})


def test_every_test_binary_cargo_built_runs_once_from_its_package_folder():
    messages = [
        _artifact("serde", test=False, executable=None),
        _artifact("lina-core", test=False, executable="/repo/target/debug/lina-core"),
        _artifact("lina_core", test=True, executable="/repo/target/debug/deps/lina_core-1"),
        _artifact("store", test=True, executable="/repo/target/debug/deps/store-2"),
        _artifact("entry", test=True, executable="/repo/target/debug/deps/entry-3", package="lina-cli"),
        json.dumps({"reason": "build-finished", "success": True}),
    ]
    assert binaries(messages) == [
        ("lina-core lina_core", "/repo/target/debug/deps/lina_core-1", "/repo/crates/lina-core"),
        ("lina-core store", "/repo/target/debug/deps/store-2", "/repo/crates/lina-core"),
        ("lina-cli entry", "/repo/target/debug/deps/entry-3", "/repo/crates/lina-cli"),
    ]
