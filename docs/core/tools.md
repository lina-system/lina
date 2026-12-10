# Tools

A turn exposes core host tools (the core runs them itself) and engine tools (file, shell, and search; the engine asks the core before each call, see [engine.md](engine.md#turns-goals-and-subagents)).

## Host tools

`Tools::host` builds the table per turn kind:

| Turn | Host tools |
| --- | --- |
| App conversation | `clarify`, `goal_open`, `goal_tell`, `open`, `remember`, `report`, `routine_set`, `search`, `secrets`, `skill_view`, `skills_list`, `todo_close`, `todo_open`, `work_list` |
| Goal | `goal_set`, `notice`, `open`, `plan`, `report`, `run_note`, `search`, `secrets`, `todo_close`, `todo_open`, `verify`, `work_list` ([goal.md](goal.md#the-tools)) |
| Voice check | card tools (`secrets` only with a vault, [voice.md](voice.md)) |
| Subagent run | `artifact` ([engine.md](engine.md#turns-goals-and-subagents)) |

A `tool_call` runs once and returns JSON. Tools that need the person ask without blocking ([questions.md](questions.md)). Goal tools are detailed in [goal.md](goal.md#the-tools).

## Reference

### `clarify`
Opens one question card and returns `{"asked"}`; the turn ends and the person's answer arrives as a new message ([questions.md](questions.md)). At most 4 choices (<= 8,000 chars each; empty choices dropped; omit for open-ended). Set `recommend` only with real ground (must match a choice; shown first and pre-selected, never auto-applied if unanswered). `judgement: true` marks a judgement to-do ([work.md](work.md)). Question text must be one sentence with no count, fallback threat, or multi-question batching; blank/invalid calls return an error.

### `notice`
Goal sessions only: `notice(line)` writes a `word` notice about the goal ([notices.md](notices.md)) and returns `{"notice_id": "<uuid>"}`. `line` must be one non-empty sentence. Does not create a to-do, card, or chat message.

### `open`
Opens the record named by a `search` `ref`, paged at <= 25,000 chars via `at` / `next`:
- `msg:<uid>`: readable message text, role, date, and grade.
- `sum:<id>`: summary text (`sum`, `depth`, `date`, `grade`); depth 0 renders non-forgotten turn messages/calls, deeper levels expand child summaries.
- `line:<id>` / `page:<slug>`: memory line/page (`state`: `current|replaced|ended|contested`; `sources`, `replaced_by`, `ended_at`, `contested_with`; person pages link `own`/`shared`).
- `external` graded messages/lines omit `text` and return a fenced `external` quote block with source/date/origin.
- `goal:<uuid|title>`, `todo:<uuid>`, `decision:<id>`: shared goals record rows (ambiguous titles return `goals`).
- `file:<run>/<name>`: UTF-8 artifact text from a proven/accepted run (`bytes`, `goal:<uuid>`); accessible only to the goal's agent; large files report Desk location.

### `remember`
App conversations and voice checks only: writes one sentence (`<= 300` chars, person's language) to a memory page (`about`: `person` default or `us`; agent pages do not exist). Source is pinned by the core to the turn's latest non-forgotten user message. Refuses empty/over-length text, redacted secrets, or bad refs. Returns `{"kept": "line:<id>"}`, `{"kept": ..., "known": true}`, `{"similar": {...}, "error": ...}` (requires `replaces` or `keeps`), or `{"error": ...}`. Replaced lines leave search/cards while remaining inspectable via `open`.

### `report`
Takes `title`, `summary` (`<= 280` chars), `body` (Markdown), and `line` (action sentence). Calls `report_save` in the turn's transaction ([point.md](point.md)) and emits the pointing assistant message; goal sessions link the report to the goal. Failed/stopped calls store nothing.

### `search`
Searches the caller's own conversations, shared (`scope = 'agents'`) messages, turn summaries, memory lines/pages (`current` only), and goals rows (`goal`, `todo`, `decision`) using NFC-lowercased word matching + cosine vector fusion (RRF, up to 50 rows total; returns up to 10 by default, `limit <= 50`). Falls back to keyword-only search with `"vector_leg": "missing: ..."` if embedding fails. `external` hits return separately under a fenced `<external-data>` block (`crates/lina-core/src/quoted.rs`).

### `secrets`
Lists, adds, changes, archives, deletes, and shares items in `--secrets <vault>` ([secrets.md](secrets.md), [design/secrets.md](../design/secrets.md)):
- Actions: `list` (`[title]`), `add`, `change`, `archive`, `delete`, `share` (`addresses`, `expires_in`, `once`).
- Field sources: `generate` (32 random alnum), `file` (`path` inside conversation `$TMPDIR`, deleted after write), `text` (`concealed: true` for typed secrets).
- `delete` and `share` always require an approval card (`secret_delete` / `secret_share`); `add`/`change`/`archive` record `permissions.secret_uses` rows (and goal tier-2 decisions/notices in goal turns) without exposing secret values.

### `skill_view` & `skills_list`
- `skills_list`: scans `<LINA_HOME>/profiles/<agent>/skills` (higher priority) then `<LINA_HOME>/skills`, skipping dot/symlink folders, duplicate same-tier names, and roles the agent cannot run (`roles: []` or `disable-model-invocation: true` = user-only). New role-allowed skills are announced once per conversation in a user note (`{"skills": true}`). Goal turns receive library skill folders in their opening note instead of these tools.
- `skill_view`: loads `SKILL.md` (expanding `${HERMES_SKILL_DIR}` and `${HERMES_SESSION_ID}`) or a relative `file_path` inside the skill folder (refusing traversal/symlinks/non-UTF-8). Unset `required_environment_variables` prompt via secret question cards into in-memory shell `env` (never persisted to disk/DB).
