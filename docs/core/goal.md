# The goal session

A goal has its own conversation, of kind `goal`, and a session in it that drives the goal's tasks through runs
(lina#1080, build 3 design on lina#1306). The session plans and judges; it never does the work itself. A task is done
only by facts the core checked ([judge.md](judge.md)). No migration: every decision is read from rows of the work
record ([work.md](work.md)) and of `memory.messages`. `crates/lina-core/src/goal.rs` joins the record to the turns,
and `crates/lina-core/src/drive.rs` holds the rules that need no model turn.

## Opening a goal

The agent opens a goal from its app conversation with `goal_open`. One transaction inserts the goal's conversation,
whose system prompt is the base text, then the fixed goal section (`crates/lina-core/src/goal.md`, the same for every
agent), then the agent's name, field and persona, and the goal row. No card is written at open: the one card of a goal
in the person's chat is written when it is done. The goal then reads `running` with the detail `plan`, and the driver
wakes its session.

## A turn stands alone

A request of a goal turn is the system prompt and the rows of that turn only. Its first message, labelled
`[LINA goal]` with speaker `gateway`, is the digest the core renders from the rows when it admits the turn: the title
and direction; the reading of `work.goal_stand` with its detail lines; the decided lines and each answered to-do of
the goal; the tasks in order with their done condition, state and runs (a judged run on one line, a live or unjudged
run with its whole memo); the open to-dos with their ids; the runs and wakes used; the last eight messages the
conversation's history shows; and what the person said about the goal that was not yet told. It ends with
`Why you are woken: <why>`. So everything the session must keep goes into the record through its tools, and a
request only appends to the one before it within the turn.

A message the person writes in the goal's conversation (`POST /api/lina/work/items/{item_id}/talk` on the goal or one
of its items) opens a turn there: the digest first, woken because the person wrote, then the person's message, which
points at the item. The history of that conversation (`GET` on the same path) never shows a digest or a note row.

## What the person said elsewhere

A message of the person in the app conversation points at a goal when it carries `native.ref = {kind: item, id:
<goal>}`: the item talk path stores it so, and `goal_tell` sets it on the person's latest message of the turn. Such
words reach the goal's session once. The digest or the note that renders them sets `native.told` on the row in the
same transaction, so no later turn reads them again.

## The one appended note

Right before each request of a turn, after the steering messages are taken ([talk.md](talk.md)), the core may store
one `user` row in the running turn, labelled `[LINA note]` with speaker `gateway` and `native.note` set:

- In a goal turn, the person's untold words about the goal.
- In an app turn, the line of each goal of the agent whose line changed since the conversation's last note:
  `<title> (goal <id>): <state> - <detail>`, then the goal's own line. The note keeps the lines it showed in
  `native.note.goals`, and the next step compares with them. A goal that is done drops out after one last line.

No change, no row. An agent with no goal never gets a note, so its requests stay as they were. A note is a stored row
of the turn, so a later request carries it unchanged and the cached prefix stays. The history does not show it.

## The driver

`drive::pass` runs when `lina-core serve` starts, after each commit that appended an event, and at least every 10
seconds. It first judges every `checking` run ([judge.md](judge.md)). Then it reads each goal that is `open` or
`stopped`, oldest first, and applies the rules in order in one transaction of the goal's owner. Every action is
guarded by state, so a second pass over the same rows changes nothing, and no rule calls the model. An error in one
goal's transaction is reported and the pass goes on with the next goal.

| Rule | When | Action |
| --- | --- | --- |
| 1. Owner | the core does not serve the goal's owner | skip the goal |
| 2. Words | no turn of the goal's conversation is queued or running, and the person's words about it are untold, or the goal is stopped and the person answered a to-do of it since its session's last turn | admit a wake that counts no wake; it is the only rule a stopped goal gets, so the person's word can resume it |
| 3. Limits | the goal's runs since it last opened reach `runs`, or its wakes reach `wakes` | stop the goal and open one to-do for the person (`limit:<goal>`) with its card |
| 4. Follow-up | a planned task's latest run was rejected by the core for a cause other than `lost` | queue one follow-up run whose brief adds the rejection's cause and memo, within `follow_ups` and `attempts` |
| 5. Start | a task is ready: planned, never run, every `after` task done, no open to-do names it | queue its first run, in task order, while the goal has fewer than `live` runs queued or running |
| 6. Wake | the goal reads `running` and no turn of its conversation is queued or running | count a wake and admit a turn whose why is the reading's detail |
| 7. Stuck | the goal reads `stuck` and no turn of its conversation is queued or running | open one to-do for the person (`stuck:<goal>`) with its card |

