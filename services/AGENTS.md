# LINA services

Programs that run beside the core: the worker node, the browser host and the macOS helper. The [README](README.md) says what each one owns.

Read the guide of the program you change: [node](node/AGENTS.md), [browser](browser/AGENTS.md), [helper/macos](helper/macos/AGENTS.md). The Telegram bridge is [`apps/lina-telegram`](../apps/lina-telegram/README.md).

Psyche takes over the worker node and the shared messenger and mail contract ([LINA 0001](../docs/decisions/0001-lina-is-a-product-on-psyche.md)). Until its part is connected here, repair this code but add no new shared backend features.

## Where to look

| Task | Path |
| --- | --- |
| What a node sends to and gets from the core | `contracts/openapi/platform-node.yaml`, `services/node/src/protocol.rs` |
| Tests of the real `lina-node` against a real core | `core/tests/node_suite/`, harness in `core/tests/lina_node/` |
| Server install, slot image | `deploy/server/`, `deploy/slot/` |

## Conventions

- `services/node` is a crate of the root Cargo workspace. `services/browser` is a Node package and `services/helper/macos` a SwiftPM package, each with its own checks.
- The node takes shared code from `lina-core`: HTTP clients from `lina_core::http_client`, large files from `lina_core::large_files`. See [Psyche](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300) for the shared storage code.
- `core/tests/` starts `lina-node` as a built program from the folder of `lina-core`. Build it first, or the test runs an old binary or finds none.

## Anti-patterns

- **Making a `reqwest` client directly.** It panics without a TLS provider. `clippy.toml` refuses the named constructors, but not `Client::default()`, which panics the same way.
- **A dependency on another product module.** `contracts/module-graph.json` allows `contracts`, `core` and `agent-runtime` only. `scripts/ci/check_module_graph.py` checks the node. It does not scan the browser host or the helper, so check those by eye.

## Commands

The browser host and the macOS helper have their own checks in their guides. The node [cannot build yet](../docs/development/not-running-yet.md). Once it can, run from the repository root:

```sh
cargo build --locked --bin lina-node --features lina-node/test-tools
```

This builds the node the way CI does before the tests in `core/tests/` start it.
