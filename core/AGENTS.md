# LINA core

`core/` is the central server, `lina-core`. The [README](README.md) says what it owns, and the [core docs](../docs/core/README.md) have one page per domain. Read the page of the domain you change, and the `AGENTS.md` of the folder you edit when it has one.

## Structure

| Folder | Holds |
| --- | --- |
| `src/<domain>/` | The seven domains the README names. Each owns its schema. |
| `src/application/` | Work across domains: sessions and prompts, intake, evaluation, upkeep |
| [`src/adapters/`](src/adapters/AGENTS.md) | HTTP routes, the agent's tools, the engine protocol, web push |
| [`src/platform/`](src/platform/AGENTS.md) | Shared services: models, scheduler, nodes, settings, notifications, crypto |
| `src/forge/` | Git repositories for run files, the Desk and code runs |
| `src/cli/` | Subcommands of the binary, declared in `src/main.rs` |
| [`tests/`](tests/AGENTS.md) | Integration tests and their harness |
| `benches/` | Opt-in timings ([bench.md](../docs/core/bench.md)). No test run builds them. |

## Where to look

| Task | Path |
| --- | --- |
| Find what a short path such as `crate::model` means | The re-exports in `src/lib.rs` |
| Change `Store::scoped` or `Store::shared` | `storage/src/store.rs`. `src/store.rs` only wraps it. |
| Change what is compiled in (migrations, workflow parts, scenarios) | `core/build.rs` |
| See which domain may use which | `ARROWS` in `scripts/ci/check_domain_boundaries.py` |

## Before you edit

- **One owner per record.** Only the owning domain reads or writes its schema, so ask that domain's code instead of querying its tables. `scripts/ci/check_domain_boundaries.py` holds this. Its allowlist is known debt: do not add a crossing to it to pass.
- **Agent scope.** Queries for one agent run inside `Store::scoped`. Goal and dispatch queries across agents run inside `Store::shared`, where row security hides private rows. An empty result can be this rule at work and not a bug.
- **Model calls are one question and one answer.** The core calls a chat model only through `core/src/platform/models/model/`, without tools or a loop. Work that needs either runs on the agent runtime. `scripts/ci/check_core_calls.py` holds this.
- **Pure memory logic** (ranking, recall budgets, relation rules) belongs in `cognition-engine/`. The core keeps the database side.
- **Prompts** shared by agents are files under `agents/prompts/`, compiled into the binary. The judge keeps its own under `core/src/platform/models/judge/prompts/`.
- **HTTP clients** come from `crate::http_client`. `clippy.toml` refuses the `reqwest` constructors, which panic without a TLS provider.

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

Run it from the repository root. Some targets also need a feature: see [tests/AGENTS.md](tests/AGENTS.md#commands). Tests that use the database start the [pinned Postgres image](../docs/development/ci.md#the-tests-postgres-image).
