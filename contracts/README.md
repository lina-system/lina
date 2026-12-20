# Shared contracts

> Architecture: [Shared contracts](../docs/ARCHITECTURE.md#shared-contracts)

Cross-module schemas, data formats, and versions owned by the `contracts` product module.

## Ownership and boundaries

- Owns OpenAPI HTTP/WebSocket specifications (`openapi/`), shared model effort constants (`models/efforts.json`), runtime frame contracts (`agent-runtime/lina/frames.ts` and `crates/lina-core/src/wire/frame.rs` in this checkout), and generated client types (`app/src/api/*.generated.ts`).
- Allowed outbound module dependencies: none. Shared contracts never depend on another module's implementation.

## Physical entry points

- `openapi/`: `channels.yaml` (placeholder), `goals.yaml`, `permissions.yaml`, `platform-node.yaml`, `platform.yaml`, `talk.yaml`, `world.yaml`.
- `models/efforts.json`: shared reasoning-effort vocabulary read by `lina-core`, `lina-agent-runtime`, and `lina-app`.
- See `docs/api/README.md` for the task-oriented schema index and `.agents/skills/api-contract/SKILL.md` for the regeneration workflow.

## Verification

- `npm --prefix app run generate && git diff --exit-code -- app/src/api`
- `cargo check --workspace --tests`
- `python3 scripts/ci/check_arch_doc_links.py`
