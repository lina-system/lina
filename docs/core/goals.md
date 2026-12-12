# Goals, driver loop, and run verification

> Architecture: [Core domains](../../ARCHITECTURE.md#core-domains), [Work, knowledge, and client contract](../../ARCHITECTURE.md#work-knowledge-and-client-contract)

Goals and tasks live in the `goals` schema (`crates/lina-core/src/goals.rs`, shared across agents without agent RLS; see [docs/api/goals.yaml](../api/goals.yaml) and [docs/api/platform.yaml](../api/platform.yaml)). Every committed state change appends an event to `public.events`.

## Goal sessions and the driver loop

A goal owns a dedicated `goal` session (`crates/lina-core/src/goals/{goal,drive}.rs`) that plans tasks, reviews outcomes, and writes reports without executing work directly. Each goal wake opens an empty `lina-engine` session with a fresh `[LINA goal]` status digest (`goal_stand`, decisions, tasks/runs, proven node tools, open/answered to-dos, recent owner chat context, and `Why you are woken`).

`drive::pass` runs at startup, on commit events, and on a 10s tick (`--goal-driver off` disables it in tests):
1. Verify `checking` runs, end each question whose wait is over with its recommendation (see [Questions nobody answers](#questions-nobody-answers)), and release due held judgements.
2. For each `open` or `stopped` goal:
   - **Owner input:** wake (uncounted) on untold owner messages (unless the last `tries = 3` wakes failed) or newly answered goal to-dos.
   - **Limits:** hitting `runs = 40` or `wakes = 60` stops the goal and opens a `limit:<goal>` to-do (`continue`/`stop`, `continue` recommended).
   - **Auto-retry:** a core-rejected non-`lost` run with no open to-do queues one automatic retry up to `attempts = 3`.
   - **Start tasks:** queue ready `planned` tasks (dependencies done, no open to-do) while active runs `< live = 3`.
   - **Wake:** wake the goal session when `reading == running`.
   - **Stuck:** `3` consecutive wakes with no record change mark the goal `stuck` and open a `stuck:<goal>` to-do (`change`/`stop`, `change` recommended).

A goal session does a short look-up itself with a `task` call, which starts a subagent held to reads like the session. Longer work is a task planned as a run on a machine. `plan` refuses a task with the tool `subagent`. Migration `0217` ended the runs and dropped the unstarted tasks of that tool that an older core left.

## Questions nobody answers

Every question an agent asks outside the gate carries a recommendation (lina#112). `clarify` refuses a question without one, and `todo_open` refuses a decision with options without one, judgements included. A to-do that asks the person to do something and offers no options needs none. When nobody answers, the work goes on with the recommendation:

| Where it was asked | Wait (`goals.todos.auto_at`) | When nobody answers | Record |
| --- | --- | --- | --- |
| A goal's session (`todo_open`) | none | The call's result carries `go_on_with`, the recommendation; the to-do stays open and its card stays answerable, and it does not wait on the person (below). | A `goals.decisions` row with origin `default`. |
| A conversation (`clarify`, `todo_open`) | `LINA_QUESTION_WAIT_SECS` (300 by default), counted from when the card is shown, or the person's next message, whichever comes first | `drive::pass` (or the next message) ends the to-do with `ended_by = 'core'` and the recommendation as its answer, and the agent gets a turn that says so. The card stays answerable. | On a goal, a `goals.decisions` row with origin `default`; otherwise the to-do alone. |
| An approval card, or a matching of people's accounts (`linking`) | never | The question waits for the person; the store refuses an `auto_at` on it (`todos_gated_wait`). | None. |

- **The next message.** A clarification card is answered by a message sent as a reply to it, or one whose whole text is one of its options by label or number when no other open card has that option. Any other next message ends the wait: the question goes ahead on its recommendation, and the turn of that message is told so, to follow the message if it means another answer.
- **An approval card** ends only on its own `approve` or `reject` (lina#772). The next message leaves it open, whatever it says and whichever card it replies to, and words typed on the card are refused with `400 not_an_option`. Only `approve` grants the call.
- **One card at a time.** A conversation shows one open clarification card at a time; a second is held (`shown_at IS NULL`) and shown when the first ends, its wait starting then.
- **What waits on the person.** A goal's question that went ahead holds nothing, so it is not among what waits on the person (lina#787): its item reads `on_person: false` while `goals.went_ahead` holds for it, a judgement included. It is not in `GET /goals/items?on_person=true`, it is not counted or pushed, and a push already shown for it is closed once. In the whole list it is read with its agent's other open items, and `?agent=<its agent>` holds it; no other row moves. It is still open: its card, the history and the answer route are unchanged, and an answer that replaces the default ends it. An approval card and a matching of accounts never go ahead, so they wait as before.
- **A later answer** that differs from the default ends or reopens the question with the person's answer and reaches the session that went ahead as a new turn. On a goal the decision row of that answer says `corrects the default: <recommendation>` in `why`; without a goal the to-do's `note` says it.
- **Restarts.** A due question is ended once: the core ends only open to-dos, so a pass after a restart finds it done.
- Judgements go ahead like other questions; their other rules stay (held until shown, left out of "all the rest as recommended"). Core-opened to-dos (`limit:`, `stuck:`, `decision:`) carry no wait.

## Questions already answered

A question the person already answered is not asked again (lina#766). The core compares the text up to case, spacing and end punctuation, and the choices as a set:

- `clarify`: the same question in the same conversation, by its key (the same call) or by its text and choices, that the person answered (`ended_by = 'person'`). The call's result is `answered`, their answer, with a note; no card opens and no row of the call's question is written.
- `todo_open`: the same decision with options that the same agent asked on the same goal, or, outside goals, in the same conversation, and the person answered. A to-do outside goals records the conversation it was asked in (`goals.todos.asked_in`); a to-do asked again from another conversation, a to-do the person opened, and a row from before the column have none, and their answers are never given back. The result is the earlier to-do's id with `answered`; no to-do opens.

Never answered from the record: a `todo_open` the agent marks as another decision (`different: true`), a judgement, a question about an act (its yes grants the act only from the card, lina#610), a secret's question, an approval card and a matching of people's accounts. These ask each time. An answer by default (`ended_by = 'core'`) is not the person's answer and does not count; the person's later answer on that card corrects it (lina#112) and counts. When the same question was answered more than once, the latest answer counts. A reworded question is not caught here; the agent's briefing and memory are meant to avoid it.

## Held judgements and linked goals

- **Held judgements.** Non-urgent goal `judgement` to-dos stay held (`shown_at IS NULL`, dependent tasks parked) while the goal still has active work, releasing up to the daily ceiling (`todos.ceiling`) at configured times (`todos.times`) or immediately once no other work remains.
- **Linked goals (agent delegation).** Planning a non-`code` task with `agent` atomically opens a linked `goals.goals` row (`task_id`) owned by that agent, posts its card in the taking agent's conversation, sets the parent goal `waiting`, propagates `done`/`stopped` back on commit, and stops linked goals when the parent stops.
- **Completion notice.** When a non-linked goal reaches `done` (or non-owner `stopped` within 24h), the core queues one conversation summary turn linking verified Desk files and reports. A core with a Forge queues it only once every proven or accepted run of the goal has its files committed to the Desk, so the turn never points at a file the Desk lacks; while a commit keeps failing the end is held and the `desk_failing` notice ([storage.md](storage.md)) says the files are not saved yet. An end held past the 24h is told within 24h of the commit that saved its last file (`goals.artifacts.committed_at`), whether a commit failed first or the core was stopped. A core without a Forge has no Desk to wait for and queues the turn at once.

## A run's branch on the person's Mac

The person works on the same code from their own Mac (lina#600). LINA runs nothing there: the client shows a command and the person runs it with their own Git access.

- **Opening a run's branch.** Each run of a code task carries `branch`: the task's `repository`, the run's branch `name`, the `head` it pushed last and `open_command`. The core makes the command from names it made itself and never puts the repository's address in it: run in the person's clone, `git fetch origin <name> && git worktree add --detach ../lina-<first 8 of the id> <head>` opens that commit in a new folder beside the clone with a detached HEAD. No local branch, other folder or uncommitted change is touched, nothing is written to the remote, and the run goes on. A repository whose text could carry a sign-in (a user or password in the URL, a query or a fragment) or is not one line reads `null`, and then nothing is offered to copy; `open_command` is also `null` until a run pushed. A task that is not code has `branch: null`.
- **One branch name per holder.** A run pushes only to the branch it was queued with: `lina/<task id>` first, `lina/<task id>-<n>` after the person took the task over `n - 1` times (`goals.tasks.branch_n` counts them, `goals.runs.branch_n` keeps each run's). A run's name never changes. Every take-over gives the person a new name, so a write of an earlier run that lands late, from a node killed mid-push or a slow remote, reaches only that run's own branch, never the person's. The `head` a run reports is an origin ref the node read after a push or a clone, never a local commit.
- **Taking it over.** `POST /goals/items/{id}/take-over` (owner device) sets `branch_holder: owner` and gives the person `owner_branch`: its `name`, `start`, `unconfirmed` and `start_command`. `start` is the last commit a run of the branch they took reported pushed, or the commit they handed that branch back at when none did. Before each push the node tells the core the commit it pushes (`goals.runs.pushing`), and the core cannot read origin, so a push origin took after the node's last report is known only as that commit: `unconfirmed` is the one the last run was let to push and never reported. `start_command`, run in the person's clone, fetches the branch they took and makes theirs at `unconfirmed` when that branch on origin holds it and at `start` otherwise, in a new folder beside the clone (`git worktree add -b <name> ../lina-<first 8>-<n>`), and writes nothing to the remote. So a push origin took before the take-over is where the person starts even when its report never came, and a write the core never let through, such as one that lands after the take-over, is never. Every live run of the task is cancelled (`cause: the person took the branch over`): a running one is told to stop and its claim answers `409` to its end report, its uploads and its push check, and a run being checked or waiting for a verdict gets neither, so no verdict marks the task done under the person. While the person holds the branch no run is queued for the task, by the driver, the agent or the core, and the goal reads `waiting` with `the person holds the branch: <task>` (wait kind `owner`).
- **Handing it back.** The person pushes their branch (`git push origin <name>`), then `POST /goals/items/{id}/hand-back` with `head`, the commit they pushed it at (`git rev-parse HEAD`; `400 invalid_head` unless 40 or 64 hex digits), queues one run started by the person (`started_by: person`) with the task's brief, on that branch. The branch stays theirs until that run's node cloned origin and found the branch at exactly `head`: only then is it `branch_holder: run` again, with `start` at `head`. A branch of that name on origin at any other commit, one someone else made there or one `head` would fast-forward from, is not taken for theirs: the run's set-up fails (`cause: the branch was not on origin at the commit the person handed it back at`, and its log names the branch and the commit), it never starts from another commit, the person still holds the branch, and they push and hand it back again.
- **What the core cannot know.** Whether origin took `unconfirmed` is read only in the person's clone, when the start command runs: a push the core let through before the take-over that reaches origin after the person ran it is on the earlier branch only (`git log origin/<earlier name>`). The person's own pushes are read only by the run of a hand-back, so a hand-back with a `head` that is not on their branch leaves the branch with them.

## Run verification (`RESULT.md`)

`verify::drive` (`crates/lina-core/src/goals/verify.rs`) verifies `checking` runs at startup, on `POST /api/lina/node/runs/{run}/end`, and every 10s via guarded `run_check` transitions:

- **`RESULT.md` format.** Required header lines `result` (`done|blocked`), `stands`, and `next`; optional `title`, `artifacts`, and `needs`; followed by a blank line and notes.
- **`result: blocked`** marks the run `unverified` (`cause: <end>: the run says it is blocked[, needs <needs>]`).
- **`TaskKind::Code`.** `blocked` transitions here; `done` waits on Forge checks.
- **`TaskKind::Other`.** Non-`"exit"` ending, non-zero exit code, or missing/unparseable `RESULT.md` -> `unverified`. `done` with a missing artifact upload -> `rejected`. `done` with all artifacts uploaded -> `proven` (marking the task `done` atomically).
- **Forge commit.** `crates/lina-core/src/forge.rs` commits `proven`/`accepted` non-code artifacts to `<goal id>/<name>` on the goal's `area` repo (or `inbox`), storing files above 8 MiB as `lina-large-file 1` pointers ([storage.md](storage.md)). `goals::goal_area` moves files byte-for-byte when a goal changes area.
