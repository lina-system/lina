---
name: top-level-docs
description: "Write, review, and keep in sync LINA's two top-level document pairs (MANIFESTO, AGENT-ROLES), docs/README.md, docs/development/modules.md, root README.md, and module README.md files."
---

# Top-level documentation

Use this procedure whenever you edit `docs/MANIFESTO.md`, `docs/MANIFESTO.ko.md`,
`docs/AGENT-ROLES.md`, `docs/AGENT-ROLES.ko.md`,
`docs/README.md`, `docs/development/modules.md`, `README.md`, or a module `README.md`.

## Ownership boundaries

Keep one source of truth per concept. Link to the owning document instead of restating its rule.

- **`docs/MANIFESTO.md` and `docs/MANIFESTO.ko.md`.** Explain why LINA exists through human experience only. Leave out specification definitions, module rules, and implementation details.
- **`docs/README.md` and `docs/decisions/`.** The map points to the document that owns each rule. Decision records hold lasting boundaries such as security, control and isolation. Module rules, numbers and compatibility notes stay in the module's own documents and in `docs/development/modules.md`. Never claim an unbuilt folder exists.
- **`docs/AGENT-ROLES.md` and `docs/AGENT-ROLES.ko.md`.** Separate identity, assignment, and session. Own consultation rules and the canonical handoff record (including `outcome_unknown` state, target and revision fingerprints, and active worker status). Leave implementation status to the module documents and issues.
- **Goals, routines and cards.** `docs/core/goals.md`, `docs/core/routines.md` and `docs/design/cards.md` own how work starts, pauses, resumes and ends, and how to-dos, questions and approvals differ. Psyche maintains the library guides in [English](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/LIBRARY-GUIDE.md) and [Korean](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/LIBRARY-GUIDE.ko.md).
- **Module specs and root README.** Do not add per-module specification files at the top level under `docs/`. Put each module's one-page entry specification in that module's `README.md`, and keep root `README.md` (`## Architecture` table and `## Repository`) synchronized with `contracts/module-graph.json` and `docs/development/modules.md` so every listed directory exists on disk.

## Deduplication and end-to-end check

1. Assign each rule to one owning section and link to it from the other documents. Examples confer no permissions.
2. Before finishing, trace one concrete end-to-end scenario across the agent roles and the documents they link to: intake, approval, worker execution, verification, interruption, and handoff. Verify that the documents answer who owns the result, who acts, how receipt is verified, and what state prevents duplicate submission after an interruption or handoff.

## Bilingual parity and prose

1. Match promise strength, actor, timing, and stop or exception conditions across Korean and English. Equal paragraph or line counts alone do not prove parity.
2. Use one term per concept across both pairs.
   - Korean: `서브에이전트`, `루틴`, `워커`, `워크플로(플레이북)`.
   - English: `subagent`, `routine`, `worker`, `workflow (playbook)`.
3. Write short declarative sentences in active voice with one thought per sentence. Avoid AI filler, em or en dashes, and mid-sentence colons as connectors.
4. Never commit private notes, internal session identifiers, or internal-only details.

## Verification and approval

Run these commands from the repository root and confirm exit 0.

```sh
python3 scripts/ci/check_arch_doc_links.py
python3 scripts/ci/check_old_names.py
bash scripts/ci/check_agent_text.sh
bun scripts/docs-viewer/build.mjs --check --base main --compare HEAD --current HEAD
```

Changes to `MANIFESTO` require owner approval on the exact text of both editions as described in [protected document review](../../../docs/development/ci.md#protected-document-review). Follow [docs viewer](../../../docs/development/docs-viewer.md) to compare revisions offline before requesting approval.
