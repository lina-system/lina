# Shared contracts

> Architecture: [Shared contracts](../docs/ARCHITECTURE.md#shared-contracts)

Cross-module schemas, data formats, and versions owned by the `contracts` product module.

## Ownership and boundaries

- LINA maintains OpenAPI HTTP/WebSocket specifications (`openapi/`), shared model effort constants (`models/efforts.json`), and generated client types (`apps/client/src/api/*.generated.ts`).
- Psyche maintains the runtime frame definitions in [TypeScript](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/agent-runtime/lina/frames.ts) and [Rust](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/core/src/adapters/wire/frame.rs).
- Allowed outbound module dependencies: none. Shared contracts never depend on another module's implementation.

## Physical entry points

- `openapi/`: `capture.yaml`, `channels.yaml`, `goals.yaml`, `memory.yaml`, `permissions.yaml`, `platform-node.yaml`, `platform.yaml`, `talk.yaml`, `world.yaml`.
- `module-graph.json`: machine-readable DAG of the ten product modules and their allowed dependencies (`python3 scripts/ci/check_module_graph.py`).
- `models/efforts.json`: shared reasoning-effort vocabulary read by `lina-core`, `lina-agent-runtime`, and `lina-app`.
- [Secret masking in Psyche](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/contracts/masking/README.md) covers the `psyche-masking` crate and the inputs used to test its Swift copy.
- [`worker-messages.md`](worker-messages.md): rules for a message to a running worker, and which of them the product keeps today.
- See `docs/api/README.md` for the task-oriented schema index and `.agents/skills/api-contract/SKILL.md` for the regeneration workflow.

## Verification

- `npm --prefix apps run generate && git diff --exit-code -- apps/client/src/api`
- `cargo check --workspace --tests` ([not yet](../docs/development/not-running-yet.md))
- In Psyche, run `cargo test --locked -p psyche-masking`.
- `python3 scripts/ci/check_arch_doc_links.py`
