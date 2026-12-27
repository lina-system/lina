"""Tests for scripts/ci/check_module_graph.py."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from scripts.ci import check_module_graph as mod

ROOT = Path(__file__).resolve().parents[2]


def _make_valid_repo(tmp: Path) -> dict:
    graph = json.loads((ROOT / mod.GRAPH_PATH).read_text(encoding="utf-8"))
    for entry in graph["modules"].values():
        if entry["path"] is not None:
            (tmp / entry["path"]).mkdir(parents=True, exist_ok=True)
    (tmp / mod.GRAPH_PATH).write_text(json.dumps(graph, indent=2), encoding="utf-8")
    return graph


def test_real_repository_checkout_passes() -> None:
    assert mod.check_repo(ROOT) == []


def test_missing_local_directories_fail(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    required = ("agents", "apps", "core", "services")
    for name in required:
        (tmp_path / name).rmdir()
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
