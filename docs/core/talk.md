# Talk

`0034_core_turns.sql` adds `talk.conversations` (`kind`: `app|goal|part`, partial unique index on `app` per agent), `talk.turns` (`queued|running|complete|failed|interrupted`, unique `running` per conversation), and `talk.messages.turn_id`. All talk queries run under `Store::scoped` (`--cors-origin` sets CORS).

## How a turn is stored

- **System prompt**: built at conversation creation (`library/base/*.md` in order: `how-lina-works.md`, `talking-to-the-person.md`, `cards-and-questions.md` -> briefing -> agent name/specialty -> persona -> `goal.md` for goals) and frozen until compaction, rule change on goal turn, or a pause exceeding `CACHE_LIFE` (1 hour). Every base text character count is pinned by test in `crates/lina-core/src/prompt.rs`.
- **Steer / Queue / Stop**: turns serialize per conversation (`--engine`, [engine.md](engine.md)). Incoming messages steer (`delivery: steered`) unless `"after_this": true` (`delivery: queued`). Failures preserve user messages and store reason/limit metadata (`lina-core turn failure <id>`). Replies split on `[next]` (plus blank lines outside code/lists/tables/headings on `app` turns, `crates/lina-core/src/talk/split.rs`).
- **History**: `GET /api/lina/agents/{agent}/talk` (and item-talk `GET /goals/items/{id}/talk`) hides internal rows (`digest`, `native.note`, `native.ended`) and includes active `reply` chunks, `point` cards, and call `questions`. `native.answers` messages fold into their card; regular chat messages only close a `clarify` card.

## The briefing

Built by `crates/lina-core/src/memory/briefing.rs` in `Store::scoped`:
1. `## The person's fixed rules` (`conduct`, scope `all` + `agent`, `<= 4,000` chars).
2. `## The person` (marked `owner` Desk file up to `4,500` chars + `current`/`contested` `owner`/`agent`/confirmed-`external` lines, `<= 6,000` chars).
3. `## You and the person` (agent's private person page compiled truth `<= 1,200` chars + newest lines, `<= 2,000` chars).

## Model calls, images & references

- Every model invocation records telemetry (no text) in `public.model_calls` tagged by `purpose` (`turn`, `goal_turn`, `summary`, `extraction`, `promotion`, `consolidation`, `person`, `sentence`, `subagent`, `comparison`) and summed by `GET /api/lina/usage/agents`.
- **Images**: `<= 20 MiB` total `data:image/*;base64,...` (`413 image_too_large`, `400 invalid_image`, max 4,000 chars message text).
- **References**: expands up to 16 `@file:<path>` (inside agent workdir, respecting `.env`/credential deny rules, UTF-8, redacted) and `@url:<https?>` (20s timeout) tokens into `--- Attached Context ---`, capped at half the agent's `context_window` (`413 references_too_large`).

## The stop path

`POST /api/lina/agents/{agent}/talk/stop` answers `204` immediately, aborts the running engine turn and queued turns as `interrupted`, emits `tool.failed` + `run.cancelled` + `done`, and recovers crashed `running` turns on startup via `talk.recover_turns()` ([lock.md](lock.md)).
