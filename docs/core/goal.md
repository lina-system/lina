# The goal session

A goal owns a dedicated `goal` conversation whose turns plan and verify work without performing execution directly (`crates/lina-core/src/{goal,drive}.rs`).

## Opening & turn anatomy

- `goal_open` creates the goal conversation, freezes the briefing + `goal.md`, inserts the goal row + single card in the opening chat (`running` / `plan`, or `not_started` when open judgement to-dos hit ceiling), and records optional `area`.
- Goal turns start empty (`compress` never runs) with `[LINA goal]` digest first (`goal_stand`, decisions, tasks/runs, proven machine tools, open/answered to-dos, last 8 chat history messages, untold owner messages, `Why you are woken: <why>`), followed by any appended `[LINA note]` (`work_list` / goal diffs; `watch_agent` receives every agent's goals).

## The driver (`drive::pass`) & limits

Runs on startup, commit events, and 10s tick (`--goal-driver off` disables in tests):
1. Verify `checking` runs ([verify.md](verify.md)), then release due held judgements ([Held judgements](#held-judgements)).
2. For each `open`/`stopped` goal in order:
   - **Agent**: skip if unserved.
   - **Words**: wake (uncounted) on untold owner messages (unless last `tries = 3` wakes all failed) or newly answered goal to-dos.
   - **Limits**: reaching `runs = 40` or `wakes = 60` stops the goal and opens a `limit:<goal>` to-do (`continue`/`stop`, `continue` recommended).
   - **Follow-up**: core-rejected non-`lost` run with no open to-do queues `1` auto-retry (`<= attempts = 3`).
   - **Start**: queue ready `planned` tasks (deps done, no open to-do) while active runs `< live = 3`.
   - **Wake**: wake when `reading == running`.
   - **Stuck**: 3 consecutive wakes with no record change sets `stuck` and opens a `stuck:<goal>` to-do (`change`/`stop`, `change` recommended).

Rule 3/7 to-do sentences and notice texts run one voice-checked model call outside the pass lock.

## Held judgements

`todo_open` holds non-urgent goal `judgement` to-dos when the goal still has active work (`shown_at = NULL`, `tasks` stay parked), releasing up to the daily ceiling at configured `settings` times or immediately once the goal has no other pending work.

## A handed part

`plan` with `agent` hands a non-`code` task to another agent by atomically opening a linked `goals.goals` (`task_id`), posting its card in the taker's conversation, setting the handing goal `waiting`, propagating linked goal `done`/`stopped` transitions back on commit, and cascading parent stops.

## The tools

All run inside one agent transaction and return JSON (`{"error": ...}` on refusal). Task numbers `n` identify tasks; descriptions are in [tools.md](tools.md).

- **`goal_open`**: `title`, `purpose`, `direction`, `area`.
- **`goal_tell`**: attaches owner's latest message `native.ref` to a non-done goal.
- **`plan`**: `add` tasks (`title`, `purpose`, `done_when`, `kind`, `repo`, `base`, `brief`, `skills`, `tool`, `agent`, `after`, `needs`, `secrets`), `drop`, `decided` (`said`, `tier`, `why` required on agent tier 3, `by: agent|person`, `message`; tier 2 emits a `word` notice), and `line`.
- **`verify`**: `task`, `verdict` (`accept|reject|retry`), `note`, `brief`, `line` (`retry` enforces `attempts`/`live`).
- **`run_note`**: delivers a message into a `notes`-capable running tool via stdin (`runner.md`).
- **`report`**: writes a finish report linked to the goal ([tools.md#report](tools.md#report)).
- **`goal_set`**: rename (`title`), move `area`, `stopped`, `open`, or `done` (`line`, `worked`, `failed`; emits `decision:<id>` judgement to-dos for agent tier-3 decisions).
- **`todo_open` / `todo_close` / `work_list` / `search` / `open` / `secrets` / `notice`**: [goals.md](goals.md) and [tools.md](tools.md).

## Telling the end & what the person sees

Goal completion (`done` or non-person `stopped` within 24h, except linked goals) queues one app conversation `[LINA goal]` summary turn pointing to verified files/reports. Every chat item renders live from `goals.items` (`tasks_verified / tasks_planned`).
