"""Tests for scripts/ci/check_module_graph.py."""

from __future__ import annotations

import json
import shutil
import subprocess
import tomllib
from pathlib import Path

import pytest

from scripts.ci import check_module_graph as mod

ROOT = Path(__file__).resolve().parents[2]

LIBRARIES = ("contract", "psyche-bridge", "identity", "talk", "goals", "channels", "capture", "permissions", "vault", "api", "mail")
BINARIES = ("core", "node", "telegram")


def _make_valid_repo(tmp: Path) -> dict:
    graph = json.loads((ROOT / mod.GRAPH_PATH).read_text(encoding="utf-8"))
    for entry in graph["modules"].values():
        if entry["path"] is not None:
            (tmp / entry["path"]).mkdir(parents=True, exist_ok=True)
    for folder, names in (("crates", LIBRARIES), ("apps", BINARIES)):
        for name in names:
            package = tmp / folder / f"lina-{name}"
            (package / "src").mkdir(parents=True)
            (package / "src" / ("main.rs" if folder == "apps" else "lib.rs")).touch()
            (package / "Cargo.toml").write_text(
                f'[package]\nname = "lina-{name}"\nversion = "0.1.0"\nworkspace = "../../crates"\n'
            )
    (tmp / "crates/Cargo.toml").write_text(
        '[workspace]\nmembers = ["lina-*", "../apps/lina-*"]\n'
        '[workspace.dependencies]\nwork = { package = "lina-goals", path = "lina-goals" }\n'
    )
    (tmp / mod.GRAPH_PATH).write_text(json.dumps(graph, indent=2), encoding="utf-8")
    return graph


def test_real_repository_checkout_passes() -> None:
    assert mod.check_repo(ROOT) == []


def test_service_builds_share_the_product_version_and_link_only_the_local_contract() -> None:
    metadata = subprocess.check_output(
        ["cargo", "metadata", "--no-deps", "--format-version=1", "--manifest-path", "crates/Cargo.toml"],
        cwd=ROOT,
    )
    packages = {p["name"]: p for p in json.loads(metadata)["packages"]}
    version = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]
    assert {p["version"] for p in packages.values()} == {version}
    for name in ("lina-node", "lina-telegram"):
        dependency, = [d for d in packages[name]["dependencies"] if "path" in d]
        assert dependency["kind"] is None and not dependency["optional"]
        assert dependency["path"] == str(ROOT / "crates/lina-contract")


