#!/usr/bin/env -S bash -c 'exec "$BASH" "$(dirname "$0")/run-in-hermes-env" python3 "$0" "$@"'
"""Render the compute-host frames of ``tui_gateway/contracts`` into JSON Schema."""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

from pydantic import TypeAdapter
from pydantic.json_schema import GenerateJsonSchema

ROOT = Path(__file__).resolve().parent.parent
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tui_gateway.contracts.compute_host import ComputeHostFrame

COMPUTE_HOST_OUT = ROOT / "docs" / "api" / "compute-host-frames.schema.json"


class _Schema(GenerateJsonSchema):
    """Stable ``$defs`` naming: the model's class name (no module qualifiers)."""

    def normalize_name(self, name: str) -> str:
        return re.sub(r"[^A-Za-z0-9_]", "_", name)


def render_compute_host() -> str:
    """Render the JSON Schema for a single frame in either direction."""
    schema = {
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Hermes compute-host frames",
        "$comment": "Generated from tui_gateway/contracts by scripts/gen_gateway_contracts.py.",
        **TypeAdapter(ComputeHostFrame).json_schema(schema_generator=_Schema),
    }
    return json.dumps(schema, indent=2, sort_keys=True) + "\n"


def main(argv: list[str] | None = None) -> int:
    args = argv if argv is not None else sys.argv[1:]
    text = render_compute_host()
    current = COMPUTE_HOST_OUT.read_text(encoding="utf-8-sig") if COMPUTE_HOST_OUT.exists() else None
    if current == text:
        return 0
    if "--check" in args:
        print(f"stale: {COMPUTE_HOST_OUT.relative_to(ROOT)} — run scripts/gen_gateway_contracts.py", file=sys.stderr)
        return 1
    COMPUTE_HOST_OUT.write_text(text, encoding="utf-8")
    print(f"wrote {COMPUTE_HOST_OUT.relative_to(ROOT)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
