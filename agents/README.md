# Agents

> Architecture: [Behavior engine (Pieria)](../docs/ARCHITECTURE.md#behavior-engine-pieria)

Shared behavior rules and worker role prompts owned by the `agents` product module (#2187).

## Ownership and boundaries

- Owns `prompts/base/` (base rules prepended to conversation and goal sessions, overriding conflicting playbooks, work kits, skills, scenarios, or plugins) and `prompts/workers/` (lead rules, shared result format, and `research` / `browser` worker definitions).
- Does not own workflows, work kits, skills, or official scenarios (those stay in `toolbox/`), judgment prompts (in `core`), or personal personas (stored owner data).
- Allowed outbound module dependencies: `contracts/`, `agent-runtime/`. No dependency on `cognition-engine/` or `world-engine/`.

## Physical entry points

- `prompts/base/`: `how-lina-works.md`, `talking-to-the-person.md`, `cards-and-questions.md` (compiled into `lina-core` via `core/src/application/sessions/prompt.rs`).
- `prompts/workers/`: `lead.md`, `result.md`, `research.md`, `browser.md` (compiled into `lina-core` via `core/src/goals/assign.rs`).

## Verification

- `cargo check --workspace --tests`
- `python3 scripts/ci/check_arch_doc_links.py`
