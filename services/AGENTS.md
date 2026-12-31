# LINA services

Programs that run beside the core: the worker node, the Telegram bridge, the browser host and the macOS helper. The [README](README.md) says what each one owns.

Read the guide of the program you change: [node](node/AGENTS.md), [browser](browser/AGENTS.md), [helper/macos](helper/macos/AGENTS.md). `services/telegram/` has no guide of its own, so its rules are below.

Psyche takes over the worker node and the shared messenger and mail contract ([0038](../docs/decisions/0038-multi-server-psyche-and-shared-backend.md)). Until its part is connected here, repair this code but add no new shared backend features.

## Where to look

| Task | Path |
| --- | --- |
| What a node sends to and gets from the core | `contracts/openapi/platform-node.yaml`, `services/node/src/protocol.rs` |
| Tests of the real `lina-node` against a real core | `core/tests/node_suite/`, harness in `core/tests/lina_node/` |
| Tests of the real `lina-telegram` | `core/tests/talk/channels.rs` |
| Telegram: a message on its way in | `services/telegram/src/inbound.rs`, `services/telegram/src/client.rs` |
| Telegram: a reply on its way out | `services/telegram/src/delivery.rs` |
| Telegram: released notifications and their cards | `services/telegram/src/outgoing.rs` |
| Telegram: what is handled once across restarts | `services/telegram/src/receipts.rs` |
| Telegram: behaviour as the owner sees it | [Telegram bridge](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/README.md#telegram-bridge-lina-telegram) |
| Server install, slot image | `deploy/server/`, `deploy/slot/` |

## Conventions

- `services/node` and `services/telegram` are crates of the root Cargo workspace. `services/browser` is a Node package and `services/helper/macos` a SwiftPM package, each with its own checks.
- The two Rust programs take shared code from `lina-core`: HTTP clients from `lina_core::http_client`, large files from `lina_core::large_files`. See [Psyche](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300) for the shared storage code.
- `core/tests/` starts `lina-node` and `lina-telegram` as built programs from the folder of `lina-core`. Build the one you changed first, or the test runs an old binary or finds none.
- The bridge keeps no memory and no business rules. A rule about what a message means belongs in the core.

## Anti-patterns

- **Making a `reqwest` client directly.** It panics without a TLS provider. `clippy.toml` refuses the named constructors, but not `Client::default()`, which panics the same way.
- **Sending a Telegram message again when its result is unknown.** The Bot API has no id that makes a repeat safe. `services/telegram/src/delivery.rs` writes each send down first and records a lost answer as unknown.
- **Keeping only the highest Telegram update id.** Ids can start over after a silence, so `services/telegram/src/receipts.rs` keeps each update it took.
- **Printing a signed upload address.** It is a credential (`services/telegram/src/files.rs`).
- **A dependency on another product module.** `contracts/module-graph.json` allows `contracts`, `core` and `agent-runtime` only. `scripts/ci/check_module_graph.py` checks the two crates. It does not scan the browser host or the helper, so check those by eye.

## Commands

The browser host and the macOS helper have their own checks in their guides. The node and the bridge [cannot build yet](../docs/development/not-running-yet.md). Once they can, run from the repository root:

```sh
cargo test --locked -p lina-telegram
cargo build --locked --bin lina-node --features lina-node/test-tools --bin lina-telegram
```

The second command builds both programs the way CI does before the tests in `core/tests/` start them.
