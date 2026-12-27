# Agents

> Architecture: [Agents](../docs/ARCHITECTURE.md#agents)

LINA owns worker role prompts. Psyche maintains the shared base rules.

## Ownership and boundaries

- Base rules take precedence over conflicting playbooks, work kits, skills, scenarios, or plugins. [Larnax](../docs/README.md#library) owns reusable methods.
- Worker prompts define lead rules, the shared result format, and the `research` and `browser` roles. Personal personas remain owner data.
- Allowed outbound module dependencies: `contracts` and Psyche's `agent-runtime`. No dependency on `cognition-engine` or `world-engine`.

## Physical entry points

- [Base prompts in Psyche](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/agents/prompts/base): `how-lina-works.md`, `talking-to-the-person.md`, `cards-and-questions.md`.
- `prompts/workers/`: `lead.md`, `result.md`, `research.md`, `browser.md` (compiled into `lina-core` via `core/src/goals/assign.rs`).

## Verification

- `cargo check --workspace --tests` ([not yet](../docs/development/not-running-yet.md))
- `python3 scripts/ci/check_arch_doc_links.py`
