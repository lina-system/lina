"""The decision record of the Rust ``lina`` entry: one JSON line from ``lina --print-entry [argv...]``.

The entry decides once per invocation whether a command runs native or is handed to the Python
entry, and this record says what it would decide for *argv* without running the command. Publication,
the entry differential and the build identity check read it, so it is a contract:
``scripts/gen_cli_entry_contracts.py`` renders its schema to ``docs/api/cli-entry-record.schema.json``,
and ``crates/lina-cli/tests/fixtures/entry_records.jsonl`` is the fixture the Rust and the Python tests
both read.
"""

from __future__ import annotations

from typing import Literal

from pydantic import BaseModel, ConfigDict, Field

Cause = Literal[
    "launcher_switch",
    "env",
    "default",
    "selector",
    "unported",
    "gate",
    "install_busy",
    "build_mismatch",
    "home_undecided",
    "config_unreadable",
]


class EntryRecord(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True, strict=True)

    entry: Literal["rust"]
    build_sha: str = Field(description='The commit the entry was built from, or "unknown".')
    target: str = Field(description='The install target, for example "linux-x64".')
    impl: Literal["python", "rust"] = Field(description="Which side runs this argv.")
    family: str | None = Field(description="The command family that owns this argv, if any.")
    cause: Cause = Field(description="Why the decision ended where it did.")
    home: str | None = Field(
        description="The home the command runs in, or null when the entry cannot tell. "
        "A path that is not UTF-8 is written lossily.",
    )
    python_entry: str = Field(
        description="The handoff target: the file named hermes beside the entry. "
        "A path that is not UTF-8 is written lossily.",
    )
