# The work record

Migration `0039_work_record.sql` adds the one work record of the Rust core: goals, their tasks and runs, to-dos and
machines. The tables have no `agent_id` and no row-level security, because every agent reads the same work.

| Table | What it holds |
| --- | --- |
| `work.machines` | one machine that runs tasks: its name, its keeper, the sha256 of its join code and token, and `removed_at` |
| `work.goals` | one goal of an agent, with its own conversation: title, `purpose` (why the person wants the goal, in their terms; null when the goal was opened before that field, and on a linked goal), `area` (null when the goal's files live in the inbox), direction, state `open`, `stopped` or `done`, and `changed_at`, `wake_tries` and `wakes`. A linked goal also has `task_id`, the handed task it carries; one goal for each task |
| `work.tasks` | one task of a goal, numbered `n` in the goal: `purpose` (what it is for, in the person's words; null when the task was planned before that field) and done-when (the check a run is verified by), kind `code` (with a repo) or `other`, brief, the `after` list of tasks it waits for, the `secrets` its run needs ([below](#a-tasks-secrets)), state `planned`, `done` or `dropped`. A task with a `doer` is handed to that agent: it never gets a run, and its linked goal's end makes it `done` ([goal.md](goal.md#a-handed-part)) |
| `work.runs` | one attempt at a task and its state: `queued`, `running`, `checking`, `unverified`, `proven`, `accepted`, `rejected` or `cancelled`. The unique index `runs_one_live` allows one run for each task in the first four states. A `proven` run makes its task `done`. `line` is the sentence the task said while that run was running; null when it said none |
| `work.artifacts` | a file a run produced: name, sha256, size and the forge `repo` and `commit` that hold it once committed ([verify.md](verify.md#files)), and `accepted_at`, when the person accepted it ([desk.md](desk.md#draft-and-final)) |
| `work.todos` | one to-do, what the person does (something they wrote, or a decision, an answer or an approval an agent needs from them), with a keeper agent that reminds them: what, why, a recommendation (empty when the agent gave none), who opened it (`opened_by`, `person` or `agent`), whether it is a judgement, `shown_at` (when it reached the person; null while it is held), state `open` or `done`, the answer and, when the person answered in the chat, the agent's note. The unique index `todos_once` allows one open to-do for each `once_key` |
| `work.decisions` | one decision of a goal: one sentence, or the `data` of a write the core made, who made it (`person`, `agent` or `default`), the tier 1, 2 or 3 of a choice, the to-do it answers, the person's message it cites and its time. `decision_id` is their order; a row never changes |
| `work.secret_uses` | one use or change of a secret by an agent: the action, the item's title and id, the field's label, the vault, and the run or the tool call it was for. Titles, labels and ids only; a row never changes ([below](#the-record-of-secret-uses)) |
| `work.connections` | what the last real read of each vault item found: the vault, the item's title, when, and the error line, null when it worked. One row for each item, replaced by its next read. Titles, times and errors only ([below](#the-record-of-connections)) |
| `work.goal_titles` | one title a goal has left, numbered `n` from 1 in the order it was left. A row never changes |
| `work.area_repos` | one area repository the core still reads after the last goal leaves it (migration `0163_area_repos.sql`). A row is never removed |
| `work.corrections` | a correction the person gave an agent, about a goal or task |
| `work.retros` | what worked and what failed, written when a goal is done |
| `work.routines` | one routine of an agent, a timed prompt, or a job of the core ([routines.md](routines.md#core-jobs)): cron, time zone, state `on`, `off` or `removed` and the next time it is due |
| `work.fires` | one time a routine fired, and the turn it started |
| `work.machine_asks` | one restart or sign-in the owner asked of a machine, open until the machine's runner ends it with one word (migration `0049_app_writes.sql`); its event has the machine's id ([devices.md](devices.md)) |
| `work.run_notes` | one note the goal session left for a running run, handed once to its runner by the next poll that renews the run's claim (migration `0161_run_notes.sql`, [runner.md](runner.md)) |
| `work.notices` | one line an agent tells the person, never a to-do and never a card (migration `0153_work_notices.sql`, [notices.md](notices.md)) |
| `work.pairings` | one device paired with its own app token, pending, paired or removed; the store holds only the sha256 of its code and token (migration `0169_pairings.sql`); its event has the pairing's id ([pairing.md](pairing.md)) |

Rows change only through the functions of `crates/lina-core/src/work.rs`. Each takes the caller's transaction, so a
caller can make several changes and write a message in one commit. Each change first takes the events advisory lock,
then leaves one state for another with one guarded `UPDATE` (or a guarded `INSERT`); from the wrong state it changes
no row and returns false or None. For each row it inserts or moves it appends one event to `memory.events` in the
same transaction: `{source: "work", kind: goal|task|run|todo|machine|routine|notice, id: <the row's uuid>}`; a fire's
event has its routine's id. A change to a goal or to one of its tasks, runs or to-dos also sets the goal's
`changed_at` and resets `wake_tries` to 0. The store holds only the sha256 of a machine's join code and token.

Two views read the record; `lina_app` can select from each:

- `work.goal_stand` gives each goal its `reading`, a `detail` list and `since` (the goal's `changed_at`). The agent has
  the move when a run of the goal is `unverified`, or when nothing is pending: no run is `queued`, `running` or
  `checking`, no to-do of the goal is open, no planned handed task has an open linked goal and no task is ready to
  start. The reading is `done` or `stopped` when the goal is in that state; `not_started` when the goal has no task and
  no wake and the open judgement to-dos are at the ceiling (every open judgement, shown or held; `todos.ceiling`, else
  5); `stuck` when the agent has the move and the
  goal was woken 3 times or more with no change; `running` when the agent has the move; `waiting` otherwise. The detail
  of `not_started` is `judgement to-dos are at the ceiling`; of `running` and `stuck` is what the agent has to do
  (`plan`, `verify: <task>` or `decide what is next`); of `waiting`,
  one line for each pending thing (a to-do's line is its `what`); of `stopped`, the reason. `waits` is the same pending
  things as data. Each names a kind (`running`, `queued`, `checks`, `to_start`, `handed`, `todo`) and the task or
  to-do, plus the machine or doer that line was built from, when it has one.
- `work.goal_retro` gives each goal its retro lines, the person's corrections and each redo (a rejected run or a
  dropped task).

`lina_app` can read, add and change these rows but not delete them. The older singular tables (`work.goal`,
`work.run`, ...) are untouched; they go with the Python work module. `work.corrections` has no writer yet.

Migration `0042_work_items.sql` adds the item read of the work view (lina#1365, design on lina#1099). Goals, tasks
and to-dos gain `line`, the one sentence an agent writes for an item's state; goals and to-dos gain a `due` date;
to-dos gain `options`, the answers they offer, and the check `todos_recommend_is_an_option` refuses a `recommend`
outside a non-empty `options`. Two views serve `lina-core serve`'s reads:

- `work.items` gives one row for each goal, task and to-do: its kind, title, state, detail, `since`, line, agent,
  doer, `on_person` (an open to-do that is shown), its goal, task and conversation, `due`, and `waits`. A goal's state
  is its `work.goal_stand` reading and its `waits` are the stand's. A stuck goal's detail is empty, so the app is not given
  the core's lines for the agent. Any other goal's detail is the stand's. A planned task is `waiting` while an open
  to-do names it, with one `detail` line for each such to-do (its `what`), `running` once it had a run and
  `not_started` before.
  A to-do is `waiting` or `done`, and its `waits` are empty, as are a task's. `GET /api/lina/work/items` filters and
  orders it, and puts a goal's `waits` on `goal.waits`.
- `work.agents` lists every agent that is not deleted, with its id, name (the display name, else the id),
  specialty, `last_message_at`, model and reasoning effort. An agent with no model has null for both.
  `last_message_at` is the Unix epoch seconds of the newest message in the person's conversation with that agent,
  null when there is none. A served agent is a row whose model is set. Person set, refine and `agent_served`
  require that. `memory.agents` forces row-level security, so this view runs with the rights of
  the role that ran migrate, as `memory.recover_turns()` does, and shows those facts only.

The work view's writes (lina#1367) go through the same functions. `todo_open` takes a to-do's `options` and `due`.
`todo_revise` changes a to-do's question, options and recommendation in place and leaves it open, so its id stays.
`line_set` writes the `line` of a goal, task or to-do. `todo_answer` ends an open to-do as the person's: with one of
its options, with free text, or, for `rest`, with its recommendation and that of every other open to-do of its goal
that has one. `rest` never ends a judgement: on one it is refused, and on another to-do it leaves the goal's judgements
open. Each appends one `todo` event for each to-do it ends, and `todo_answer` also a `goal` event for each one
of a goal, whose decision it records.

- `POST /api/lina/work/items` takes `{agent, text, due}` and opens a to-do with no goal, never a judgement. A to-do
  added with no `agent` is kept by `lina_agent`. With neither an agent nor `lina_agent`, the answer is `400 no_agent`
  and nothing is written. It answers `201` with the item, `400 empty_text`, `400 invalid_due`, or `404 unknown_agent`.
- `POST /api/lina/work/items/{id}/answer` takes exactly one of `{option}`, `{text}` and `{rest: "as_recommended"}`.
  It answers `200 {items}` with the to-dos it ended, `400 invalid_answer`, `not_an_option`, `no_recommendation`,
  `judgement` (`rest` on a judgement) or `not_endable` (empty `text` where `todo.endable` is false), `404 unknown_item`,
  or `409 not_open` for an item that is not an open to-do.
- `POST /api/lina/work/items/{id}/reopen` opens again a to-do the person ended (`ended_by` person). Its state goes
  back to `open`, its answer, its note and who ended it are cleared, and the change is one `todo` event. It answers
  the item. A to-do an answer ended (`ended_by` agent) or the core ended (`ended_by` core), and one that is open,
  are `409 not_reopenable` and nothing is written. An id that is not a to-do is `404 unknown_item`.

Ending a to-do (`POST /api/lina/work/items/{id}/answer`) and opening it again follow one rule. Both take the session
token, and neither passes the owner-device gate. With no owner devices set, both are allowed. With owner devices set,
both are allowed from any device that holds the token. The core has no separate edit of a to-do. A message in the
conversation that ends a to-do follows this rule.

Who is told of the person's answer, by the kind of to-do:

| To-do | How the record tells it | Told |
|---|---|---|
| a goal's, opened by its agent or raised by the core | a goal | the goal's session, which the driver wakes ([goal.md](goal.md)) |
| a question's card | `once_key` starts with `question:` | the keeper: in the same commit, a turn of the person's in the conversation that asked, behind any turn of it, with `My answer to "<question>": <answer>` and `The to-do is done. Say nothing about the to-do itself; act on the answer.`, marked `native.answers` ([questions.md](questions.md#the-answer)) |
| one an agent opened with `todo_open` outside a goal | no goal, no `once_key`, `opened_by` agent | the keeper, when the answer is an option or words: the same turn, in the keeper's conversation with the person |
| one the person added | `opened_by` person | nobody |

The person can end a to-do with nothing said when the item read's `todo.endable` is true, and only then. It is true for
the person's own to-do, and for one an agent opened with no choices that is no judgement and no question that became a
to-do (`once_key` starting with `question:`), and that has no goal or whose goal is done or stopped. `{text: ""}`, or
text that is only space, is that tick: the to-do ends with an empty answer. Where `endable` is false the answer is
`400 not_endable` and the words are `this to-do needs an answer`, and nothing is written. A tick of an endable to-do
whose goal is done wakes no session. A tick of a to-do with no goal is not listed in any goal session's digest as an
answer. A tick of one an agent opened outside a goal starts no turn.

A to-do an agent opened with `todo_open` ends by no message because of where it comes (lina#1790). The person ends
it in the to-do view or by their answer on its card, or the agent that keeps it ends it with `todo_close` and source
`this_turn` when the person's message answers it, and the stored answer is then the person's words. Only a question
on a card ends by the person's next message in its conversation
([questions.md](questions.md#the-answer)).

An agent's `todo_close` says in `source` where the answer came from (lina#1756): `this_turn`, the person's message of
this turn answers this to-do; `earlier`, something the person said or chose before; `evidence`, settled with no word of
theirs. Whether a message answers a to-do is a matter of meaning, so the core does not read it from the text. The to-do
ends as the agent's (`ended_by` agent) and the agent's line is its `note`. Only `this_turn` stores the person's latest
message of the turn as the `answer`; a `this_turn` call in a turn that holds no message of theirs is refused with `this
turn holds no message of the person's: say earlier or evidence`. With `earlier` or `evidence` the `answer` stays null
(lina#1689). The item read shows `todo.answered_by` agent, `todo.answer_source`, `todo.note` and `todo.answer`, and a
run's brief lists no answer for a to-do that has none. On a goal the agent's line is the decision, with the person's
words beside it when they are stored. A session that still needs the person's answer asks again in place: `todo_open`
with no `same_as`, no `different` and the `what` of a to-do the agent keeps open, or ended with no answer, that the
agent opened, with no `once_key`, opens no row when that to-do's goal and task each agree with the call's: none on
either side, or the same. That to-do takes the call's `what`, `why`, `recommend`, `material`, options and `due` when the
call gives one (else it keeps its own), and its goal and task when it had none; a judgement call makes it a judgement.
It is open with no answer and no note, and keeps its id and its card. The call answers with its id. A to-do of the same
`what` on another goal or task leaves the call to open a row of its own.

A keeper the core no longer serves hears nothing: the answer ends the to-do and starts no turn.

`todo_open` takes `recommend` only when the agent has real ground for it: it may be left out, and then the item read
has no `recommend`, while `rest` leaves the to-do open as for any to-do with none. Who opened a to-do is its own mark,
`opened_by`: `POST /work/items` writes `person`, and `todo_open` with `own` true writes `person`. A to-do opened with
`own` true, offered only in a conversation with the person, needs no reason, takes no choices, no recommendation and no judgement, is not a goal's task, a named goal is refused, and it is not counted
against the ceiling on new judgement to-dos. A goal's conversation refuses a call that sets `own`. The item read gives `opened_by` `person`, and the to-do view places the row by its due day. `todo_open` otherwise, a goal's ask and a question that lapsed into
a to-do write `agent`. The item read carries `opened_by` beside `answered_by`, and no rule reads the recommendation
to tell the two apart.

An agent that keeps an open to-do with the same choices as a new one does not get a second card by chance: `todo_open`
with options, and neither `same_as` nor `different`, opens nothing and answers with the to-dos it keeps that offer the
same set of options (order and repeats ignored; only those the agent opened, none with a `once_key`, none with no options), oldest first, each
with its id, its `what` and where it is: its goal and task, or the agent's conversation (lina#1645). The agent then
calls again with `same_as` set to one of them, or with `different: true` to open a to-do of its own. A call with no
options opens as it always did. `same_as` is refused unless it names an open to-do of that agent with the same set of
options. When that to-do is of no other goal and on no other task than the call, the one to-do is the goal's: the
call sets its goal and task on it, a judgement call makes it a judgement and no call unmarks one, and no row is
written, so the agent's conversation and the goal's session share one card. So the goal has the person's to-do open, its task
is held, and the answer is the goal's decision and starts no turn in the conversation. When it is of another goal or on
another task, the call opens a to-do of its own with `same_as` set to the group's first to-do, never to one that points
on, so two goals that need the same decision, or two tasks of one goal, keep one row each, each task held by its own,
and one answer ends both. An answer to one to-do ends the other open to-dos of its group, the first and each that points at it, with
the same answer, and each one's opener is told as the table says for its own kind. `rest` ends the group of each
to-do it ends, but no judgement of it. The core ends nothing else on its own guess: to-dos that were never named the
same stay open.

Migration `0116_todo_same_as.sql` adds `work.todos.same_as`, null for the rows that were there.

Migration `0122_todo_opened_by.sql` adds `work.todos.opened_by` (lina#1690): `agent` for the rows with a `once_key` or a
reason, which the person's own never has, `person` for the rest.

Migration `0087_work_linked_goal.sql` adds `work.goals.task_id` for a linked goal (lina#1321), drops `work.parts` and
the conversation kind `part`, which nothing wrote, and reads a planned handed task with an open linked goal as pending,
with the line `<doer>: <title>`; a handed task is never ready. A running run with no machine, the plain subagent's,
reads `running: <title>`. `goal_done` takes the goal's line, and for a linked goal marks its task `done` with that line.
`plan_change` stops the linked goal of a task it drops, and `goal_stop` of a linked goal changes the first goal. `goal_stop` also stops the
linked goals of the planned handed tasks of the goal it stops.

Migration `0091_work_decisions.sql` adds `work.decisions` (lina#1536) in place of the list `work.goals.decided`. It
carries each line of that list over as the agent's and each to-do the person had ended as the person's. `decision_add`
is the one writer: it adds one row for a goal, marks the goal changed and appends a `goal` event. `todo_close` calls it
for a to-do of a goal that the person ended, as the person's, `<what> -> <answer>`, or that an agent ended, as `<what>
-> <note>`, or `<what> -> <note> (the person: <words>)` when the person's words are stored too. An agent's close is the
person's decision, citing their message, only with source `this_turn`, and else the agent's; a to-do the core ends is no
decision. The `plan` tool calls it for each `decided` entry and for the done condition of a handed part. A sentence of
the person from one message that answers no to-do is one decision of a goal (lina#2003): a goal's turn reads only
itself, so a session woken again may record that sentence again, and `decision_add` then adds no row, leaves the goal
unchanged and appends no event. No writer gives
origin `default` yet. When `goal_set` ends a goal, each of its decisions with origin `agent`, tier 3 and a sentence
becomes one judgement to-do that quotes that sentence (lina#1542). The to-do's `once_key` is `decision:<decision_id>`,
so a later end opens no second to-do for it. It offers `keep` and `change`, with `keep` recommended. The person's
answer is a decision of origin `person` that names the to-do. `keep` ends it. `change`, or the person's own words,
also starts one turn in the agent's conversation. A decision below tier 3 opens none. Origin `default` is still not
opened (lina#1543).

Migration `0170_decision_why.sql` adds `work.decisions.why` (lina#1836), what an agent's tier-3 decision rests on.
`plan` takes it as `why` on a tier-3 `decided` entry and refuses a tier-3 entry without it; it keeps none for tiers 1
and 2, and the rows before it hold none. A goal's end gives it to the decision's to-do as the to-do's `why`, so the
item read's `todo.reason` carries it. That item read gives `todo.decision`, the id of the decision the to-do quotes,
for a to-do whose `once_key` is `decision:<decision_id>` and for no other to-do. The `once_key` itself is not given
out.

A `decided` entry of `plan` is the agent's unless it says `by: person` (lina#1858). The person's is stored with origin
`person` and `message_id`, the person's message it cites: `message`, when that is a message of the person to the goal's
agent in the goal's conversation, pointed at the goal, or marked as the one that opened it
([goal.md](goal.md#a-turn-stands-alone)); with `message` left out, the person's latest message of the turn. With no
such message `plan` refuses the call in words, and nothing of it is written. The person's entry keeps no `why` and
opens no to-do at the goal's end. An agent's tier-3 `why` says what the decision rests on and what changes if it is
wrong, in one or two sentences, in the one field; the goal's end gives it to the to-do as its reason, as before. An agent's tier-2 entry is also its notice: `plan` writes the entry's sentence as a
notice of kind `word` about the goal in the same transaction ([notices.md](notices.md)), so the session calls nothing
more for it. No migration: the columns are those of 0091.

Migration `0143_work_decision_data.sql` adds `work.decisions.data` (lina#1669) and lets `sentence` be null: a row
holds exactly one of the two. The model's rows and the person's hold a sentence, as before. The `secrets` tool's
write in a goal's conversation holds its data, as the agent's with tier 2, so the core writes no sentence for the
person ([secrets.md](../design/secrets.md#writes)). The item read gives `data` beside `sentence` on each decision, and
`decided` lists the sentences only. The goal session's digest reads a row of data as its JSON.

Migration `0094_todo_judgement.sql` adds `work.todos.judgement` (lina#1537), false for the rows that were there. A
judgement is a decision on the person's ground: money, people outside, anything that cannot be undone, and what a thing
is. The agent says so when it opens the to-do with `todo_open`, or when it asks a `clarify` question that becomes one
([questions.md](questions.md#the-card)). An approval's to-do is always a judgement: it asks for what
cannot be undone or reaches outside (lina#1610). A to-do the core raises on its own is no judgement, except the one
a goal's end opens for an agent's tier-3 decision. One the person adds is no judgement. The item read shows it as
`todo.judgement`, and the decision row `todo_close` writes for a judgement has tier 3. The daily ceiling on new
judgement to-dos never holds an approval back ([goal.md](goal.md#held-judgements)).

Migration `0162_todo_shown_at.sql` adds `work.todos.shown_at` (lina#1540), set to `created_at` for the rows that were
there, and `work.todos.at_set_time`, false for them. A to-do shown at once has `shown_at` equal to `created_at`. A
held one has null until it is shown. A pass that shows it at a set time sets `at_set_time`, which is what the day's
ceiling counts. `work.items` reads a to-do `on_person` only when it is open and shown. A held to-do is still open, so
it holds its task and its goal waits on it as on any open to-do.

Migration `0165_goal_not_started.sql` replaces `work.goal_stand` and `work.items` (lina#1541). A goal with no task and
no wake reads `not_started` while the open judgement to-dos are at the ceiling. The item keeps that detail. A goal that
already has a task or a wake is unchanged.

Migration `0095_goal_titles.sql` adds `work.goal_titles` (lina#1558). A goal's current title stays `work.goals.title`.
Each title the goal leaves is one row that never changes, and opening a goal writes no row. `goal_rename` is the one
writer. The person renames through `POST /work/items/{id}/title`
([`work-client.yaml`](../api/work-client.yaml)). When the new title differs, it inserts the old title as the next
`n`, sets the goal's title, and appends one `goal` event. The same title again writes nothing.

An open goal's `area` names the repository its files live in. Null means the inbox. An area is one repository name: not empty, not `inbox` or `brain`, with no `.` or `-` at its start and no `/`, `\`, `?`, `#`, `:`, space or control character; any other name is refused (`400 invalid_area`) and is never kept in `work.area_repos`. `goal_area` sets that area or
changes the one the goal already has, and the core then moves the goal's files from the repository they are in to the
new area's repository ([verify.md](verify.md#files)). The person sets it with `POST /work/items/{id}/area`
([`work-client.yaml`](../api/work-client.yaml)) and may name an area no goal has yet. The names `inbox` and
`brain` are refused: `inbox` is where a goal with no area keeps its files, and `brain` is the wiki. The name stays in
`work.area_repos` after the last goal leaves it, and the Desk, removal, backup and the forge move still read that
repository. An agent may only name an area the person already has, and the refusal names them.

Migration `0099_machine_facts.sql` adds `work.machines.facts` (lina#1597), `{}` for the rows that were there, and drops
`work.machines.room`. `machine_seen` stores the facts each poll sends ([runner.md](runner.md)) and appends one
`machine` event when they differ from the stored ones. A machine reads as 0 slots until its next poll.

Migration `0107_goal_waits.sql` adds `waits` to `work.goal_stand` and `work.items` (lina#1611). A stuck goal's item
detail is empty. The stand's detail is unchanged, and that is what the goal's agent is told when it is woken.

Migration `0109_todo_no_awaited.sql` drops `work.todos.awaited` (lina#1628). A pending to-do's line is its `what`.
A goal's `waits` and a to-do item carry no `awaited`.

Migration `0117_todo_note.sql` adds `work.todos.note` (lina#1662), null for the rows that were there. `todo_close`
stores the agent's line as `note`, and the person's words as `answer` only with source `this_turn`. The item read shows
them apart, as `todo.answer` and `todo.note`.

Migration `0138_todo_answer_source.sql` adds `work.todos.answer_source` (lina#1756): `this_turn`, `earlier` or
`evidence`, set exactly when `ended_by` is `agent`. A row an agent had ended gets `this_turn` when it has an `answer`,
and else `evidence`. Reopening or revising a to-do clears it. The item read carries it as `todo.answer_source`, null for
any other to-do.

Migration `0133_task_needs.sql` adds `work.tasks.needs` (lina#1602), `{}` for the rows that were there, which needs
nothing. A task planned with it holds `own`, the planning agent's needs, and `joined`, the needs the match reads.
`joined` is `own` joined with the `needs:` of the task's skills and of the skills those call: the largest `memory` and
the largest `gpu_memory`, every permission, `steady` and `fast_link` when any names them, and one `os` (lina#1603). Such
a task also holds `skills`, the version of the core's skills folder the join read, and a poll joins a queued run's task
again when that version changed ([runner.md](runner.md)). A task that names no skills keeps no version. A row without
`skills` whose task names skills is not joined yet, as is one whose skills the core could not give when it was planned.
The migration also adds `work.machine_has(facts, needs)`, the one match of one needs object: `os` equal, `memory` at
least the need, every permission in `facts.permissions`, and `steady` and `fast_link` true where needed. A need left
out asks nothing. `run_claim`, `run_take` ([runner.md](runner.md)) and the item read's `no_machine`
([`work-client.yaml`](../api/work-client.yaml)) read `machine_can_take` (`crates/lina-core/src/work/run.rs`). It calls
`work.machine_has` with `needs->'joined'` and, when the run names a tool, with that row's needs as well. A run that
names no tool counts a machine only when one of its proven tools has a row with no needs.

The goal session (lina#1080, [goal.md](goal.md)) adds one function and changes one. `goal_resume` also sets `wakes` to
0, so a resumed goal has a fresh budget of wakes. `run_waits` moves a `running` run back to `queued` under its claim,
with no claim or lease, no machine or GPU, the task's own tool in place of the one the machine chose, a `not_before` and a cause: the same row waits, for any machine that can take it, and no new attempt is made. A run whose tool hit
its usage limit waits for the limit's reset with cause `usage limit`. A run whose secrets the backend could not give,
because secrets are off or the backend did not answer, waits 5 minutes with cause `secrets: ...`
([below](#a-tasks-secrets)).

Migration `0160_batch_gpu.sql` adds `work.runs.gpu` (lina#1604): the index on its machine of the GPU a batch run, one
whose task's joined needs have `gpu_memory`, was given; null for every other run. `work.machine_has` now matches
`gpu_memory` against the GPUs the machine offers, busy or not, which is what `no_machine` asks. The migration also adds
`work.gpu_for(facts, needs, free)`: of the machine's GPUs in `free`, the smallest that fits, or null. `run_claim` and
`run_take` take the poll's `free_gpus`, give a batch run only with such a GPU, and the claim writes it on the run and
returns it. A batch run with none keeps its place in the queue. The core does not leave a GPU out of `free` because of
its own rows ([runner.md](runner.md)). The devices read shows a GPU as `busy` while a `running` run of its machine has
it ([`board-client.yaml`](../api/board-client.yaml)).

Migration `0147_run_line.sql` adds `work.runs.line` (lina#1700), null for the rows that were there. `line_set` on a task
writes the new line onto the task's run that is `running`. A later `line_set` does not change a run that is no longer
`running`. The item read lists a task's runs with the first attempt first. Each run's `line` is the line that run kept.
A run that kept none has `line` from what its result says stands, or null when the result has no `stands`.

## A task's secrets

Migration `0134_task_secrets.sql` adds `work.tasks.secrets` (lina#1671,
[secrets.md](../design/secrets.md#a-run)), a JSON list, `[]` for the rows that were there. Each entry names one vault
item the task's run needs: `item`, the item's title, `field`, the field's label, `env`, the variable the tool reads,
and `file`, true when that variable holds the path of a file that holds the value. Names only, never a value.
`plan_change` writes the list, and the claim returns it with the run ([runner.md](runner.md)).

The `plan` tool takes `secrets` on a task it adds ([goal.md](goal.md#the-tools)). It refuses, before the plan changes:

- secrets on a subagent task or a handed part: `the task '<title>' is a subagent or a handed part and takes no
  secrets`;
- an `env` that is empty or holds anything but capital letters, digits and `_`:
  `a secret's env is a variable name of capital letters, digits and _, and '<env>' is not`;
- a title the vault does not answer for. `plan` lists each title once, in plan order, and refuses the first error in
  its own words: secrets off, the backend away, `No item is titled "<title>" in this install's vault.`, or
  `2 items are titled "<title>"`.

A plan that names no secrets asks the vault nothing. The claim reads each title again, since the vault may change
before then.

## The record of connections

Migration `0194_work_connections.sql` adds `work.connections` (lina#1903,
[secrets.md](../design/secrets.md#what-is-recorded)). A row is one vault item: `vault`, `title`, `read_at` and `error`,
which is null when the read worked. `lina_app` may select, insert and update. `connection_read` is the one writer. It
takes the vault, the titles of one real read and its outcome. A success marks every title as worked. A failure that
names one item marks that item only, and any other failure marks every title. A read that arrives out of order does not
replace a newer row. `terminal` writes it in the transaction of its `use` rows, or alone when the read failed, and the
claim writes it under its transaction before it checks the claim, since the vault was read even if the claim was lost.
Secrets off asked no backend and writes nothing. `GET /connections` serves the rows of the vault the core started
with, ordered by title, with no value and nothing taken from one; with secrets off it serves none.

## The record of secret uses

Migration `0118_work_secret_uses.sql` adds `work.secret_uses` (lina#1667,
[secrets.md](../design/secrets.md#what-is-recorded)). A row is one item an agent used or changed: `at`, `agent`,
`action` (`use`, `add`, `change`, `archive`, `delete` or `share`), the `title` the caller gave, the backend's `item` id,
the `field` label of a `use`, `add` or `change`, the `vault`, and `shared_with`, the addresses of a `share`. It names a
`run_id` for a use at a claim, or else the tool call by `conversation_id` and `call_id`, since a call id is unique
within its conversation only. A row holds no value, no hash of a value and no length of a value. `lina_app` may select
and insert; a row never changes.

`secret_use` is the one writer. It takes the agent from the run's goal, or from the call's row, so a call's transaction
is bound to the call's agent; an unknown run or call is an error, and a use that has no row hands no value. It writes no
event and takes no lock, since no screen reads the table. It has two callers, the claim and the `secrets` tool. The
claim calls it for each entry of the task's `secrets`, with the run. It reads the values with `use` after the claim's
commit, then writes the rows under the claim ([runner.md](runner.md)), before the values are handed over. A refused read
writes none. The `secrets` tool calls it for `add`, `change`, `archive`, `delete` and `share`, after the backend
answered: one row for each field of an `add`, one for the field of a `change`, one for an `archive`, and one for a
`delete` or a `share` after the person's yes, a share's with its addresses in `shared_with`, each with the item's id the
backend returned and the call.