| Limit | Value | Counts |
| --- | --- | --- |
| `live` | 3 | runs of one goal queued or running at once |
| `attempts` | 3 | runs of one task whose cause is not `lost` |
| `follow_ups` | 1 | runs the core queues by itself after its own rejection, since the last run it did not queue |
| `runs` | 40 | runs of one goal since it last opened |
| `wakes` | 60 | wakes of one goal's session; resuming the goal starts a fresh count |

A run's brief is the task's brief, or a retry's, then the person's answers on the task, then for a follow-up the
rejection's cause and the run's memo. A run lost with its machine is queued again by the lease rule
([runner.md](runner.md)), not here. A wake is admitted in the same transaction as its count.

## What reads stuck

`work.goal_stand` reads `stuck` when the owner has the move and the session was woken three times with no change to
the goal. A failed turn checks nothing and changes nothing, so it counts. The third wake reads `stuck` while its turn
runs, and only its end shows whether it changed nothing, so rule 7 waits for that end. It then asks the person, with
the error of the latest failed turn of the goal's conversation as the reason, or `three wakes changed nothing`. A
to-do the core raises does not reset the count. While it is open the goal reads `waiting` on the person, or still
`stuck` when a run waits for the session's verdict, and it is not woken. The answer changes the goal, which resets
the count, and rule 6 wakes the session again.

## A usage limit

A runner whose tool stopped on its usage limit ends the run with `limit_until` ([runner.md](runner.md)). The same run
goes back to `queued` with no claim, not before that time, with the cause `usage limit`. It is not judged, and no new
attempt is made. It still counts toward `live`, and the goal reads `waiting`.

## The tools

Which tools a turn is offered depends on its conversation's kind, decided when the turn starts.

| Kind | Tools |
| --- | --- |
| `app` | every tool of [tools.md](tools.md), and `goal_open`, `goal_tell`, `wait_close` and `wait_open` |
| `goal` | `goal_set`, `judge`, `plan`, `wait_close` and `wait_open` only: no file, terminal, MCP or schedule tool |

Each runs in one transaction of its agent, so the record's change and its messages commit together. A refusal is an
`{"error": ...}` result the model can act on. Tasks are named by their number `n` in the goal, never by id.

| Tool | Takes | Does |
| --- | --- | --- |
| `goal_open` | `title`, `direction` | opens a goal with its conversation, as above |
| `goal_tell` | `goal` | points the person's latest message of the turn at a goal of this agent that is not done; writes no message |
| `plan` | `add` tasks (`title`, `done_when`, `kind`, `repo`, `base`, `brief`, `tool`, `after`), `drop` (`task`, `why`), `decided`, `line` | changes the plan, the decided lines and the goal's line; a change of tasks writes a `Plan: <title>` report in the goal's conversation |
| `judge` | `task`, `verdict` (`accept`, `reject` or `retry`), `note`, `brief`, `line` | gives the task's unjudged run its verdict; an accept writes the task's card in the owner's app conversation; a retry queues a new run within `attempts` |
| `goal_set` | `state` (`stopped`, `open` or `done`), `why`, `summary`, `worked`, `failed` | stops, resumes or ends the goal |
| `wait_open` | `what`, `why`, `recommend`, `options`, `due`, `material`, and `task` in a goal turn | opens a to-do for the person, kept by this agent, and its card in the agent's app conversation |
| `wait_close` | `todo`, `answer` | ends an open to-do kept by this agent |

A to-do needs `what`, `why` and `recommend`, and a `recommend` outside non-empty `options` is refused.

## Done

`goal_set` with `done` is refused while a task is planned or a run has no verdict, and the refusal names each. When it
is taken, one transaction ends the goal with its retro, writes the goal's card in the owner's app conversation and a
`Goal done: <title>` report in the goal's conversation with the summary and the lists of what worked and what failed.
