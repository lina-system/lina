"""The core's own turn loop was deleted for the engine (#106). None of it comes back."""

from __future__ import annotations

import re
from pathlib import Path

import pytest

_REPO = Path(__file__).resolve().parents[2]
_SRC = _REPO / "crates" / "lina-core" / "src"

# Module paths under src/, without ".rs": each is also refused as a folder.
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


@pytest.mark.parametrize("module", _MODULES)
def test_a_deleted_module_has_no_file(module):
    assert not (_SRC / f"{module}.rs").exists()
    assert not (_SRC / module / "mod.rs").exists()


@pytest.mark.parametrize("module", _MODULES)
def test_a_deleted_module_is_not_declared(module):
    parent, _, name = module.rpartition("/")
    declaring = _SRC / (f"{parent}.rs" if parent else "lib.rs")
    declared = re.search(rf"^\s*(pub(\([a-z]+\))?\s+)?mod\s+{name}\s*[;{{]", declaring.read_text(), re.MULTILINE)
    assert declared is None


def test_the_turn_host_crate_is_gone():
    assert not (_REPO / "crates" / "lina-turn-host" / "Cargo.toml").exists()
