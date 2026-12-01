#!/usr/bin/env -S bash -c 'exec "$BASH" "$(dirname "$0")/run-in-hermes-env" python3 "$0" "$@"'
"""Render what the Rust ``lina`` entry shares with Python.

* ``docs/api/cli-entry-record.schema.json``: the JSON Schema of the ``lina --print-entry`` record
  (``hermes_cli.cli_entry_record.EntryRecord``).
* ``crates/lina-cli/src/top_level_flags.json``: the entry's copy of the top-level flags, read from
  the real parser. The entry needs it to find the first positional token before Python starts.

``--check`` writes nothing and exits 1 when a file is stale.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from hermes_cli._parser import build_top_level_parser, top_level_value_flag_sets
from hermes_cli.cli_entry_record import EntryRecord

RECORD_SCHEMA_OUT = ROOT / "docs" / "api" / "cli-entry-record.schema.json"
TOP_LEVEL_FLAGS_OUT = ROOT / "crates" / "lina-cli" / "src" / "top_level_flags.json"


def render_record_schema() -> str:
    schema = {
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$comment": "Generated from hermes_cli/cli_entry_record.py by scripts/gen_cli_entry_contracts.py.",
        **EntryRecord.model_json_schema(),
    }
    return json.dumps(schema, indent=2, sort_keys=True) + "\n"


def render_top_level_flags() -> str:
    required, optional = top_level_value_flag_sets()
    parser = build_top_level_parser()[0]
    switches = {flag for action in parser._actions if action.nargs == 0 for flag in action.option_strings}
    data = {"required": sorted(required), "optional": sorted(optional), "switches": sorted(switches)}
    return json.dumps(data, indent=2, sort_keys=True) + "\n"


def render_all() -> dict[Path, str]:
    return {RECORD_SCHEMA_OUT: render_record_schema(), TOP_LEVEL_FLAGS_OUT: render_top_level_flags()}


def main(argv: list[str] | None = None) -> int:
    check = "--check" in (argv if argv is not None else sys.argv[1:])
    stale = []
    for path, text in render_all().items():
        if path.exists() and path.read_text(encoding="utf-8-sig") == text:
            continue
        if check:
            stale.append(path)
        else:
            path.write_text(text, encoding="utf-8")
            print(f"wrote {path.relative_to(ROOT)}")
    for path in stale:
        print(f"stale: {path.relative_to(ROOT)} — run scripts/gen_cli_entry_contracts.py", file=sys.stderr)
    return 1 if stale else 0


if __name__ == "__main__":
    raise SystemExit(main())
