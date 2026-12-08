"""The core's own turn loop was deleted for the engine (#106). None of it comes back."""

from __future__ import annotations

import re
from pathlib import Path

import pytest

_REPO = Path(__file__).resolve().parents[2]
_SRC = _REPO / "crates" / "lina-core" / "src"

# Module paths under src/, without ".rs": each is refused as a file and as a folder.
_MODULES = (
    "turn",
    "round",
    "steer",
    "compress",
    "serve/questions",
    "tools/checklist",
    "tools/checkpoint",
    "tools/fuzzy",
    "tools/guard",
    "tools/patch",
    "tools/probe",
    "tools/read_file",
    "tools/search_files",
    "tools/skill_view",
    "tools/skills_list",
    "tools/terminal",
    "tools/v4a",
    "tools/write_file",
)


def test_the_guard_reads_the_core_sources():
    assert _SRC.is_dir()
    assert (_SRC / "lib.rs").is_file()


@pytest.mark.parametrize("module", _MODULES)
def test_a_deleted_module_has_no_file(module):
    assert not (_SRC / f"{module}.rs").exists()
    assert not (_SRC / module).exists()


@pytest.mark.parametrize("module", _MODULES)
def test_a_deleted_module_is_not_declared(module):
    parent, _, name = module.rpartition("/")
    declaring = _SRC / (f"{parent}.rs" if parent else "lib.rs")
    # Comment lines dropped; an attribute on the same line or the line before does not hide a declaration.
    code = re.sub(r"(?m)^\s*//.*$", "", declaring.read_text())
    assert re.search(rf"\bmod\s+{name}\b", code) is None


def test_the_turn_host_crate_is_gone():
    assert not (_REPO / "crates" / "lina-turn-host" / "Cargo.toml").exists()
