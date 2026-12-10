# Notices

One-line informational entries in `talk.notices` (`0153_work_notices.sql`, `crates/lina-core/src/talk/notice.rs`) — never a to-do, card, or goal state change.

## Kinds & writers

- `word`: written directly by [`notice`](tools.md#notice) or tier-2 `plan` decisions in goal turns.
- `secret_write`: written by [`secrets`](tools.md#secrets) mutations inside goal turns (`{action, title, vault, fields|restorable}`).
- `tool_failing`: newly broken tool reported on machine poll (`{machine, tools: [{tool, kind, exit_code, since}]}`).
- `channel_failing` / `channel_silent`: emitted by `drive::pass` via `memory.channel_notices_due` for enabled channels (`channels.<name>` = `true`).

## The agent's sentence

After each driver pass (`--goal-driver off` skips), `notices_owed` claims owed notices (`sentence IS NULL`), sets `sentence = ''`, and runs one off-lock request in the target language/script (goal title or newest owner message; falling back to template wording on empty/failed replies; no retries).

## HTTP API & Events (`docs/api/goals-client.yaml`)

- `GET /api/lina/notices[?before=<uuid>]`: newest 100 notices plus total `unread` count (with localized fallback strings when `sentence` is empty).
- `POST /api/lina/notices/{id}/read` & `POST /api/lina/notices/read` (`{"through": "<uuid>"}`): marks read and emits `{source: "work", kind: "notice", id}` once per update.
