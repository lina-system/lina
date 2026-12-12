# Goals, driver loop, and run verification

> Architecture: [Core domains](../../ARCHITECTURE.md#core-domains), [Work, knowledge, and client contract](../../ARCHITECTURE.md#work-knowledge-and-client-contract)

Goals and tasks live in the `goals` schema (`crates/lina-core/src/goals.rs`, shared across agents without agent RLS; see [docs/api/goals.yaml](../api/goals.yaml) and [docs/api/platform.yaml](../api/platform.yaml)). Every committed state change appends an event to `public.events`.

## Model cost per goal

Run `lina-core goal receipt <goal-id>` with `LINA_STORE_DSN` set to the application connection string. The command prints the same JSON object as `goal.receipt` in `GET /goals/items` and `GET /goals/items/{id}`.

The receipt sums `public.model_calls` for every run of the goal and every turn in its conversation. Each call counts once, including summaries and subagent calls. A linked goal has its own receipt. Paid tools and budget estimates are separate.

- `tokens` includes calls without a price. The receipt uses `total_tokens` first. Otherwise, it adds the reported input and output. `prompt_tokens` already includes cache reads and writes. Only when both totals are absent does the receipt add reported cache counts separately. A missing breakdown leaves the split unknown.
- `cost` sums the prices reported in `usage.cost`. A total is `null` when no call reports that measure. An explicit zero stays zero.
- When `at_least` is true, read the cost as a lower bound. For example, if one run costs 2 and a second has no price, the goal cost is at least 2.
- `missing_price` lists runs or turns with an unpriced call. `missing_sessions` lists those with no call record. Both lists use run IDs or turn IDs.
- `failed_calls` counts failed requests. `missing_tokens` lists runs or turns with incomplete token counts on a successful call. If a call names missing counters in `usage.missing_tokens`, the receipt lists its run or turn ID even when it has a partial total. An input count of zero still contributes zero if the output is unknown.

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
- **A card at the gate**, an approval card or a matching of people's accounts (`linking`), ends only on the person's own answer on it (lina#134). The agent's `todo_close` refuses to end one, from any source, and an empty answer on a matching is refused with `400 not_endable`: its pairs are answered with `lina-core roster answer`. Such a to-do stays on the agent's list of open to-dos at the start of each turn (`LIVE_TODOS` in `crates/lina-core/src/goals/session.rs`).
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

## Run verification (`RESULT.md`)

`verify::drive` (`crates/lina-core/src/goals/verify.rs`) verifies `checking` runs at startup, on `POST /api/lina/node/runs/{run}/end`, and every 10s via guarded `run_check` transitions:

- **`RESULT.md` format.** Required header lines `result` (`done|blocked`), `stands`, and `next`; optional `title`, `artifacts`, and `needs`; followed by a blank line and notes.
- **`result: blocked`** marks the run `unverified` (`cause: <end>: the run says it is blocked[, needs <needs>]`).
- **`TaskKind::Code`.** `blocked` transitions here; `done` waits on Forge checks.
- **`TaskKind::Other`.** Non-`"exit"` ending, non-zero exit code, or missing/unparseable `RESULT.md` -> `unverified`. `done` with a missing artifact upload -> `rejected`. `done` with all artifacts uploaded -> `proven` (marking the task `done` atomically).
- **Forge commit.** `crates/lina-core/src/forge.rs` commits `proven`/`accepted` non-code artifacts to `<goal id>/<name>` on the goal's `area` repo (or `inbox`), storing files above 8 MiB as `lina-large-file 1` pointers ([storage.md](storage.md)). `goals::goal_area` moves files byte-for-byte when a goal changes area.
