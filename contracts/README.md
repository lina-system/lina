# Shared contracts

> Architecture: [Shared contracts](../docs/ARCHITECTURE.md#shared-contracts)

Cross-module schemas, data formats, and versions owned by the `contracts` product module.

## Ownership and boundaries

- Owns OpenAPI HTTP/WebSocket specifications (`openapi/`), shared model effort constants (`models/efforts.json`), runtime frame contracts (`agent-runtime/lina/frames.ts` and `core/src/adapters/wire/frame.rs` in this checkout), and generated client types (`apps/client/src/api/*.generated.ts`).
- Allowed outbound module dependencies: none. Shared contracts never depend on another module's implementation.

## Physical entry points

- `openapi/`: `capture.yaml`, `channels.yaml`, `goals.yaml`, `memory.yaml`, `permissions.yaml`, `platform-node.yaml`, `platform.yaml`, `talk.yaml`, `world.yaml`.
- `module-graph.json`: machine-readable DAG of the ten product modules and their allowed dependencies (`python3 scripts/ci/check_module_graph.py`).
- `models/efforts.json`: shared reasoning-effort vocabulary read by `lina-core`, `lina-agent-runtime`, and `lina-app`.
- [`masking/`](masking/README.md): the masking of secrets every core and node uses (crate `psyche-masking`, unstable), and the inputs its Swift copy is tested with.
- [`worker-messages.md`](worker-messages.md): rules for a message to a running worker, and which of them the product keeps today.
- [`rules/`](rules/README.md): the rules of a core and the form of a product's contract (crate `psyche-rules`, unstable).
- See `docs/api/README.md` for the task-oriented schema index and `.agents/skills/api-contract/SKILL.md` for the regeneration workflow.

## Verification

- `npm --prefix apps run generate && git diff --exit-code -- apps/client/src/api`
- `cargo check --workspace --tests`
- `cargo test --locked -p psyche-rules`
- `cargo test --locked -p psyche-masking`
- `python3 scripts/ci/check_arch_doc_links.py`
