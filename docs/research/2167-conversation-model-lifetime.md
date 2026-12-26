# Conversation Model Lifetime (Issue #2167)

> Not adopted. The owner decided that an open conversation answers with the new model after a change in the settings ([#2291](https://github.com/lina-system/lina/issues/2291)). The rest of this note is kept as it was written.

This note decides how long an ordinary `app` conversation keeps the `(model, reasoning_effort)` it started with, where that guarantee ends, and how it stays separate from persona edits, per-goal model choices (`#951`), direct subagent routing (`#952`), and prompt-cache lifetime (`#128`).

Base commit: `84c943d20`.

This is a research and design-decision note only. No production code, database migration, protected doc (`docs/ARCHITECTURE*.md`, `docs/MANIFESTO*.md`), or GitHub issue is modified here.

## 1. Current Behavior on `84c943d20`

Today, the core pins model selection for **one queued turn**, not for the conversation:

- **One `app` conversation per agent.** `storage/postgres/migrations/0034_core_turns.sql` adds `UNIQUE (agent_id, kind)` and `storage/postgres/migrations/0039_work_record.sql` adds the partial unique index `conversations_one_app` on `(agent_id) WHERE kind = 'app'` (both moved to `talk.conversations` by `0206_domain_schemas.sql`). There is no API route or web action to start a new `app` conversation. `talk.conversations.session_epoch` exists (`0344_background_jobs.sql`), and `advance_epoch` lives in [`core/src/talk/background.rs`](../../core/src/talk/background.rs), but nothing outside that module calls it.
- **Per-turn snapshot, live next turn.** `queue_turn_with_model` in [`core/src/talk.rs`](../../core/src/talk.rs) stores `model` and `reasoning_effort` on `talk.turns` when a turn is queued. Every ordinary `talk::queue` caller (`adapters/serve/talk.rs`, `application/intake.rs`, `goals/end.rs`, `goals/drive.rs`, `platform/scheduler/{tick,period,check}.rs`) reads `world.agents.(model, reasoning_effort)` live via `talk::agent`. Updating `PATCH /agents/{agent}` ([`core/src/adapters/serve/settings.rs`](../../core/src/adapters/serve/settings.rs)) or `lina-core agent set` ([`core/src/world/agent.rs`](https://github.com/lina-system/lina/blob/5075d9bb562b6fdd7488013d9ede10d3bce24775/core/src/world/agent.rs)) silently changes the next turn's model and effort with no notice in the conversation.
- **In-turn retries and reopens stay on `talk.turns`.** `setup` in [`core/src/talk/run.rs`](../../core/src/talk/run.rs) reads `turns.model` and `turns.reasoning_effort`, writes them into the dynamic per-turn head via `prompt::setup` ([`core/src/application/sessions/prompt.rs`](../../core/src/application/sessions/prompt.rs)), passes them to `open`, and forwards them to detached subagents. `resume` reopens a fresh engine with the same `self.setup.model` and `self.setup.effort`.
- **`context_window` is read live.** `SETUP` in [`core/src/talk/run.rs`](../../core/src/talk/run.rs), `TRIGGER` in [`core/src/talk/compact.rs`](../../core/src/talk/compact.rs), and `wake_turn` in [`core/src/goals/session.rs`](../../core/src/goals/session.rs) read `world.agents.context_window` instead of a window tied to the turn's model.
- **Rate-limit reset wakes silently cancel on settings drift.** `awaiting::reset` in [`core/src/talk/awaiting.rs`](../../core/src/talk/awaiting.rs) checks whether the failed turn's `model` and `reasoning_effort` still match live `world.agents`. If either changed before `resets_at`, it returns `Ok(None)` without firing or notifying the person.
- **No main-conversation fallback on unavailability.** `Retries` in [`core/src/talk/run.rs`](../../core/src/talk/run.rs) retries the same model for transient failures (`429`, `408`, `5xx`, connection loss, within `WAITS = [2s, 4s]`) or once without images on non-`too_long` `4xx` responses containing images. Otherwise the turn fails as `Cause::Refused`, `Cause::Unreachable`, or `Cause::Limit` ([`core/src/talk/failure.rs`](../../core/src/talk/failure.rs)). `failure::answered` drops the provider error body (keeping only status and character count), so conversation failures do not currently separate `model_not_found` from other `4xx` refusals. By contrast, worker relays classify `SORTED_CODES` (`model_not_found`, `account_limit`, `content_filter`) in [`core/src/platform/models/model/magpie.rs`](https://github.com/lina-system/lina/blob/5075d9bb562b6fdd7488013d9ede10d3bce24775/core/src/platform/models/model/magpie.rs), and direct subagent parts use explicit `route.fallback` with a `retry` frame (`reason: "unavailable"`) in [`agent-runtime/lina/parts.ts`](https://github.com/lina-system/lina/blob/5075d9bb562b6fdd7488013d9ede10d3bce24775/agent-runtime/lina/parts.ts).
- **Post-hoc cache-break reporting only.** `GET /api/lina/usage/cache-breaks` classifies a rewrite of at least `4,096` prefix tokens as `model_switch` when `previous.model != current.model` ([`core/src/platform/models/model/cache.rs`](https://github.com/lina-system/lina/blob/5075d9bb562b6fdd7488013d9ede10d3bce24775/core/src/platform/models/model/cache.rs)), provided the gateway reported full `prompt_cache` counts. No conversation-visible switch event exists.
- **Persona is stored and edited separately.** `world.agents.persona` is rejected by `PATCH /agents/{agent}` ([`core/src/adapters/serve/settings.rs`](../../core/src/adapters/serve/settings.rs)) and edited only via `lina-core agent set --persona`. `talk.conversations.system_prompt` freezes `persona` at creation and re-renders it on compaction (`talk/compact.rs`), after `model::CACHE_LIFE` (`3600 s`, [`core/src/platform/models/model.rs`](https://github.com/lina-system/lina/blob/5075d9bb562b6fdd7488013d9ede10d3bce24775/core/src/platform/models/model.rs)) idle (`talk::keep_prompt`), or on stale briefing (`refresh_prompt_if_stale` / `goals/session::keep_rules`). `Model: {model}. Reasoning effort: {effort}.` is NOT in `talk.conversations.system_prompt`; it lives in the per-turn `say.notes` head.
- **Per-goal model choice (`#951`) is separate.** `wake_turn` in [`core/src/goals/session.rs`](../../core/src/goals/session.rs) reads `settings::goal_model(tx)` (`GET/PATCH /api/lina/settings/models/uses`) on each goal wake turn; `goals/end.rs` notices in the `app` conversation call `talk::queue_turn` directly and follow the agent row. `limit_holds` in [`core/src/goals/drive.rs`](../../core/src/goals/drive.rs) scopes a goal's known rate-limit wait to the model that hit it, so changing `model_uses.goal` lifts that wait on the next wake.
  - Adjacent observation: when an unanswered `Key::Question` card times out inside a goal conversation, [`core/src/goals/drive.rs`](../../core/src/goals/drive.rs) calls `talk::queue` directly with the question's `conversation` instead of `session::admit_wake`, bypassing `settings::goal_model(tx)`.
- **Worker resume precedent.** [`core/src/adapters/serve/node/model.rs`](../../core/src/adapters/serve/node/model.rs) pins a resuming worker run to `STARTED_ON` (the model of its first `worker` row in `public.model_calls`), even if `world.agents.model` changed while waiting on a limit. `reasoning_effort`, however, is still read live from `world.agents`.
- **Cache lifetime (`#128`) is orthogonal.** Issue `#128` records that the chat route `/v1/chat/completions` currently drops `cache_control.ttl` on the pay-per-token gateway lane (while an alternate lane already applies the long cache life automatically), leaving `#128` waiting on gateway support. `model::CACHE_LIFE` (`3600 s`) governs cold tool-result trimming ([`core/src/talk/cold.rs`](../../core/src/talk/cold.rs)) and idle prompt re-renders (`talk::keep_prompt`), not model identity.

## 2. Options Considered and Six-Event Comparison

Four candidate boundaries for when an `app` conversation may change model:

- **Option A — Turn-only pin (status quo):** guarantees stability only within one turn. Rejected because any `PATCH /agents/{agent}` silently flips the next turn mid-conversation, drops pending `awaiting::reset` wakes, and triggers silent `model_switch` cache breaks.
- **Option B — Permanent pin with no switch path:** locks `talk.conversations` to its first model forever. Rejected because LINA currently allows only one `app` conversation per agent (`conversations_one_app`), so users could neither adopt a newer model nor recover from a retired model.
- **Option C — Cache-expiry pin:** keeps the model only while the provider cache is warm (`model::CACHE_LIFE`), then follows `world.agents` after an idle gap. Rejected because it ties model identity to gateway TTL plumbing (`#128`), behaves differently across gateway lanes, and causes unannounced switches whenever a person returns after a pause.
- **Option D — Conversation pin with explicit transition boundaries (chosen):** pins `(model, reasoning_effort)` on each `app` conversation when its first turn is queued, keeps that pair across settings changes, compaction, restarts, and automatic/scheduled turns inside that conversation, never falls back silently when unavailable, and ends the pin only on an explicit owner switch or a new conversation.

| Event | Today (`84c943d20`) | Option D (chosen) |
| --- | --- | --- |
| **Settings change mid-conversation** (`PATCH /agents/{agent}` or `agent set`) | Queued/running turns keep their `talk.turns` copy; the next ordinary turn silently switches to the new `world.agents` value. Pending `awaiting::reset` wakes silently stop firing. | Updates the agent's default for **new** conversations (and goals with `model_uses.goal = null`) only. The active `app` conversation keeps its pinned `(model, reasoning_effort)` until an explicit switch or new conversation. Clients may show a non-blocking notice that a newer default exists. |
| **Compaction** | `talk/compact.rs` summarizes history and re-renders `system_prompt`; `talk.turns` still reads live `world.agents` on the next turn. | Does **not** end the guarantee. Compaction stays within the same conversation and keeps its pinned `(model, reasoning_effort)`. `context_window` must align with the pinned model rather than drifting with `world.agents`. |
| **Restart** (`talk.recover_turns()`) | Running/queued non-routine turns become `interrupted`; preserved `talk.turns` rows keep their saved copy, but the next turn reads `world.agents` live. | Does **not** end the guarantee. Because the pin is persisted in PostgreSQL on `talk.conversations` (and copied onto each `talk.turns` row), restarts preserve the pinned pair, including for `awaiting::reset` wakes. |
| **Model becoming unavailable** (`404` / `model_not_found`, unlisted, persistent refusal) | Transient errors retry the same model; other `4xx` fail as `Cause::Refused` with body text discarded. No silent fallback exists on the main conversation. | Does **not** fall back silently. Transient errors keep retrying or waiting on the pinned model. True unavailability fails clearly as unavailable, names the pinned model, and asks the person to choose a switch explicitly. (Subagent `route.fallback` stays explicit and separate.) |
| **Explicit switch by the person** | No per-conversation switch exists; the only lever is changing `world.agents` globally, which affects every future turn without a recorded switch notice. | Ends the old pin **between turns** (never mid-turn) via an explicit owner action. Records an auditable switch boundary in the conversation. Leaves `persona`, `memory`, grants, and unfinished work intact. On a warm cache, notes that the next request rewrites the prefix (`model_switch`) without blocking the choice. |
| **New conversation** | Not supported for `app` conversations (`conversations_one_app` enforces one per agent). Goal conversations already create one row per goal. | Starts with a fresh pin initialized from the current `world.agents.(model, reasoning_effort)` without altering any prior conversation. Requires either relaxing `conversations_one_app` or shipping an explicit switch action alongside the pin. |

Routine turns, goal-end notices (`goals/end.rs`), and unanswered-question timeout notes that land inside an `app` conversation follow that conversation's pin, so background turns never cause an unannounced switch or prefix rewrite inside the chat.

## 3. Boundaries: Model Switch, Persona, Goal Choice, Subagents, and Cache Life

| Concern | Owner / storage | Relation to the `app` conversation pin |
| --- | --- | --- |
| **Unannounced model switch** | `world.agents.(model, reasoning_effort)` read live at queue time | Forbidden inside an existing `app` conversation. Even when `persona` stays byte-for-byte identical, switching models silently changes reasoning style, tool behavior, cost, and prompt cache (`cache_breaks` records `model_switch`). |
| **Persona change** | `world.agents.persona` (CLI `agent set --persona`; rejected by `PATCH /agents/{agent}`) | Separate identity setting governed by direct settings / explicit instruction (`docs/ARCHITECTURE.md`). Re-renders into `talk.conversations.system_prompt` at the next render boundary (`keep_prompt`, compaction, or stale briefing) without changing the conversation's pinned `(model, reasoning_effort)`. Conversely, switching the model never alters `persona`, `memory`, grants, approvals, or unfinished work ownership. |
| **Per-goal model choice (`#951`)** | `model_uses.goal` via `GET/PATCH /api/lina/settings/models/uses` | **Preserved unchanged.** Goal conversations open each wake from a fresh digest rather than a long chat transcript, so `goals/session.rs` keeps reading `model_uses.goal` (or `world.agents` default when `null`) at `wake_turn`. Changing `model_uses.goal` affects the next goal wake turn only (never running/queued goal turns and never `app` conversations). |
| **Direct subagent sizes (`#952`)** | `model_uses.subagent.{S,M,L}` | **Preserved unchanged.** Unmapped or omitted sizes inherit the active turn's saved `(model, reasoning_effort)`, so pinning the `app` conversation also keeps omitted-size subagents stable until an explicit switch. |
| **Prompt-cache lifetime (`#128`)** | `model::CACHE_LIFE` (`3600 s`) and gateway TTL lane | Orthogonal cost/trim optimization. Cache expiry governs cold tool-result trimming (`talk/cold.rs`) and idle prompt re-renders (`talk::keep_prompt`), never silent model switching. A warm-cache explicit switch simply pays one `model_switch` rewrite. |

## 4. Decision

Adopt **Option D**:

1. An `app` conversation pins `(model, reasoning_effort)` when its first turn is queued and keeps that pair across settings changes, compaction, restarts, and scheduled/automatic turns inside that conversation.
2. `world.agents.(model, reasoning_effort)` stays the default for new conversations and for goals with `model_uses.goal = null`.
3. True unavailability fails explicitly and names the unavailable model; there is no silent main-conversation fallback.
4. Only an explicit owner switch (taking effect between turns, with a recorded notice) or a new conversation changes the model of an `app` conversation. Because `conversations_one_app` limits each agent to one `app` conversation today, **the explicit switch action must ship together with the conversation pin** so users are never trapped on an old or retired model.
5. `persona` changes and model switches stay strictly separate axes; neither implies or rewrites the other.
6. Per-goal model selection (`#951`) and direct subagent size routing (`#952`) remain unchanged.
7. Cache lifetime (`#128`) remains independent of model pinning.

Exact column names and switch API shapes belong to the implementation PRs rather than this research note. (One constraint to carry forward: switching or resetting a conversation should coordinate with `talk.conversations.session_epoch` only if the action actually resets session history; a pure between-turns model switch keeps the same conversation history and active background work intact.)

## 5. Proposed Follow-Up Implementation Issues (Not Filed Yet)

Per research scope, no GitHub issues are created directly by this PR. Proposed issues and dependency chains:

1. **`feat(talk): pin model and reasoning effort on app conversations with explicit switch boundary`** — persist the conversation pin on `talk.conversations` (backfilling existing `app` rows from their latest turn), resolve all `app` queue paths from the pin instead of live `world.agents`, keep `context_window` aligned with the pinned model, keep `awaiting::reset` firing on the pinned pair when only `world.agents` changed, and ship an owner-only between-turns switch endpoint that records a visible switch notice (without touching `persona`, `memory`, grants, or unfinished work).
   - `Depends on: #2167`
2. **`feat(talk): surface unavailable conversation model cleanly without silent fallback`** — classify `model_not_found` / unlisted model separately from transient `429`/`5xx`/timeout failures while keeping `failure::answered` body redaction intact, name the unavailable pinned model, and direct the person to an explicit switch instead of silently rerouting.
   - `Depends on: #2167`, follow-up 1
3. **`feat(talk): show active conversation model and explicit switch confirmation in apps`** — display the pinned model/effort in chat, show a non-blocking notice when `world.agents` differs from the pin, mention warm-cache rewrite cost (`model_switch`) on explicit switch confirmation, and keep persona edits visually distinct.
   - `Depends on: #2167`, follow-up 1, follow-up 2
4. **`feat(talk): allow starting a new app conversation on the current agent default`** — relax `conversations_one_app` (or add archived/active `app` conversation selection) so a new conversation starts cleanly on the current `world.agents` default without disturbing prior conversations, coordinating with `talk.conversations.session_epoch` where history rotates.
   - `Depends on: #2167`, follow-up 1

Adjacent standalone follow-ups spotted during inspection (not blocking follow-up 1):

5. **`fix(goals): resolve model_uses.goal when an unanswered goal question wakes its conversation`** — route goal-conversation `Key::Question` timeout notes in `core/src/goals/drive.rs` through `session::admit_wake` (or apply `settings::goal_model`) so they follow the `#951` choice instead of reading live `world.agents`.
   - `Depends on: #2167, #951`
6. **`fix(nodes): pin reasoning_effort alongside model on resuming worker runs`** — store or read the first worker call's `reasoning_effort` next to `STARTED_ON` in `core/src/adapters/serve/node/model.rs` so a resumed worker run does not drift in effort after a limit wait.
   - `Depends on: #2167`

## 6. Scope and Verification Limits (`NOT RUN`)

- `NOT RUN: live gateway/model probes (design decision grounded in live code inspection on 84c943d20; #128 gateway TTL facts cited from #128 comments).`
- `NOT RUN: PostgreSQL migrations or runtime tests (no code or schema changes in this PR).`
- `NOT RUN: protected-doc edits (docs/ARCHITECTURE*.md and docs/MANIFESTO*.md untouched).`
- `NOT RUN: filing GitHub issues (listed in Section 5 for coordinator/owner approval).`
