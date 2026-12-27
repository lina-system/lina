# Routine results

> Architecture: [Agents](../ARCHITECTURE.md#agents) · [From request to verification](../ARCHITECTURE.md#from-request-to-verification)

A scheduled check and a run started from the automation controls use the same routine tools. Each tool reports on the current run. The core supplies the agent, conversation, and turn. The first failure report wins, and a quiet request never replaces a failure.

| Tool | When to call it | What the person sees |
| --- | --- | --- |
| `routine_no_update {}` | The check finished and has nothing to report. | The conversation and its unread mark stay unchanged, even if the model adds a sentence, the run fails, or the turn is stopped, cut off, or fails afterwards. When the turn ends, the run appears as `quiet` in the automation history only if every other call of the turn returned a result that did not fail. Otherwise it appears as `failed`, and the reason names the first call that failed or had no result. |
| `routine_report_failure {"reason":"The source timed out."}` | The check could not finish. Give a short explanation without private values. | The history shows `failed` and the reason, even when the engine finishes normally or the run asked to finish quietly. A reply remains visible unless the run asked to finish quietly. |

A routine that has news can reply as usual. A person who writes during the check gets a separate turn. A routine's reply does not answer the person's earlier messages: a message that no reply followed is carried by the person's next turn. A quiet request leaves approval requests in place. The agent can look up why a due time failed with [`recorded_failure`](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/talk.md#what-was-recorded-about-a-failure). Work one agent returns to another stays in the linked goal. The agent responsible for the main goal can still report its result.

**Proposed design.** A goal may create a routine and a routine may open a goal. Completing a goal alone neither renews nor cancels the routine. Its own repeat and stop conditions govern the next check. The other way round, [stopping the routine](#what-a-stop-covers) stops the goals it opened. Run registered checks on schedule within their permissions and reassess changed conditions each time. Mood gives no reason to skip or remove a check.

## Monitors

To check a condition on a schedule, pass `condition` to `routine_set` along with the schedule and the action in `prompt`. The agent checks the condition at each scheduled time and on a manual run. It performs the action if the condition holds, reports `quiet` if it does not and reports `failed` if it cannot check. The agent page shows the condition and the next check time. The action stays private.

The scheduler stores the single-line condition in a versioned header of the routine prompt. An update that omits `condition` keeps it. An empty condition turns the monitor back into a routine. Both changes keep the same ID and fire history.

The model judges a `condition` on every check that no [pre-check](#scheduled-pre-checks) skips, so each of those checks costs a turn. For a check without a model that opens work only when something is wrong, use a [standing duty](goals.md#standing-duties).

For a one-shot threshold monitor that tells once and ends, pass `kind: "monitor"` to `routine_set` with `reason`, `measure`, `direction` (`above`, `below`, `at_least`, `at_most`), finite `threshold`, `unit`, `deadline`, `cron`, `zone`, and optional `prompt`. Its state in `public.routines` moves from `watching` to `crossed` or `ended`. Each check runs as a turn of the agent with its tools. Call `monitor_report_reading` with the verified numeric value (and a short evidence note when no tool call in the turn read the source); the core evaluates the threshold itself and refuses readings with no evidence or after a failed tool call in the same turn. A reading that does not cross keeps the monitor `watching` and asks for a quiet finish (`routine_no_update` rules apply). A crossing moves the monitor to `crossed` and posts one `monitor` card in its original conversation; a second crossing or a reading after `ended` posts nothing, and a later `routine_report_failure` in the same turn cannot overwrite a crossing. An unreadable check calls `routine_report_failure` and never crosses.

After downtime, the tick ends expired monitors (`deadline <= now`) before queuing checks, cancels pending pre-checks on expired monitors, and queues at most one turn for the latest due slot of a live monitor. The recovery row in `public.fires` records `missed`, `gap_from`, and `gap_to`; later readings never erase that gap.

## Follow-ups

To look again once at a later time, pass `kind: "follow_up"` to `routine_set` with a future `at` timestamp, `zone`, `prompt`, and optional `target_kind` (`goal` or `todo`) and `target_id`. Past times and `cron` / `check_script` / `condition` / monitor fields are refused. A follow-up keeps state `waiting` until its due time, then moves to `fired` or `dropped`.

When a follow-up is due (including an overdue one after downtime), the tick locks events and compares any linked target's closure time (`state = 'done'`) with the original due time in the same transaction. A target closed at or before the due time (or no longer present) moves the follow-up to `dropped` with `follow_up_decision = 'target_closed'` and queues no turn. Otherwise, the tick moves the follow-up to `fired`, inserts its `public.fires` row, and queues one turn in the original conversation atomically. Racing ticks and restarts after commit never fire it twice, and later retries preserve the recorded decision.

## Scheduled pre-checks

Install a trusted, read-only executable in `$LINA_HOME/routine-checks` on the server. Only the operator should be able to change this directory and its contents. The script runs as the server account. Clearing its environment does not restrict its access to files or the network.

The approved directory can be read-only. On macOS the server creates a temporary hard link in `$LINA_HOME` to the executable it resolved inside the approved directory. It verifies the file identity before launch and removes the link when the check ends. If the file system cannot create the link, for example across volumes, or the identity check fails, the normal agent turn runs.

Set `check_script` in `routine_set`, or use `lina-core routine set <agent> <name> --check-script check-news`. Use one filename of up to 255 ASCII bytes. Start with a letter or digit and use only letters, digits, `.`, `_` and `-`. Omit the field to keep the previous setting. An empty string clears it. The directory itself must be a real directory. Links inside it must resolve to a regular file within it.

Only scheduled runs use this check. Manual runs and test triggers bypass it. The core runs the executable directly with no arguments, no shell wrapper and no input. A script needs a shebang. Its working directory is the approved directory. The core passes only `LINA_ROUTINE_ID` in the environment. Standard output and standard error share a 64 KiB limit. A separate process stops the check group on exit, cancellation, timeout or loss of the core process.

To skip the turn, exit with status 0 and write `{"wakeAgent": false}` as the last non-empty line of standard output. The object must have exactly that boolean field. The core records `skipped_by_check` without opening an engine session, posting a message or sending a notification. A missing executable, error, timeout, excess output or any other answer queues the routine's usual prompt once. Script output never enters the prompt or history.

The scheduler reserves the occurrence before starting the script. Other routines can run while it checks. An edit, pause, resume or removal cancels a pending check. After a restart the core waits for the original 60-second deadline without repeating the script. An expired check queues the turn only if the routine still has the same revision. Once the queue transaction commits, a late check result cannot change the run or its outcome.

## Built-in read-only checks

A routine can use a built-in read-only check (`builtin_check` in `routine_set`, or `--builtin-check count|state:<goal|todo>:<uuid>|deadline[:<goal|todo>:<uuid>]` in `lina-core routine set`) to finish a scheduled time without a model turn or an engine session. The check cannot be combined with `check_script` or `condition`, follows the same `on`/`off` state and 15-minute spacing, and performs only read-only store queries with nothing on the approval floor.

- `count` reports the agent's open to-do count.
- `state` reports the state and title of a goal or to-do visible to the agent.
- `deadline` reports a target item's deadline relative to the routine's time zone, or the agent's earliest open deadline and overdue count.

The core stores the spec in a versioned header (`\u{1e}lina-check-v1 `) of `public.routines.prompt`. At each due slot (and on a manual run), the core evaluates the check in the same transaction that claims the schedule, records `dispatch = 'reported'` and `outcome = 'reported'` with no `turn_id` in `public.fires`, writes one fixed core-worded line through `talk.notices` and `public.outgoing` (`kind = 'report'`, `purpose = 'answer'`, deterministic `once_key`), and posts the same line in the routine's conversation. Custom `check_script` output is never passed to the person as text.

When the model gateway is unavailable, a built-in check still reports once without touching any provider. A routine that needs a model is recorded as `outcome = 'failed'` with its cause (for example, `Missed: model gateway unavailable.`), and the core writes one line through `talk.notices` and `public.outgoing` (`kind = 'notice'`, `failed_or_stopped_run = true`, deterministic `once_key`). No second model provider is used to work around the outage.

## Routine limits

Each agent can keep up to 20 active routines, monitors, or follow-ups, including paused routines. Terminal monitors (`crossed`, `ended`), terminal follow-ups (`fired`, `dropped`), and removed rows do not count toward the limit. Removing a row frees its name. Scheduled and manual runs of the same routine or monitor share a 15-minute minimum interval. A repeated manual request inside that interval returns the current history. After downtime, the interval starts when the routine runs, even if the scheduled time was earlier.

`routine_set` records the schedule, time zone and prompt in a decision when it creates a routine. Undoing that decision pauses the original routine by ID. Creation opens no card. An action that needs approval still asks when the routine attempts it.

### What a stop covers

The owner decided on 2026-12-28 that pausing or removing a routine stops three things together:

1. its future schedule;
2. its runs that are still waiting to start;
3. the goals that the routine opened and that are still open.

**Only part of this is built.** `routine_move` in `core/src/platform/scheduler/routine.rs` ends the schedule and cancels a pending [pre-check](#scheduled-pre-checks). It leaves a turn that is already queued and the goals the routine opened. A goal's row does not name the routine that opened it, so that link has to be recorded first. A goal stopped this way follows the [rules of any stopped goal](goals.md), and an outward act whose outcome is unknown is still checked before it is repeated.

It remains open when voluntary activity becomes a registered routine and who may change a user-defined routine.

## Contact rhythm of a room (lina#62)

`lina-core messages rhythm <room> [--weeks 12] [--session-gap-hours 6]` prints JSON for a routine that compares a relationship with its usual rhythm. It reads the store with `LINA_STORE_OWNER_DSN` ([`core/src/memory/rhythm.rs`](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/core/src/memory/rhythm.rs)). `<room>` is `room:<id>`, the room's key, `<channel>:<key>` or its name. A room held with one person is summed with that person's other such rooms only when the owner confirmed the accounts as one person ([roster](channels.md#identity-linking-roster)).

- The latest seven days are compared with blocks of seven days counted back from seven days ago. Only whole weeks since the first message count when fewer than `--weeks` have passed.
- `p25`, `median` and `p75` are linearly interpolated. `latest_flag` is `low` below `p25` and `high` above `p75 + 5`. It is `not_judged` with fewer than 8 weeks or a `p75` of 0.
- A message more than `--session-gap-hours` after the one before it opens a conversation. `openers` counts who sent it. The last message before the window is looked at too, so a conversation already running there is not opened again. The messages of a person's summed rooms are merged by time before they are split into conversations.
- A week that overlaps a recorded stop of a day or more has the coverage `gap`. An outside channel is stopped while none of its machines has a good pass. Passes do not name the account they read, so one good machine counts for the whole outside channel. `gaps_left_out` leaves those weeks out and does not judge a latest week with a gap. `gaps_counted` counts every week as it is stored.

`channels.passes` and `channels.silences` hold the latest stop and the last told silence only. Every other week has the coverage `not_known`, which is no proof that the outside channel was read. Of a silence that has ended, only the first day is known to have had no good pass, so the later weeks of a long one are `not_known` and stay in `gaps_left_out`. A stop that has ended is marked only when its silence was told, and none is told while any machine of the outside channel is held. A hold that was lifted and read again leaves no record of its length. When no machine ever had a good pass, a stop starts at the oldest failure still stored, and each machine keeps only its latest. A gap says that no good pass was recorded, not that messages are missing: a reader can fetch them later.

The numbers have not been compared with those of the routine's earlier script, which is not in the repository.

## Run history

`GET /agents/{agent}/automations` returns the ten most recent runs of each routine in `fires`. Each entry keeps `slot`, `missed` and `at`. Only a run that queued a turn includes `turn`. A reported result or a skipped check adds `outcome`. Only `failed` adds `reason`. If a turn queued after a pre-check fails without a report or quiet request, its history shows a generic failure. Older runs and runs with no result omit both fields. A missing result does not establish success.

The scheduler keeps these results in `public.fires`. The engine records whether the turn itself finished, failed, or stopped separately. An engine failure can leave a partial reply in the execution record. That text does not count as a new message.
