# Design notes

[Documentation map](../README.md) · [Apps](../README.md#apps) · [API schemas](../api/README.md)

## Current notes

Start UI changes in the [canonical prototype](prototype/README.md). Run its [checker](prototype/README.md#check-a-change) before porting the change to `apps/web/src/`.

| Task | Reference |
| --- | --- |
| See how LINA looks | [Design guide](../../DESIGN.md) |
| Check what every screen must keep | [UX laws](ux-laws.md) |
| Find a screen's purpose or review evidence | [Web app design and M4 review](web-app.md) |
| Change shared visual values | [Design tokens](web-app.md#shared-design-tokens) and [tokens.json](tokens.json) |
| Lay out a card or show an approval request | [Cards in the app](cards.md) and [questions and approvals](cards.md#questions-and-approvals) |
| Adjust messages or the composer | [The chat window](chat.md) and [layout tests](../../apps/web/tests/chat-layout.spec.ts) |
| Route multi-agent threads or run blind parallel replies | [Multi-agent routing and independent replies](multi-agent-routing.md) |
| Change how a goal's steps start, retry or resume | [Multi-step goals](multi-step-execution.md) |
| Look up an early Paper draft or its gap to the app | [Paper drafts](paper/README.md) |

## Assignment examples

[Agent roles](../AGENT-ROLES.md) ([한국어](../AGENT-ROLES.ko.md)) explains who owns a result. [Assignment examples](agent-roles-guide.md) ([한국어](agent-roles-guide.ko.md)) show what to ask a colleague and what to verify in the answer.

For a reusable entry, follow the [Themis guide](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/LIBRARY-GUIDE.md) ([한국어](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/LIBRARY-GUIDE.ko.md)).

## Required sections

Design notes under `docs/design/` and `docs/core/` record why a rule exists and how the repository proves it. Write a note when a bug, regression, or product decision locks in a lasting invariant.

[Design cards](../../.design-map/map.json) own the acceptance criteria of planned work and the open questions, under the [design map policy](../../.design-map/POLICY.md). A note explains a rule that lasts. Do not add a long specification here for a feature that is not built.

Every note in `docs/design/*.md` or `docs/core/*.md` answers three questions.

1. **Invariant.** State the rule or decision in plain, concrete terms. Name the boundary, file, or contract that holds it.
2. **Forcing failure.** Link the issue, pull request, or incident that required the rule. Explain what broke before the rule existed.
3. **Proof.** Name the test file or runnable command that verifies the invariant. A reader must be able to rerun the check locally. If it needs the core, the node or the Telegram bridge, still name it and link to [what does not run yet](../development/not-running-yet.md). Until it runs, the note and its card must not claim that the rule is verified.

## Where each rule belongs

Keep the root `AGENTS.md` short and limited to judgment rules that no script can check.

- Put mechanical rules in an executable check under `scripts/ci/` and verify it in `tests/ci/`.
- Put design rationale and user-facing invariants in `docs/design/` or `docs/core/`.
- Delete prose from `AGENTS.md` once a check under `scripts/ci/` enforces the same rule.
