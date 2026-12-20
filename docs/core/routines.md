# Routine results

> Architecture: [Agents](../ARCHITECTURE.md#agents) · [From request to verification](../ARCHITECTURE.md#from-request-to-verification)

A scheduled check and a run started from the automation controls use the same routine tools. Each tool reports on the current run. The core supplies the agent, conversation, and turn. The first failure report wins, and a quiet request never replaces a failure.

| Tool | When to call it | What the person sees |
| --- | --- | --- |
| `routine_no_update {}` | The check finished and has nothing to report. | The conversation and its unread mark stay unchanged, even if the model adds a sentence, the run fails, or the turn is stopped, cut off, or fails afterwards. When the turn ends, the run appears as `quiet` in the automation history only if every other call of the turn returned a result that did not fail. Otherwise it appears as `failed`, and the reason names the first call that failed or had no result. |
| `routine_report_failure {"reason":"The source timed out."}` | The check could not finish. Give a short explanation without private values. | The history shows `failed` and the reason, even when the engine finishes normally or the run asked to finish quietly. A reply remains visible unless the run asked to finish quietly. |

A routine that has news can reply as usual. A person who writes during the check gets a separate turn. A routine's reply does not answer the person's earlier messages: a message that no reply followed is carried by the person's next turn. A quiet request leaves approval requests in place. Work one agent returns to another stays in the linked goal. The agent responsible for the main goal can still report its result.

**Proposed design.** A goal may create a routine and a routine may open a goal. Completing a goal alone neither renews nor cancels the routine. Its own repeat and stop conditions govern the next check. Run registered checks on schedule within their permissions and reassess changed conditions each time. Mood gives no reason to skip or remove a check.

## Monitors

To check a condition on a schedule, pass `condition` to `routine_set` along with the schedule and the action in `prompt`. The agent checks the condition at each scheduled time and on a manual run. It performs the action if the condition holds, reports `quiet` if it does not and reports `failed` if it cannot check. The agent page shows the condition and the next check time. The action stays private.

The scheduler stores the single-line condition in a versioned header of the routine prompt. An update that omits `condition` keeps it. An empty condition turns the monitor back into a routine. Both changes keep the same ID and fire history.

## Scheduled pre-checks

Install a trusted, read-only executable in `$LINA_HOME/routine-checks` on the server. Only the operator should be able to change this directory and its contents. The script runs as the server account. Clearing its environment does not restrict its access to files or the network.

The approved directory can be read-only. On macOS the server creates a temporary hard link in `$LINA_HOME` to the executable it resolved inside the approved directory. It verifies the file identity before launch and removes the link when the check ends. If the file system cannot create the link, for example across volumes, or the identity check fails, the normal agent turn runs.

Set `check_script` in `routine_set`, or use `lina-core routine set <agent> <name> --check-script check-news`. Use one filename of up to 255 ASCII bytes. Start with a letter or digit and use only letters, digits, `.`, `_` and `-`. Omit the field to keep the previous setting. An empty string clears it. The directory itself must be a real directory. Links inside it must resolve to a regular file within it.

Only scheduled runs use this check. Manual runs and test triggers bypass it. The core runs the executable directly with no arguments, no shell wrapper and no input. A script needs a shebang. Its working directory is the approved directory. The core passes only `LINA_ROUTINE_ID` in the environment. Standard output and standard error share a 64 KiB limit. A separate process stops the check group on exit, cancellation, timeout or loss of the core process.

To skip the turn, exit with status 0 and write `{"wakeAgent": false}` as the last non-empty line of standard output. The object must have exactly that boolean field. The core records `skipped_by_check` without opening an engine session, posting a message or sending a notification. A missing executable, error, timeout, excess output or any other answer queues the routine's usual prompt once. Script output never enters the prompt or history.

The scheduler reserves the occurrence before starting the script. Other routines can run while it checks. An edit, pause, resume or removal cancels a pending check. After a restart the core waits for the original 60-second deadline without repeating the script. An expired check queues the turn only if the routine still has the same revision. Once the queue transaction commits, a late check result cannot change the run or its outcome.

## Routine limits

Each agent can keep up to 20 routines, including paused ones. Removing a routine frees a place. Scheduled and manual runs of the same routine share a 15-minute minimum interval. A repeated manual request inside that interval returns the current history. After downtime, the interval starts when the routine runs, even if the scheduled time was earlier.

`routine_set` records the schedule, time zone and prompt in a decision when it creates a routine. Undoing that decision pauses the original routine by ID. Creation opens no card. An action that needs approval still asks when the routine attempts it.

It remains open when voluntary activity becomes a registered routine, who may change a user-defined routine and which pending runs or related goals a stop affects beyond the [scheduled pre-check](#scheduled-pre-checks).

## Run history

`GET /agents/{agent}/automations` returns the ten most recent runs of each routine in `fires`. Each entry keeps `slot`, `missed` and `at`. Only a run that queued a turn includes `turn`. A reported result or a skipped check adds `outcome`. Only `failed` adds `reason`. If a turn queued after a pre-check fails without a report or quiet request, its history shows a generic failure. Older runs and runs with no result omit both fields. A missing result does not establish success.

The scheduler keeps these results in `public.fires`. The engine records whether the turn itself finished, failed, or stopped separately. An engine failure can leave a partial reply in the execution record. That text does not count as a new message.
