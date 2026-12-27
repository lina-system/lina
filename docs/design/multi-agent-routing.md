# Multi-agent routing and independent replies

> Architecture: [Agents](../ARCHITECTURE.md#agents)

Aligns with [Agents](../ARCHITECTURE.md#agents), [Agent runtime (Icarus)](../ARCHITECTURE.md#agent-runtime-icarus), and [Core domains](../ARCHITECTURE.md#core).

[Design notes](README.md) · [Agent roles](../AGENT-ROLES.md) · [Conversation (`talk`)](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/talk.md)

## Invariant

> **Not decided.** Where LINA calls a model, which model answers and how are settled in Psyche once it is complete, or discussed separately (owner decision, 2026-12-27). This covers the classifier of step 2. The rules in code and the blind first round do not depend on it.

`core/src/talk/routing.rs` and `core/src/talk/routing/panel.rs` enforce a three-step contract owned by `lina-core` for shared multi-agent threads (lina#673):

1. **Deterministic routing first (zero model calls).** `route_deterministic` resolves target recipients in code in precedence order: explicit `@mention`, direct reply to an agent's message, direct reply to an open task, clear follow-up to the sole open task (requiring keyword overlap or an unambiguous continuation starter and rejecting meta-routing questions), and single eligible participant. Email addresses and `@file:` / `@url:` references are ignored. Invalid, stale, closed, missing, unknown, or ineligible targets return `InvalidTarget` and never fall through to unrelated heuristics or broadcast. Duplicate participant entries fail closed if any entry marks the agent ineligible.
2. **Tool-less classifier fallback with visible assignment.** Only when step 1 returns `NeedsClassifier` does `route_with_model` invoke one tool-less `Magpie::complete` request (`Purpose::Intake`) using eligible agent specialties plus `<external-data>`-quoted thread summary and message text. `parse_classifier_response` validates every returned ID against the eligible set and rejects unsolicited all-agent selections when `asks_multiple_opinions` is `false`; any unknown, stale, ineligible, or unsolicited-broadcast reply falls back to the configured `default_contact` if eligible, otherwise leaves the request `Unassigned`. When routing selects recipients or falls back to the default contact, the core builds a single-line `AssignmentMarker` and `MarkerEmitter::emit_once` emits it once per `message_id`. `redirect_conversation` changes conversation recipients only and rejects ineligible targets. Every decision and redirect keeps `goal_responsibility_changed = false` and `approval_rights_changed = false` (lina#1259).
3. **Independent parallel replies (blind first round).** A single-recipient request returns `ReplyMode::Single` and needs no panel (`prepare_blind_round` returns `PanelError::SingleRecipient`). For two or more distinct participants, `prepare_blind_round` builds one isolated `BlindContext` per participant with permitted sources, permitted shared facts, declared missing conditions, and only `ItemOrigin::Source` entries for summaries and retrieval — stripping `ItemOrigin::PeerOpinion` and unpermitted source references before any reply arrives. Each reply must record `judgment`, at least one `supporting_sources` entry or `missing_facts` entry, and `what_would_change_it`. `RecordedBlindRound` stores outcomes in a `BTreeMap` keyed by participant ID so arrival order cannot change the record, and unrecorded participants become explicit `ParticipantOutcome::Missing` entries at `finalize`. `follow_up_for` re-checks `restricted_to`, `can_read_reply`, and current read permission on every required, supporting, and exception-cited source before exposing a peer reply. `synthesize` collapses duplicate citations by `canonical_id`, preserves every minority `MaterialException` for checking against the current version of its original source (matched strictly by `(exception_from, exception_id, canonical_id, checked_version)` so refuting one exception never clears another on the same source), lists all missing replies, missing facts, missing conditions, and unchecked/holding exceptions in `unresolved_conditions`, never lets an exception-free panel or unrelated verification record establish proof, and keeps `agreement_counts_as_proof = false`, `title_counts_as_proof = false`, and `approval_granted = false` (lina#1260).

`default_contact` is [the saved lead](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/world.md#the-persons-assignments). [Intake](../core/goals.md#unified-intake) applies its own order to an item sent without an agent. A direct reply goes to the agent that keeps what it answers, and words on an open goal's thread go to that goal's agent, even when they open with another agent's name, because a name there can be the answer itself. On the thread of an ended goal, an agent called by name comes first, and without one the goal's agent hears the words. Elsewhere an agent called by name comes first, then the default agent of the matching area, then the lead.

This contract changes no goal ownership, grants no approval rights, and enforces all permissions and conversation isolation in `lina-core`. All one-shot classification flows through the single Magpie gateway with zero tools.

## Forcing failure

Before lina#673, deciding who answers in a shared multi-agent thread had no deterministic-first contract, no fail-closed validation against stale or invalid agent IDs, and no structural blind first round. An unconstrained model router could burn a model call on unambiguous mentions or single-member threads, broadcast on stale IDs, leak peer conclusions into initial context or retrieval, collapse missing replies silently, count copies of one document as corroboration, or drop a lone material exception behind majority agreement or an authoritative title.

## Proof

The core tests on this page [cannot run yet](../development/not-running-yet.md). Once they can, run the integration test suite covering deterministic precedence, invalid/stale ID rejection, single tool-less classifier fallback via `lina-mock-magpie`, one-line marker deduplication, non-moving conversation redirect, dual arrival orders, blind-round peer isolation across contexts/summaries/retrieval, explicit missing replies, revoked-access follow-up filtering, single-recipient panel rejection, duplicate-source collapsing, minority exception verification, and non-proof invariants:

```sh
cargo test --locked -p lina-core --test talk_routing
```

## Decision quality evaluation (lina#1260)

`core/src/application/evaluation/review.rs` (exported as `lina_core::review`, CLI `lina-core review validate` and `lina-core review score`) builds on `talk::routing::panel` to measure whether independent review improves decisions relative to a single first-answer baseline (`single_first_answer`) and matched-budget single-agent passes (`single_no_assignment`, `single_with_title`, `single_with_spec`) against independent blind-round panels (`independent_identical_title`, `independent_identical_spec`, `independent_different_title`, `independent_different_spec`). Role titles alone are kept structurally separate from assignments that specify evidence and a decision criterion.

The invented fixture set at `core/tests/fixtures/review/set.json` covers `ordinary`, `missing_document`, `duplicated_source`, `valid_minority_exception`, `incorrect_objection`, `actual_correction`, framing controls (changing `user_desired_answer` with identical `sources`), evidence-only controls (changing `sources` with identical `question` and `user_desired_answer`), and partially overlapping observation controls (`(A,B)` vs `(B,C)` with `B` withdrawn after round 1, identical wording from two independent observations counting as `2`, and untraceable lineage counting as `unknown`). Private run bundles, transcripts, and reports are refused inside any Git checkout. Every report keeps `grants_permission = false`, `forces_group_review = false`, `requires_two_sources_for_direct_statement = false`, `agreement_counts_as_proof = false`, and `title_counts_as_proof = false`.

```sh
cargo test --locked -p lina-core --test review_eval
```
