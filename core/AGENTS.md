# LINA core

`core/` is the central server, `lina-core`. The [README](README.md) says what it owns, and the [core docs](../docs/core/README.md) have one page per domain. Read the page of the domain you change.

## Before you edit

- **One owner per record.** Only the owning domain reads or writes its schema, so ask that domain's code instead of querying its tables. `scripts/ci/check_domain_boundaries.py` holds this. Its allowlist is known debt: do not add a crossing to it to pass.
- **Agent scope.** Queries for one agent run inside `Store::scoped`. Goal and dispatch queries across agents run inside `Store::shared`, where row security hides private rows. An empty result can be this rule at work and not a bug.
- **Model calls are one question and one answer.** The core calls a chat model only through `core/src/platform/models/model/`, without tools or a loop. Work that needs either runs on the agent runtime. `scripts/ci/check_core_calls.py` holds this.
- **Pure memory logic** (ranking, recall budgets, relation rules) belongs in `cognition-engine/`. The core keeps the database side.
- **Prompts** are files under `agents/prompts/`, compiled into the binary.

## Changes that need a skill

| Change | Skill |
| --- | --- |
| A route, an event or a field the app or a node reads | `.agents/skills/api-contract/SKILL.md` |
| A table, a column or a stored function | `.agents/skills/store-migration/SKILL.md` |

## Checks

Run the commands under [Verification](README.md#verification), then the test file of the domain:

```sh
cargo test --locked --package lina-core --test <file in core/tests without .rs>
```

Tests that use the database start the [pinned Postgres image](../docs/development/ci.md#the-tests-postgres-image).
