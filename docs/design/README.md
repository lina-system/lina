# Design notes

UI changes start by updating the canonical prototype in docs/design/prototype/ and passing its checker before porting to app/src/.

Design notes under `docs/design/` and `docs/core/` record why a rule exists and how the repository proves it. Write a note when a bug, regression, or product decision locks in a lasting invariant.

## Required sections

Every note in `docs/design/*.md` or `docs/core/*.md` answers three questions.

1. **Invariant.** State the rule or decision in plain, concrete terms. Name the boundary, file, or contract that holds it.
2. **Forcing failure.** Link the issue, pull request, or incident that required the rule. Explain what broke before the rule existed.
3. **Proof.** Name the test file or runnable command that verifies the invariant. A reader must be able to rerun the check locally.

## Where each rule belongs

Keep the root `AGENTS.md` short and limited to judgment rules that no script can check.

- Put mechanical rules in an executable check under `scripts/ci/` and verify it in `tests/ci/`.
- Put design rationale and user-facing invariants in `docs/design/` or `docs/core/`.
- Delete prose from `AGENTS.md` once a check under `scripts/ci/` enforces the same rule.

## Current notes

- [How agents work together](../AGENT-ROLES.md) ([한국어](../AGENT-ROLES.ko.md)) explains who contributes evidence and who remains responsible for the result. [Assignment examples](agent-roles-guide.md) ([한국어](agent-roles-guide.ko.md)) show what to ask a colleague and what to verify in the final answer.

- [Web app design and M4 review](web-app.md) defines the shared [design tokens](tokens.json), the role of each screen, and the evidence needed before M4 closes.

- [Cards in the app](cards.md) covers card layout, question completion, and approval-floor controls in `lina-app`.
- [The chat window](chat.md) covers message column widths, spacing, corners, and composer layout checked by `app/tests/chat-layout.spec.ts`.
