# The work record

Migration `0039_work_record.sql` adds the one work record of the Rust core: goals, their tasks and runs, waits and
machines. The tables have no `agent_id` and no row-level security, because every agent reads the same work.

| Table | What it holds |
| --- | --- |
| `work.machines` | one machine that runs tasks: its name, its keeper, the sha256 of its join code and token, and `removed_at` |
| `work.goals` | one goal of an owner, with its own conversation: title, direction, state `open`, `stopped` or `done`, and `changed_at`, `wake_tries` and `wakes` |
| `work.tasks` | one task of a goal, numbered `n` in the goal: done-when, kind `code` (with a repo) or `other`, brief, optional reviewer, the `after` list of tasks it waits for, state `planned`, `done` or `dropped` |
| `work.parts` | the conversation of an agent that takes part in a goal it does not own |
| `work.runs` | one attempt at a task and its state: `queued`, `running`, `checking`, `reviewing`, `unjudged`, `proven`, `accepted`, `rejected` or `cancelled`. The unique index `runs_one_live` allows one run for each task in the first five states |
| `work.artifacts` | a file a run produced: name, sha256 and size |
| `work.waits` | one thing an agent waits for, mostly from the person: what, why, a recommendation, state `open` or `done` and the answer. The unique index `waits_once` allows one open wait for each `once_key` |
| `work.corrections` | a correction the person gave an agent, about a goal or task |
| `work.retros` | what worked and what failed, written when a goal is done |
| `work.schedules` | one scheduled prompt of an agent: cron, time zone, state `on` or `off` and the next time it is due |
| `work.fires` | one time a schedule fired, and the turn it started |
| `work.machine_asks` | one restart or sign-in the owner asked of a machine, open until the machine's runner ends it with one word (migration `0049_app_writes.sql`); its event has the machine's id ([devices.md](devices.md)) |

Rows change only through the functions of `crates/lina-core/src/work.rs`. Each takes the caller's transaction, so a
caller can make several changes and write a message in one commit. Each change first takes the events advisory lock,
then leaves one state for another with one guarded `UPDATE` (or a guarded `INSERT`); from the wrong state it changes
no row and returns false or None. For each row it inserts or moves it appends one event to `memory.events` in the
same transaction: `{source: "work", kind: goal|task|run|wait|machine|schedule, id: <the row's uuid>}`; a fire's
event has its schedule's id. A change to a goal or to one of its tasks, runs or waits also sets the goal's
`changed_at` and resets `wake_tries` to 0. The store holds only the sha256 of a machine's join code and token.

Three views read the record; `lina_app` can select from each:

- `work.goal_stand` gives each goal its `reading`, a `detail` list and `since` (the goal's `changed_at`). The owner
  has the move when a run of the goal is `unjudged`, or when nothing is pending: no run is `queued`, `running`,
  `checking` or `reviewing`, no wait of the goal is open and no task is ready to start. The reading is `done` or
  `stopped` when the goal is in that state; `stuck` when the owner has the move and the goal was woken 3 times or
  more with no change; `running` when the owner has the move; `waiting` otherwise. The detail of `running` and
  `stuck` is what the owner has to do (`plan`, `judge: <task>` or `decide what is next`); of `waiting`, one line for
  each pending thing; of `stopped`, the reason.
- `work.person_waits` lists every open wait, by keeper, then by the time it was opened.
- `work.goal_retro` gives each goal its retro lines, the person's corrections and each redo (a rejected run or a
  dropped task).

`lina_app` can read, add and change these rows but not delete them. The older singular tables (`work.goal`,
`work.run`, ...) are untouched; they go with the Python work module. `work.artifacts`, `work.corrections` and
`work.parts` have no writer yet.

Migration `0042_work_items.sql` adds the item read of the work view (lina#1365, design on lina#1099). Goals, tasks
and waits gain `line`, the one sentence an agent writes for an item's state; goals and waits gain a `due` date; waits
gain `options`, the answers they offer, and the check `waits_recommend_is_an_option` refuses a `recommend` outside a
non-empty `options`. Two views serve `lina-core serve`'s reads:

- `work.items` gives one row for each goal, task and wait: its kind, title, state, detail, `since`, line, owner,
  doer, `on_person` (an open wait), its goal, task and conversation, and `due`. A goal's state is its
  `work.goal_stand` reading; a planned task is `waiting` while an open wait names it, with one `detail` line for
  each such wait, `running` once it had a run and `not_started` before; a wait is `waiting` or `done`.
  `GET /api/lina/work/items` filters and orders it.
- `work.agents` gives the id, name (the display name, else the id), specialty and reviewer flag of each agent with a
  model that is not deleted. `memory.agents` forces row-level security, so this view runs with the rights of the
  role that ran migrate, as `memory.recover_turns()` does, and shows those four facts only.

The work view's writes (lina#1367) go through the same functions. `wait_open` takes a wait's `options` and `due`.
`wait_revise` changes a wait's question, options and recommendation in place and leaves it open, so its id stays.
`line_set` writes the `line` of a goal, task or wait. `wait_answer` ends an open wait as the person's: with one of its
options, with free text, or, for `rest`, with its recommendation and that of every other open wait of its goal that
has one. Each appends one `wait` event for each wait it ends.

- `POST /api/lina/work/items` takes `{agent, text, due}` and opens a wait with no goal, kept by that agent. It
  answers `201` with the item, `400 empty_text` or `invalid_due`, or `404 unknown_agent`.
- `POST /api/lina/work/items/{id}/answer` takes exactly one of `{option}`, `{text}` and `{rest: "as_recommended"}`.
  It answers `200 {items}` with the waits it ended, `400 invalid_answer`, `not_an_option` or `no_recommendation`,
  `404 unknown_item`, or `409 not_open` for an item that is not an open wait.

The goal session (lina#1080, [goal.md](goal.md)) adds two functions and changes one. `goal_decide` appends lines to
the `decided` list of an open goal. `goal_resume` also sets `wakes` to 0, so a resumed goal has a fresh budget of
wakes. `run_limited` moves a `running` run back to `queued` under its claim, with no claim or lease, `not_before` the
time its tool's usage limit resets and cause `usage limit`: the same row waits for the reset, and no new attempt is
made.
