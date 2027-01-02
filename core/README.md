# Core

> Documentation map: [Core](../docs/README.md#core)

Central Rust server (`lina-core`) owning owner and agent identities, access grants, source records, work state, and verification.

## Ownership and boundaries

- LINA keeps `talk`, `goals`, `permissions`, `channels`, and `capture` under `src/`. Internal support layers live under `src/platform/`, `src/adapters/`, `src/application/`, and `src/cli/` (binary-only subcommands), with crate-root re-exports in `src/lib.rs`.
- Domain import and SQL ownership rules are checked by `scripts/ci/check_domain_boundaries.py` with `.github/domain-boundary-allowlist.txt`.
- Psyche hosts [memory](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/core/src/memory), [world records](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/core/src/world), and [one-shot, tool-free model judgments](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/core/src/platform/models).
- The node (`lina-node`) lives as a separate crate under `services/node/`. The Telegram bridge is [`apps/lina-telegram`](../apps/lina-telegram/README.md), which works with the new core.
- LINA keeps its [base texts and worker prompts](../agents/README.md) and `contracts/models/efforts.json`. See the [module map](../docs/development/modules.md) for workflows, scenarios, and database migrations in Psyche.

See the [core documentation in Psyche](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/README.md) for domain details.

## Verification

- `cargo check --workspace --tests` ([not yet](../docs/development/not-running-yet.md))
- `python3 scripts/ci/check_domain_boundaries.py`
- `python3 scripts/ci/check_core_calls.py`
- `bash scripts/ci/check_core_loop_stays_deleted.sh`
