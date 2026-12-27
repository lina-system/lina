# LINA core

`core/` is the central server, `lina-core`. The [README](README.md) says what it owns. Read the relevant [LINA domain docs](../docs/core/) and the `AGENTS.md` of the folder you edit when it has one. The [original core index](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/README.md) is in Psyche.

## Structure

| Folder | Holds |
| --- | --- |
| `src/<domain>/` | Each domain owns its schema. |
| `src/application/` | Work across domains: sessions and prompts, intake, evaluation, upkeep |
| [`src/adapters/`](src/adapters/AGENTS.md) | HTTP routes, the agent's tools, web push |
| [`src/platform/`](src/platform/AGENTS.md) | Scheduler, nodes, settings, notifications, events and views |
| `src/forge/` | Git repositories for run files, the Desk and code runs |
| `src/cli/` | Subcommands of the binary, declared in `src/main.rs` |
| `tests/` | Integration tests and their harness |
| `benches/` | Opt-in timings ([bench.md](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/bench.md)). No test run builds them. |

## Where to look

| Task | Path |
| --- | --- |
| Find what a short path such as `crate::model` means | The re-exports in `src/lib.rs` |
| Recover shared engine and storage code | [Psyche source snapshot](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300) |
| Change what is compiled in (migrations, workflow parts, scenarios) | `core/build.rs` |
| See which domain may use which | `ARROWS` in `scripts/ci/check_domain_boundaries.py` |

## Before you edit

- **One owner per record.** Only the owning domain reads or writes its schema, so ask that domain's code instead of querying its tables. `scripts/ci/check_domain_boundaries.py` holds this. Its allowlist is known debt: do not add a crossing to it to pass.
- **Agent scope.** Queries for one agent run inside `Store::scoped`. Goal and dispatch queries across agents run inside `Store::shared`, where row security hides private rows. An empty result can be this rule at work and not a bug.
- **Model calls are one question and one answer.** The core calls a chat model without tools or a loop. Work that needs either runs on the agent runtime. `scripts/ci/check_core_calls.py` holds this.
- **Pure memory logic** (ranking, recall budgets, relation rules) belongs to the cognition engine.
- **Prompts.** The base texts live in `agents/prompts/base/` and the worker prompts in `agents/prompts/workers/`. The judge owns its own prompts.
- **HTTP clients** come from `crate::http_client`. `clippy.toml` refuses the `reqwest` constructors, which panic without a TLS provider.

## Changes that need a skill

| Change | Skill |
| --- | --- |
| A route, an event or a field the app or a node reads | `.agents/skills/api-contract/SKILL.md` |
| A table, a column or a stored function | [Psyche's migration procedure](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/.agents/skills/store-migration/SKILL.md) |

## Checks

The core [does not build yet](../docs/development/not-running-yet.md), so only the script checks under [Verification](README.md#verification) run today. Once it builds, run all of them, then the test file of the domain:

```sh
cargo test --locked --package lina-core --test <file in core/tests without .rs>
```

Run it from the repository root. Check `core/Cargo.toml` for required features. Tests that use the database start the [pinned Postgres image](../docs/development/ci.md#the-tests-postgres-image).
