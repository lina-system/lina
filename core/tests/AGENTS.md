# Core tests

Integration tests of `lina-core`. Each Rust file directly in this folder is one test binary. Rules for all of `core/` are in [core/AGENTS.md](../AGENTS.md).

## Structure

| Folder | Holds |
| --- | --- |
| `support/` | The throwaway Postgres store, one database for each test, and shared helpers |
| `server/` | Starts `lina-core serve` with a test home, an owner device and a mock gateway |
| `lina_node/` | Starts a real `lina-node` with a stand-in coding tool |
| `fixtures/` | Test data, the stand-in engine and the stand-in MCP server |
| `goals_suite/` | Goals, settings, devices and routes, without the real engine |
| `goal_suite/` | Goal sessions on the real engine |
| `memory_suite/` | Memory, outside messengers, migrations, backup and restore |
| `node_suite/` | Nodes, slots, kits and large files |
| `store_rules/` | What migrations leave: row security, grants, constraints and triggers |
| `engine_local/` | Turns and the engine protocol on the stand-in engine |
| `talk/` | Conversation turns on the real engine, run by `engine_talk.rs` |
| `contract/` | Every operation in `contracts/openapi/`, on the real engine |

## Where to look

| Task | Path |
| --- | --- |
| Test a route | `goals_suite/`, and `contract/every.rs` for a new operation |
| Test a migration | `store_rules/`, `memory_suite/migrate.rs` |
| Test text a model receives | `prompt_contract.rs` |
| Script the model's replies | [mock.md](../../docs/core/mock.md) |
| Test an engine frame | `engine_local/wire.rs` with `fixtures/engine_stand_in.rs` |

## Conventions

- **Add to a suite** instead of adding a binary, since each binary links the crate again and starts its own store when it needs one. Declare the module in the suite's root file or in its parent module. Only `talk/` is collected by `core/build.rs`, except for its subfolders and for `talk/recall.rs` and `talk/reset.rs`, which other modules declare.
- **Database.** Call `support::database(name)` for a migrated, empty database. It is dropped with the value.
- **Goal driver.** Test cores run with it off. Pass `server::GOAL_DRIVER_ON` when the test is about the driver.
- **Owner device.** Send `server::OWNER_ADDRESS` as `X-Forwarded-For` to act as the owner.
- **Engine-only cases** in a default target carry `#[cfg(feature = "engine")]`. CI finds them with `scripts/ci/cargo_test_parallel.py --engine-only`.
- **Live targets** (feature `real-model`) call a paid model. Run them only on purpose.

## Anti-patterns

| Do not | Why |
| --- | --- |
| Mark a test `#[ignore]` | `scripts/ci/check_anti_slop.py` and the CI test runner both fail on it. |
| Leave a new file undeclared | It is never compiled, and nothing reports it. |
| Use real names, conversations or credentials in fixtures | The repository is public. Existing sets hold invented cases. |

## Commands

From the repository root. `core/Cargo.toml` lists the targets that need a feature.

```sh
# Tests that start a node or the Telegram bridge use these binaries
cargo build --locked --bin lina-node --features lina-node/test-tools --bin lina-telegram
cargo test --locked --package lina-core --test goals_suite
# Real engine, built from agent-runtime/; the path must be absolute
LINA_AGENT_RUNTIME=<path> cargo test --locked --package lina-core --features engine --test goal_suite
```
