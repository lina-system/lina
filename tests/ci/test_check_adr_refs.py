"""scripts/ci/check_adr_refs.py: a record is named with its owner and exists, and other four-digit numbers pass."""

from __future__ import annotations

import json
import subprocess
from pathlib import Path

import pytest

from scripts.ci import check_adr_refs as mod

INDEX = """# Design decision records

| [LINA 0001](0001-a.md) | A |

## Earlier numbers

| [0038](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0038-x.md) | X | [LINA 0001](0001-a.md) |

## Adding a record

Use the next number.
"""


def _errors(tmp_path: Path, files: dict[str, str]) -> list[str]:
    repo = {"docs/decisions/README.md": INDEX, "docs/decisions/0001-a.md": "# 0001. A\n", **files}
    for path, text in repo.items():
        (tmp_path / path).parent.mkdir(parents=True, exist_ok=True)
        (tmp_path / path).write_text(text, encoding="utf-8")
    subprocess.run(["git", "init", "-q", str(tmp_path)], check=True)
    return mod.check_repo(tmp_path)


@pytest.mark.parametrize("text", [
    "As 0001 says.", "See ADR 0038.", "Decision [0001](decisions/0001-a.md).", "Model is replaced (0021).",
    "Follow `0001`.", "리나의 결정 0035에 따라", "From 0003-0009.", "Both 0003/0004.", "LINA 0001 and 0002.",
])
def test_a_bare_number_in_a_document_fails(tmp_path, text):
    found = _errors(tmp_path, {"docs/a.md": text + "\n"})
    assert found
    assert all(error.startswith("docs/a.md:1: 00") and "whose record" in error for error in found)


@pytest.mark.parametrize("text", [
    "[gone](decisions/0099-x.md)", "`docs/decisions/0099-x.md`", "As LINA 0099 says.", "LINA 0099를 따른다.",
])
def test_a_record_that_does_not_exist_fails(tmp_path, text):
    [error] = _errors(tmp_path, {"docs/a.md": text + "\n"})
    assert "does not exist" in error


@pytest.mark.parametrize("text", [
    "As LINA 0001 says, and Psyche 0013 too.", "[LINA 0001](decisions/0001-a.md)", "리나는 LINA 0001을 따른다.",
    "[Psyche 0013](https://github.com/thisisjun786/psyche/blob/main/docs/decisions/0013-x.md)",
    "Mode 0o022 costs 0.0015 at v1:0001.", "Applied by migration 0006.", "Migrations `0002` and `0015` grant it.",
    "The colour #0002 and the id 6f1d-0015-ab.", "On 2026-12-30 at 00:15, 1,0015 rows.", "Run `chmod 0022 file`.",
    "```text\n0015 rows\n```",
])
def test_ordinary_text_in_a_document_passes(tmp_path, text):
    assert _errors(tmp_path, {"docs/a.md": text + "\n"}) == []


@pytest.mark.parametrize(("line", "fails"), [
    ("//! Psyche replaces this (decision 0038).", True),
    ("// see ADR 0001", True),
    ("// record 0015 covers it", True),
    ("// LINA 0099", True),
    ("// docs/decisions/0099-x.md", True),
    ("//! Psyche replaces this (LINA 0001, Psyche 0004).", False),
    ("let mask = 0o022; let price = 0.0015; let base = \"v1:0001\"; let n = 0038;", False),
    ("// a node's umask (0002 under a user service)", False),
    ("// the record of migration 0006", False),
])
def test_code_is_read_only_where_it_names_a_record(tmp_path, line, fails):
    assert bool(_errors(tmp_path, {"src/a.rs": line + "\n"})) is fails


def _map(adrs: list[str], line: str) -> dict[str, str]:
    return {".design-map/map.json": json.dumps({"items": [{"id": "core/a", "adrs": adrs, "current_gap": line}]})}


def test_the_design_map_is_read(tmp_path):
    assert _errors(tmp_path, _map(["0001"], "LINA 0001을 따른다.")) == []
    bare, missing = _errors(tmp_path, _map(["0001", "0038"], "바꾼다. (0034)"))
    assert "core/a" in bare and "0034" in bare
    assert "core/a names record 0038" in missing


def test_earlier_numbers_stay_in_their_section(tmp_path):
    assert _errors(tmp_path, {"CHANGELOG.md": "0038\n", "docs/releases/v0.md": "ADR 0038\n"}) == []
    outside = INDEX.replace("Use the next number.", "Use 0009.")
    [error] = _errors(tmp_path, {"docs/decisions/README.md": outside})
    assert "0009" in error


def test_two_records_cannot_share_a_number(tmp_path):
    [error] = _errors(tmp_path, {"docs/decisions/0001-b.md": "# LINA 0001. B\n"})
    assert "taken" in error