def test_missing_local_directories_fail(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    required = ("agents", "apps", "core", "services")
    for name in required:
        shutil.rmtree(tmp_path / name)
    errors = mod.check_repo(tmp_path)
    for name in required:
        assert f"{mod.GRAPH_PATH}: module '{name}' path '{name}' does not exist" in errors


def test_local_module_cannot_be_made_external(tmp_path: Path) -> None:
    graph = _make_valid_repo(tmp_path)
    graph["modules"]["core"].update(path=None, external=True)
    (tmp_path / "core").rmdir()
    (tmp_path / mod.GRAPH_PATH).write_text(json.dumps(graph), encoding="utf-8")
    assert any("module 'core'" in error for error in mod.check_repo(tmp_path))


@pytest.mark.parametrize("module", ["storage", "agent-runtime", "cognition-engine", "toolbox", "world-engine"])
def test_forbidden_edges_to_absent_external_modules_fail(tmp_path: Path, module: str) -> None:
    _make_valid_repo(tmp_path)
    assert mod.check_repo(tmp_path) == []
    (tmp_path / "apps/native").mkdir()
    (tmp_path / "apps/native/Cargo.toml").write_text(
        f'[dependencies]\nfoo = {{ path = "../../{module}" }}\n', encoding="utf-8"
    )
    (tmp_path / "apps/scripts").mkdir()
    (tmp_path / "apps/scripts/bad.ts").write_text(
        f'import "../../{module}/lina";\n', encoding="utf-8"
    )
    errors = mod.check_repo(tmp_path)
    assert any(
        "apps/native/Cargo.toml" in err and f"apps -> {module}" in err for err in errors
    ), errors
    assert any(
        "apps/scripts/bad.ts" in err and f"apps -> {module}" in err for err in errors
    ), errors


def test_seeded_cycle_fails_and_names_cycle(tmp_path: Path) -> None:
    graph = _make_valid_repo(tmp_path)
    graph["modules"]["contracts"]["allowed_dependencies"] = ["core"]
    (tmp_path / mod.GRAPH_PATH).write_text(json.dumps(graph, indent=2), encoding="utf-8")
    errors = mod.check_repo(tmp_path)
    assert any("cycle detected:" in err and "contracts" in err and "core" in err for err in errors), errors


def test_forbidden_edges_fail_invariants(tmp_path: Path) -> None:
    graph = _make_valid_repo(tmp_path)
    graph["modules"]["agent-runtime"]["allowed_dependencies"] = ["contracts", "core"]
    graph["modules"]["cognition-engine"]["allowed_dependencies"] = ["contracts", "world-engine"]
    (tmp_path / mod.GRAPH_PATH).write_text(json.dumps(graph, indent=2), encoding="utf-8")
    errors = mod.check_repo(tmp_path)
    assert any("agent-runtime may depend only on contracts" in err for err in errors), errors
    assert any("'cognition-engine' may not depend on sibling(s) world-engine" in err for err in errors), errors


def test_undeclared_cross_module_cargo_and_import_edges_fail(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    (tmp_path / "agent-runtime").mkdir(exist_ok=True)
    (tmp_path / "agent-runtime" / "Cargo.toml").write_text(
        '[package]\nname = "rt"\nversion = "0.0.1"\n\n'
        '[dependencies]\nfoo = { path = "../core" }\n',
        encoding="utf-8",
    )
    (tmp_path / "agent-runtime" / "lina").mkdir(parents=True, exist_ok=True)
    (tmp_path / "agent-runtime" / "lina" / "bad.ts").write_text(
        'import { x } from "../../apps/client/src/words";\n',
        encoding="utf-8",
    )
    errors = mod.check_repo(tmp_path)
    assert any("agent-runtime/Cargo.toml" in err and "agent-runtime -> core" in err for err in errors), errors
    assert any("agent-runtime/lina/bad.ts" in err and "agent-runtime -> apps" in err for err in errors), errors


def test_service_contract_and_api_sdk_edges_are_allowed(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    for service in ("node", "telegram"):
        with (tmp_path / f"apps/lina-{service}/Cargo.toml").open("a") as manifest:
            manifest.write('[dependencies]\nlina-contract = { path = "../../crates/lina-contract" }\n')
    with (tmp_path / "crates/lina-api/Cargo.toml").open("a") as manifest:
        manifest.write('[dependencies]\nwork.workspace = true\n')
    assert mod.check_repo(tmp_path) == []


@pytest.mark.parametrize(("folder", "owner", "section", "dependency", "target"), [
    ("apps", "node", "dependencies", 'lina-goals = { path = "../../crates/lina-goals" }', "goals"),
    ("apps", "node", "build-dependencies", 'server = { package = "lina-core", path = "../lina-core" }', "core"),
    ("apps", "telegram", "dev-dependencies", 'lina-vault = { path = "../../crates/lina-vault" }', "vault"),
    ("crates", "talk", "target.'cfg(windows)'.dependencies", "work.workspace = true", "goals"),
    ("crates", "talk", "dependencies", 'lina-vault = { path = "../lina-vault", optional = true }', "vault"),
    ("crates", "contract", "dependencies", 'lina-talk = { path = "../lina-talk" }', "talk"),
    ("crates", "api", "dependencies", 'lina-psyche-bridge = { path = "../lina-psyche-bridge" }', "psyche-bridge"),
    ("crates", "psyche-bridge", "dependencies", 'lina-api = { path = "../lina-api" }', "api"),
    ("crates", "psyche-bridge", "build-dependencies", 'lina-api = { path = "../lina-api" }', "api"),
    ("crates", "psyche-bridge", "target.'cfg(unix)'.dependencies", 'server = { package = "lina-api", path = "../lina-api" }', "api"),
])
def test_forbidden_workspace_edges(tmp_path: Path, folder, owner, section, dependency, target) -> None:
    _make_valid_repo(tmp_path)
    path = f"{folder}/lina-{owner}/Cargo.toml"
    with (tmp_path / path).open("a") as manifest:
        manifest.write(f"[{section}]\n{dependency}\n")
    errors = mod.check_repo(tmp_path)
    assert any(path in e and f"lina-{owner} -> lina-{target}" in e for e in errors), errors


def test_only_the_tests_of_the_bridge_may_use_the_api(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    with (tmp_path / "crates/lina-psyche-bridge/Cargo.toml").open("a") as manifest:
        manifest.write('[dev-dependencies]\nlina-api = { path = "../lina-api" }\n')
    assert mod.check_repo(tmp_path) == []


@pytest.mark.parametrize("rules", [
    None,
    {"crates/lina-ghost": ["lina-api"]},
    {"crates/lina-psyche-bridge": "lina-api"},
    {"crates/lina-psyche-bridge": ["lina-ghost"]},
    {"crates/lina-psyche-bridge": ["lina-contract"]},
])
def test_invalid_test_only_rules_fail(tmp_path: Path, rules) -> None:
    graph = _make_valid_repo(tmp_path)
    graph["rust_dev_crates"] = rules
    (tmp_path / mod.GRAPH_PATH).write_text(json.dumps(graph), encoding="utf-8")
    assert any("rust_dev_crates" in error for error in mod.check_repo(tmp_path))


def test_telegram_may_use_its_declared_external_packages(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    with (tmp_path / "apps/lina-telegram/Cargo.toml").open("a") as manifest:
        manifest.write(
            '[dependencies]\nlina-contract = { path = "../../crates/lina-contract" }\n'
            'tls = { package = "rustls", version = "0.23" }\n'
            '[target.\'cfg(unix)\'.dependencies]\nwebpki-roots = "1"\n'
        )
    assert mod.check_repo(tmp_path) == []


@pytest.mark.parametrize(("member", "section", "dependency", "target"), [
    ("apps/lina-node", "dependencies", 'rustls = "0.23"', "rustls"),
    ("apps/lina-node", "dev-dependencies", 'lina-contract = { package = "serde", version = "1" }', "serde"),
    ("apps/lina-telegram", "dependencies", 'serde = "1"', "serde"),
    ("apps/lina-telegram", "dependencies", 'rustls = { package = "openssl", version = "0.10" }', "openssl"),
    ("apps/lina-telegram", "dependencies", 'rustls = { path = "../../vendor/rustls" }', "rustls"),
    ("apps/lina-core", "build-dependencies", 'rustls = "0.23"', "rustls"),
    ("crates/lina-api", "dependencies", 'psys-types = "0.0.1-alpha.1"', "psys-types"),
    ("crates/lina-psyche-bridge", "dependencies", 'psys = "0.0.1-alpha.1"', "psys"),
    ("crates/lina-talk", "target.'cfg(windows)'.dependencies", 'serde = { version = "1", optional = true }', "serde"),
])
def test_undeclared_external_packages_fail(tmp_path: Path, member, section, dependency, target) -> None:
    _make_valid_repo(tmp_path)
    vendored = tmp_path / "vendor/rustls"
    (vendored / "src").mkdir(parents=True)
    (vendored / "src/lib.rs").touch()
    (vendored / "Cargo.toml").write_text('[package]\nname = "rustls"\nversion = "0.23.0"\n[workspace]\n')
    with (tmp_path / member / "Cargo.toml").open("a") as manifest:
        manifest.write(f"[{section}]\n{dependency}\n")
    errors = mod.check_repo(tmp_path)
    assert any(f"{member}/Cargo.toml" in e and f"{Path(member).name} -> {target}" in e for e in errors), errors


@pytest.mark.parametrize("rules", [
    None,
    [],
    {},
    {"apps/lina-node": ["rustls"]},
    {"apps/lina-node": [], "apps/lina-ghost": []},
    {"apps/lina-node": [], "lina-telegram": ["rustls"]},
    {"apps/lina-node": [], "apps/lina-telegram": "rustls"},
    {"apps/lina-node": [], "apps/lina-telegram": [1]},
    {"apps/lina-node": [], "apps/lina-telegram": ["lina-goals"]},
])
def test_invalid_external_package_rules_fail(tmp_path: Path, rules) -> None:
    graph = _make_valid_repo(tmp_path)
    graph["rust_external"] = rules
    (tmp_path / mod.GRAPH_PATH).write_text(json.dumps(graph), encoding="utf-8")
    errors = mod.check_repo(tmp_path)
    assert any("rust_external" in error for error in errors), errors
