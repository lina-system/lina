"""The ``lina --print-entry`` record is one contract on both sides of the entry (lina#1156).

The Rust entry prints exactly the lines of ``crates/lina-cli/tests/fixtures/entry_records.jsonl``
(a Rust unit test pins that); here every line must be a record the Python model accepts, and the
fixture must name every cause the model knows. The generated schema and the entry's copy of the
top-level flags must match what ``scripts/gen_cli_entry_contracts.py`` renders now.
"""

import json
from pathlib import Path
from typing import get_args

import pytest
from pydantic import ValidationError

from hermes_cli.cli_entry_record import Cause, EntryRecord
from scripts.gen_cli_entry_contracts import render_all

ROOT = Path(__file__).resolve().parents[2]
FIXTURE = ROOT / "crates" / "lina-cli" / "tests" / "fixtures" / "entry_records.jsonl"


def _fixture_records() -> list[dict]:
    return [json.loads(line) for line in FIXTURE.read_bytes().splitlines()]


def test_every_fixture_line_is_a_record():
    for line in FIXTURE.read_bytes().splitlines():
        record = EntryRecord.model_validate_json(line)
        assert json.loads(record.model_dump_json()) == json.loads(line)


def test_fixture_names_exactly_the_model_causes():
    assert {record["cause"] for record in _fixture_records()} == set(get_args(Cause))


@pytest.mark.parametrize("change", [
    pytest.param({"exit_code": 0}, id="extra-field"),
    pytest.param({"entry": "python"}, id="entry-not-rust"),
    pytest.param({"impl": "auto"}, id="unknown-impl"),
    pytest.param({"home": 1}, id="home-not-a-path"),
])
def test_records_outside_the_contract_are_rejected(change):
    with pytest.raises(ValidationError):
        EntryRecord.model_validate({**_fixture_records()[0], **change})


def test_generated_files_are_current():
    stale = [str(path.relative_to(ROOT)) for path, text in render_all().items()
             if not path.is_file() or path.read_bytes() != text.encode("utf-8")]
    assert not stale, f"stale: {stale}; run scripts/gen_cli_entry_contracts.py"
