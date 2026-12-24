# Core

> Architecture: [Core](../docs/ARCHITECTURE.md#core)

Central Rust server (`lina-core`) owning owner and agent identities, access grants, source records, work state, and verification.

## Ownership and boundaries

- Domain modules live under `src/`: `talk`, `goals`, `memory`, `world`, `permissions`, `channels`, and the placeholder `capture`. Internal support layers live under `src/platform/`, `src/adapters/`, `src/application/`, and `src/cli/` (binary-only subcommands), with crate-root re-exports in `src/lib.rs`.
- Domain import and SQL ownership rules are checked by `scripts/ci/check_domain_boundaries.py` with `.github/domain-boundary-allowlist.txt`.
- One-shot, tool-free model judgments stay under `src/platform/models/judge/` and `src/platform/models/model/` (`scripts/ci/check_core_calls.py`).
- Node (`lina-node`) and Telegram bridge (`lina-telegram`) live as separate crates under `services/node/` and `services/telegram/`.
- Compiled inputs: `agents/prompts/`, `toolbox/workflows/`, `toolbox/scenarios/`, `contracts/models/efforts.json`, and `storage/postgres/migrations/`.

Detailed documentation lives in [docs/core/README.md](../docs/core/README.md) and [docs/development/modules.md](../docs/development/modules.md).

## Verification

- `cargo check --workspace --tests`
- `python3 scripts/ci/check_domain_boundaries.py`
- `python3 scripts/ci/check_core_calls.py`
- `bash scripts/ci/check_core_loop_stays_deleted.sh`
