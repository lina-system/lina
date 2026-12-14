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

A goal carries its expected line (lina#1080): one concrete example of what done looks like, with real figures or names from the request. The goal session sets it with `plan`'s `expected` when it first plans, and replaces it the same way when the person corrects what done looks like; the line it replaces stays as a row of `goals.goal_expected`, and the same line again writes nothing. The line is `goals.goals.expected` and appears in the item's `goal.expected` and in every digest of the goal session, as `Expected: <line>` under the direction. A goal whose session has not set it and a part handed to another agent have none.

A follow-up brief quotes the previous run's result. The goal digest quotes each unverified result. Each quote names the run, marks every line with `> ` and escapes any `<external-data>` tags in the result. A one-line summary keeps the run reference and the quote marks. The digest counts the entire quote toward its size limit.

The digest caps decisions at 12 KiB, tasks with their runs at 16 KiB, and unverified results at 20 KiB. Each section includes its heading and notice in that limit. The oldest items shrink to one line first. If the lines still exceed the limit, the oldest drop out. The notice counts both and tells the goal session how to read the original. Use `open` with a decision reference or search for an omitted decision. Use `plan` with `read` set to a task number to page through that task and its results in the current goal. Pass `next` as `at` to continue. A read cannot change the plan.

At two bytes per token, the system prompt and wake message share half the context window. The digest keeps the direction, recent messages and other uncapped lines, then divides the space left among the three sections. Short sections give their unused space to longer ones. Each main request of the turn records the digest length, section sizes and extra bytes removed for the window in [the call ledger](../store.md) (lina#585).

A plan change names the goal turn that saved it, in its own transaction: `goals.tasks.added_turn`, `goals.tasks.dropped_turn` and `goals.decisions.turn_id` (migration 0231, lina#827). What a turn saved is read from those, never from its words or its call results, so a turn that ended before it finished either saved a change, with its id, or did not. Its other calls are known only by their `talk.tool_calls` rows: one that ended `unknown`, whose result was never kept, or that returned an error (a tool may change something outside before it fails), may or may not have changed something; a `plan` that returned an error saved nothing, its change being one transaction. A turn stored before migration 0231 (`talk.turns.changes_named` false) left its plan changes naming no turn: its plan calls count among those whose changes are not known, never as calls that changed nothing. As the turn starts, a note (`talk::attempts::note`, after the words told to it are stored) lists, for the earlier attempts at the instruction the turn reads, what each saved, that nothing was saved, or that a call may or may not have run; and, for the conversation's turns since its last finished one that ended before they finished, the same. An earlier attempt reads the same instruction: the message the turn reads, the messages it retries (`native.retry_of`, set only by the client) and the messages that retry those, and each goal turn such a message was told to (`native.told`, and `native.tried` for the turns it was told to before). Words alike in two messages link nothing. In a turn with earlier attempts, `plan` adds no task an attempt saved under the same title, whatever became of it since, and records no decision an attempt saved in the same words; its result lists what it kept. A model that asks for the change again in a turn with no earlier attempt, such as a new message the client did not link, makes it again.

`drive::pass` runs at startup, on commit events, and on a 10s tick (`--goal-driver off` disables it in tests):
1. Verify `checking` runs, end each question whose wait is over with its recommendation (see [Questions nobody answers](#questions-nobody-answers)), and release due held judgements.
2. For each `open` or `stopped` goal:
   - **Owner input:** wake (uncounted) on untold owner messages (unless the last `tries = 3` wakes failed) or newly answered goal to-dos.
   - **Limits.** At 40 runs, 60 wakes or 30 model requests in a goal turn or worker session, the core gives the agent one final turn to report what it finished and what remains. The agent reads the goal digest and writes the record in its answer. The core refuses tool calls and allows at most three model requests for the report. It stops the goal and passes the record, token count and known costs to the agent that reports back to the person. A missing price stays unknown. No question opens. The person can ask to resume the goal.
   - **Auto-retry:** a core-rejected non-`lost` run with no open to-do queues one automatic retry up to `attempts = 3`. A `lost` run whose next run was held for the person's words on its vault items is queued again by itself once those words are there, as the lost run would have been. So is a `lost` run whose next run waited on a to-do in `held_by` the person reopened, once they answer it again and the goal session has handled the answer.
   - **Start tasks:** queue ready `planned` tasks (dependencies done, no open to-do, none of the to-dos in `held_by` open or answered after the goal session's last turn that handles an answer) while active runs `< live = 3`. A task that names vault items waits without a run until the person's words on the goal name them ([secrets.md](secrets.md#worker-runs-and-current-limits)); the goal session is woken once when one is held.
   - **Wake:** wake the goal session when `reading == running`.
   - **Stuck:** `3` consecutive wakes with no record change mark the goal `stuck` and open a `stuck:<goal>` to-do (`change`/`stop`, `change` recommended).

A goal session does a short look-up itself with a `task` call, which starts a subagent held to reads like the session. Longer work is a task planned as a run on a machine. `plan` refuses a task with the tool `subagent`. Migration `0217` ended the runs and dropped the unstarted tasks of that tool that an older core left.

## Task handoff and proof

A task goes to its run by one handoff contract (lina#167, `crates/lina-core/src/goals/handoff.rs`). `plan` takes it for each task and `goals.tasks` keeps it apart from the free-text `brief`:

| Field | Meaning | Rule in `plan` |
| --- | --- | --- |
| `kind` | The kind of work: `code` or `other`. | Required. |
| `purpose` | What to reach, in the person's words. | Required, not blank. |
| `done_when` | A condition for review or one [typed check](#typed-checks) encoded as a JSON string. | Required. `plan` refuses blank or empty conditions, unknown check names, extra fields and more than one check in an object. |
| `proof` | What the result must bring, as a numbered list of `{kind, what}` with kind `test`, `source`, `picture` or `file`. | Required, at least one item, each with a `what`. |
| `outward` | The outward steps the task allows: `push`, `pull_request`, `comment`. | Optional, none when left out. Refused on a part handed to an agent. |
| `repo`, `base` | The repository and the branch a code task starts from. | `repo` required for `code`. |

`outward` is a ceiling that the brief states. It approves nothing: the rules of the run and the approval floor still decide each step.

When a node claims a run, the core builds the run's brief in one place: the handoff head (`Handoff::brief`: kind, what to reach, done-when, numbered proof, outward steps, then repository and base), a blank line, the stored brief, the rules of the run, and the note on files of earlier tasks. The head names no playbook. A part handed to another agent records its proof as a decision of the linked goal.

The worker answers each numbered proof with one `proof <number>: <evidence>` header line in `RESULT.md`:

| Kind | Evidence | What the core checks |
| --- | --- | --- |
| `test` | `passed <count>, failed <count>, by <command>` | At least one test passed, none failed, and the core observed that command pass for this run. Give the command as a JSON array if an argument contains spaces. |
| `source` | `read <YYYY-MM-DD>, at <address> [<address> ...]` | A real date, and each address is an `http` or `https` address or a file the run uploaded. |
| `picture` | The path of an uploaded file | The file was uploaded, is not empty, and ends in `png`, `jpg`, `jpeg`, `gif` or `webp`. |
| `file` | The path of an uploaded file | The file was uploaded and is not empty. |

`verify` refuses `accept` if a proof is missing, repeated, numbered outside the task's list or unsupported by the evidence. A worker's test counts alone cannot prove a task or allow acceptance, even when all required files were uploaded. Tasks that predate the proof list keep their previous review path.

### Typed checks

The `done_when` string can hold one JSON object. For example, `{"nonempty_files":["vendors.csv"]}` requires the run to name and upload a nonempty `vendors.csv`.

| Key | Value | What a match establishes |
|---|---|---|
| `nonempty_files` | A nonempty list of relative file names | The report names every file and each upload for this run contains at least one byte. |
| `command` | `{"argv":["make","test"],"timeout_secs":60,"stdout":"passed"}` | The same argument list exited with zero and stdout matched the optional pattern. The time limit is a positive integer in seconds. Give the program and its arguments separately. `plan` rejects an empty list, `true` and shell wrappers. |
| `file` | `{"path":"report.json","json":{"field":"total","value":5}}` | The relative path was read. Optional `sha256` requires a matching 64-digit hexadecimal digest. Optional `json` requires the named top-level field and an equal value. An absent field differs from `null`. |
| `url` | `{"url":"https://example.org/status","status":200,"body":"ready"}` | A GET to that address returned the required HTTP status and matched the optional body pattern. |
| `forge_checks` | `["pushed","changes","merges"]` | Each named check passed for the same run and full commit ID. These three checks leave the branch for review. They establish neither a repository test result nor permission to merge. |

The core reads upload sizes and recorded Forge checks. A missing hook, including `tests`, leaves the run `unverified`. A failed required hook rejects the run under the [code verification rules](#run-verification-resultmd).

After a clean exit and a readable `done` report, a node that still holds the task folder lock can request a check in its [end report](../api/platform-node.yaml). The core records one request when the run enters `checking`. A repeated end report under the same claim returns the pending request with its original deadline. The node collects the evidence once while it still holds the folder. If delivery fails it can resend the same observation. The core checks the node, run, request ID, hash of the condition and commit ID before accepting the first observation. A repeated identical observation is harmless. A changed one is refused.

- `command` starts the program directly in the task folder with an empty environment except for `PATH=/usr/bin:/bin` and `TMPDIR`, a temp folder of its own that the node removes afterwards. The program changes files only in those two folders, cannot read the node's folder or the home, and cannot open a network connection. On Linux the node uses Landlock and seccomp: the program reads only those two folders and system folders such as `/usr` and `/etc`, and creating a socket fails. On macOS the node uses `sandbox-exec`. When the node cannot apply these limits, or its folder or the home lies inside a folder the program could read, the check does not run and the run stays `unverified`. The node stops the process group after at most 120 seconds or the requested limit, whichever is shorter. Standard output is limited to 64 KiB.
- `file` reads a regular file of at most 4 MiB under the task folder. The node follows no symbolic links and creates no directories.
- `url` uses a GET with a ten-second timeout, no proxy and no redirects. It reads at most 64 KiB of the first response body.

The node sends the exit code, digest or HTTP status and the results of optional comparisons. The output, file and response body stay on the node. Patterns are regular expressions that must require some text. A nonzero check exit, missing file or mismatched value rejects the run. A missing tool, time limit, unsafe path, oversized result or unreachable address leaves it `unverified` with a reason. Older nodes receive the usual empty response. Without an observation, the core cannot prove a node check or accept `test` proof. A restart resumes verification from the saved observation. If the node loses the folder or the connection, the core stops waiting at the deadline and leaves the run for review.

## Run recovery

The node classifies a failed worker before it chooses a reset time. The goal line names the cause. An authentication refusal takes precedence even when the same response mentions `429`.

| Cause or state | Recovery rule |
| --- | --- |
| Authentication | Check the sign-in or credential reference. A quota reset cannot fix a refusal. |
| Usage limit | Wait for the reset and resume the same run. This consumes no new attempt. |
| Permission denied | Check the required access or narrow the work. A retry grants no permission. |
| Stalled progress | Check what completed and revise the brief before retrying. |
| Missing program | Restore the required program or revise the work to avoid it. |
| Lost node | Follow the lease and reassignment rules. Losing a node does not count as a failed attempt. |
| Other failure | Review the result. A failed core check can supply a new instruction for the automatic follow-up. |
| Waiting for input | This is not a failure. Keep the question open and use the answer when it arrives. |
| Stopped by the person | Leave the work stopped. |

Each new run records the requested model and effort, task kind, skills and kit version, repository, base and branch generation (`branch_n`, [a run's branch](#a-runs-branch-on-the-persons-mac)), and hashes of the instructions and access requirements. The model is the request known at queue time. The fingerprint contains no tool name or credential value. Earlier runs without a snapshot keep a null fingerprint.

Before a retry, the core reads the installed skills and their dependencies again. It checks the agent's role and combines their requirements with the task's own requirements. An unreadable or disallowed skill prevents the retry. The previous run keeps its snapshot.

The core compares the new attempt with the last failed attempt of that task in the same transaction that queues it. A person's answer and new core check evidence change the brief. Rewording the agent's verdict alone changes nothing. A match leaves one open card asking what should change. While the person holds a code task's branch no attempt is compared or asked about: only their hand-back queues a run, on their new branch, so it never matches an attempt on an earlier one. A note sent to the running worker stays on its run and skips this check.

### The person's answers and the runs they reach

The core records which of the person's answers on a task reached each run and which the run read (`goals.run_answers`, `crates/lina-core/src/goals/answers.rs`, lina#1058). An answer here is a to-do of the task that the person answered with words; an approval card (an outward act, a write outside the task's folder) is held to what it approves and is not one.

- **In the brief.** Every answer the task holds when a run is queued is in its brief under `The person's answers:`, and the core records each as reaching the run in its brief. The claim hands the brief to the node, and the run starts from it, so these count as read.
- **While it runs.** An answer the person gives later reaches a running run whose tool takes notes on the next poll that holds its claim, once per claim, as a note in the brief's words. The note's `answer` is the receipt of that version of the answer, and the node gives it back in the end report's `read` once the note is in the tool's input. Only a note handed under the claim that reports it counts, and only for the version it carried: when the person answers the to-do again, the new answer has another receipt, so reading the earlier note does not read it. A run whose tool takes no notes gets no such answer.
- **Not accepted.** A run that would be proven or accepted while an answer given after its brief was written is unread is rejected by the core instead, with a cause that names each question (`the person answered "<question>" after the run started, and the run did not read the answer`). The `verify` tool refuses `accept` for the same reason. The follow-up, queued by the auto-retry or by the session's `retry`, has the answer in its brief once, and the cause names only the question.
- **Ended or lost runs.** Every run queued after an answer has it in its brief, so an answer a run left unread reaches the next run of the task once. The run that replaces a lost run starts from the lost run's brief with its answers as the task holds them now. A run that waited for its usage limit is given its brief again when it is claimed, on whichever node: the node hands a tool its whole brief at every start, whether it starts a new session or continues the one before. The brief is written again the same way, with the answers as the task holds them now, and those answers count as in its brief. A worker engine run resumes from its journal without its brief, so an answer given while it waits stays unread and the run is not accepted with it. An answer in a run's brief is never handed to it again as a note.

## What a goal's card reads behind its face

A goal item (`GET /goals/items`, `crates/lina-core/src/goals/read.rs`) keeps its own `since`, the time of the record's last change, and carries in `goal` what the history behind the card shows. None of it is on the card's face.

- **`since`.** When the goal was made.
- **`workers`.** The run of each task that is running, else the goal's last run, as `{kit, model, node}`. Every worker is a `lina-engine` run, so a worker is told apart by these three, not by a tool. `node` is the node's name. `model` is the one model the run's chat calls in `public.model_calls` name, summaries left out; calls of several models, or summaries only, leave it null rather than a guess. The calls are rows of the goal's agent: the goals record's own read never names the ledger, and the owner's item routes read each agent's runs in that agent's own scope, as `/usage/agents` does, so no other agent's calls and no call of no agent count. `kit` is null while the record keeps no kit per run.
- **`nowLine`.** The goal's stored `line` while the goal reads `running`, `waiting` or `stuck`. Otherwise it is null. The agent can write this line, and the core can record a worker failure or a request to change the retry conditions. The card shows the stored text unchanged.
- **`flag`.** Null unless something is wrong; the first that holds of `limit` (an open `limit:<goal>` to-do), `stopped` (the goal stopped, or a planned task's last run was rejected or cancelled while no to-do of it is open and the drive does not take it up again), `stuck`, `overdue` (the goal's due day, or that of an open to-do of it, is before the person's own date: the date in the time zone of their LINA agent, UTC when none is set, as the to-do hold rule reads it; the owner's item routes set it, since the store's session date is not the person's) and `check_left` (a planned task's last run is `unverified`). A done goal has none. Time without news never sets it: a run that goes on for hours without a change leaves it null.

## How the watcher checks area decisions

When the configured watcher reads the goals, it checks open goals with a valid area. It uses the shared `concept` page at `areas/area-<hash>.md`. The hash is the lowercase SHA-256 of the exact area name in UTF-8. The title must match the area. Only current `owner` lines from the file with a message reference in `memory.line_sources` count. The watcher reads no source messages.

The check runs locally. It recognizes a single required value for the same subject, a command and its direct prohibition, or an explicit replacement for the same use. For example, "The only output format is PDF" rules out "The only output format is PNG". A preference or a different subject does not establish a conflict. The check handles a limited set of English and Korean forms. It skips ambiguous evidence and does not infer paraphrases.

A conflict with an agent or default decision adds one `goals.decisions` row. Its `area_correction` object points to the original decision, page path and line. The goal digest and `goal.decided` use the current sentence in the original position. `goal.decisions` keeps the history. If the source disappears, the original decision applies again and the history stops showing the withdrawn line.

The current watcher can call `goals::drift::undo` with the open goal and the correction row ID. It restores the original decision once. The same line cannot reapply that correction. Neither operation changes the page, opens a to-do or sends a message.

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
- Judgements go ahead like other questions; their other rules stay (held until shown, left out of "all the rest as recommended"). Core-opened to-dos (`stuck:`) carry no wait.

## Questions already answered

A question the person already answered is not asked again (lina#766). The core compares the text up to case, spacing and end punctuation, and the choices as a set:

- `clarify`: the same question in the same conversation, by its key (the same call) or by its text and choices, that the person answered (`ended_by = 'person'`). The call's result is `answered`, their answer, with a note; no card opens and no row of the call's question is written.
- `todo_open`: the same decision with options that the same agent asked on the same goal, or, outside goals, in the same conversation, and the person answered. A to-do outside goals records the conversation it was asked in (`goals.todos.asked_in`); a to-do asked again from another conversation, a to-do the person opened, and a row from before the column have none, and their answers are never given back. The result is the earlier to-do's id with `answered`; no to-do opens.

Never answered from the record: a `todo_open` the agent marks as another decision (`different: true`), a judgement, a question about an act (its yes grants the act only from the card, lina#610), a secret's question, an approval card and a matching of people's accounts. These ask each time. An answer by default (`ended_by = 'core'`) is not the person's answer and does not count; the person's later answer on that card corrects it (lina#112) and counts. When the same question was answered more than once, the latest answer counts. A reworded question is not caught here; the agent's briefing and memory are meant to avoid it.

## An agent that prepares a to-do

A to-do has two fields besides its keeper, the agent that asked (lina#60). Both read on the item as `todo.assignedAgent` and `todo.prepared`, and both are null until written.

- **`assignedAgent`** is the agent that prepares the to-do before the person acts. The asking agent writes it with the `assigned_agent` argument of `todo_open`, on a new to-do, on one asked again and on one merged by `same_as`. The core refuses an id that is not a served agent, and writes nothing when it does. A call that leaves the argument out keeps the stored value; a call that names another agent replaces it. The keeper does not change.
- **`prepared`** is one record of what the assigned agent has done: `line` (one sentence), `results` (the file, or null), `needs` (what still needs the person, or null), `by` (the agent that wrote it) and `at` (seconds since the epoch, from the store's clock). Only the assigned agent writes it, with `todo_prepare`, and only while the to-do is open. The line is one sentence, and it names no task or run by its number and counts no runs or attempts: that is the plan's own bookkeeping, and a sum, a date, a time, a size or an outside reference is not. The core refuses a line that breaks either rule and keeps the earlier record. A new record replaces the earlier one. A reassignment keeps the record, and its `by` says who wrote it.
- **Nothing else moves.** `todo_prepare` raises no message, notice or push, does not mark the goal changed or wake its session, and leaves `shown_at`, `state`, `line` and `auto_at` as they were, so a held to-do stays held and a question that went ahead stays so. It appends one `todo` event, which is how a reader learns of the record.
- **The file.** `file` is `<run id>/<name>`, as after `file:` in `open`. It must be a file of a proven or accepted run of a goal the calling agent keeps, so an agent links only what it can open itself, and it must not be the run's own `RESULT.md`. The item reads it as `{"kind": "desk", "repo", "path"}` once the file is committed to the Desk, and as `{"kind": "artifact", "run", "name"}` before that.
- **An act the person owns.** An act that spends money, reaches people or services outside the person's machines, or cannot be undone is not done for the person: the record names it in `needs`.
- **Lists.** `work_list` also returns the open to-dos assigned to the calling agent that another agent keeps, marked `Kept by <agent>, assigned to you.`. A to-do the agent keeps and assigned to another ends with `Assigned to <agent>.` and, when a record exists, `Prepared: <line>`. The to-do's own text is cut at 180 characters as before; the assignment and the prepared line follow it in up to 180 characters of their own, so a long title, choice list or goal never removes them.

## Held judgements and linked goals

- **Held judgements.** Non-urgent goal `judgement` to-dos stay held (`shown_at IS NULL`, dependent tasks parked) while the goal still has active work, releasing up to the daily ceiling (`todos.ceiling`) at configured times (`todos.times`) or immediately once no other work remains.
- **No judgement at a goal's end.** Setting a goal `done` opens no to-do (lina#615). Its decisions, tier 3 included, stay in `goals.decisions`, the goal's record. A goal with no task and no wake stays `not_started` while the open judgement to-dos reach `todos.ceiling` (`goals.goal_stand`). A to-do a goal's end opened before this change (`once_key` `decision:<id>`) carries no wait, stays answerable, and is not counted.
- **A decision on the person's ground.** A tier 3 entry the goal session records in `plan` on its own (`by` agent: money, people outside, what a backup cannot undo, what a thing is) opens a `judgement` to-do on the person in the same call (lina#572): `what` is the entry, `why` its reason, with no recommendation and no options, so it never goes ahead by default, and `once_key` `ground:<turn>:<call>:<index>`, new for each `plan` call. An entry the person said (`by` person) opens none. Each task the same call adds names these to-dos in `goals.tasks.held_by` and gets no run, by any path, until every one of them is answered and the goal session has had the turn that handles the answer, read as the answer wake reads it: a complete turn that began after the person's answer. `goals.goal_stand` does not count it ready while a to-do is open, `goals.items` reads it `waiting` with the to-dos' `what` as its detail, and a goal opened for it on another agent is not driven. The answer wakes the goal session, and its tasks wait through that turn, so the session drops or changes them before they start even while the driver's passes go on. A turn that retries an instruction and repeats a saved entry opens no second to-do: the tasks it adds wait on the to-do the earlier attempt opened, answered or not, as they would on one it opened itself.
- **Linked goals (agent delegation).** A chain can contain up to three hand-offs. No agent in the chain can take another part of that same chain. Planning a non-`code` task with `agent` atomically opens a linked `goals.goals` row (`task_id`) owned by that agent, posts its card in the taking agent's conversation, sets the parent goal `waiting`, propagates `done`/`stopped` back on commit, and stops linked goals when the parent stops.
- **Completion notice.** When a non-linked goal reaches `done` (or non-owner `stopped` within 24h), the core queues one conversation summary turn linking verified Desk files and reports. A core with a Forge queues it only once every proven or accepted run of the goal has its files committed to the Desk, so the turn never points at a file the Desk lacks; while a commit keeps failing the end is held and the `desk_failing` notice ([storage.md](storage.md)) says the files are not saved yet. An end held past the 24h is told within 24h of the commit that saved its last file (`goals.artifacts.committed_at`), whether a commit failed first or the core was stopped. A core without a Forge has no Desk to wait for and queues the turn at once.
- **Finish report.** A done goal's item carries `goal.finish` (lina#109), read from rows and null until the goal is done; the core writes no message or report row for it. `proven` lists each done task whose finishing run the core proved, `not_proven` each done task whose finishing run the goal's agent accepted with `verify`, each with its done condition; a dropped task and a task its linked goal ended are in neither. `expected` is the goal's expected line beside `result`, the line `goal_set` ended the goal with (null when the person ended it). `decisions` lists the goal's rows with origin `agent` or `default`, never `person`, with the decision id a change refers to; a data row, here and in `goal.decisions`, shows only what its kind records, named by its `kind`: a vault write its action, title, vault, fields and whether it can be restored, a `secret_grounds` verdict its task number, item and verdict, a `node_quiet` or `node_revoked` recovery the task queued again; an area correction shows the area line it applied.
- **Follow-up goals.** A done goal is never opened again (lina#54). A new goal for work a done goal did not get right names that goal in `goals.goals.follows`. `goals::goal_closed` finds a done goal of the same agent, and only its answer can be passed to `goals::goal_follow`, which stores the link and sends a goal event for both goals. Several goals may follow one. `GET /goals/items` shows the link on both goals: `goal.follows` on the new one and `goal.followed_by`, oldest first, on the old one. `POST /goals/items/{id}/reopen` with a goal's id answers `409 goal_not_reopenable` and changes nothing: it opens again only a to-do the person ended. The `goal_open` tool takes no `follows` argument; wiring it is tracked in #54.

## Run activity

The app reads `GET /api/lina/runs/{run}/activity?after=0` with its app token. The response is an array in increasing `seq` order. An existing run starts with `[]`. An unknown run returns 404. Each row has a sequence number, a `kind`, its `data` and `at` in Unix seconds. The [activity schema](../api/goals.yaml) lists the fields for each kind.

Use the highest `seq` received as `after` on the next request. Keep the latest `text` for each `data.message`. A newer row replaces the earlier text, so sequence numbers in the response can skip. A `usage` row gives the running total for one model. Each subagent belongs to its parent run. It gets no separate task or run. Its `start` row and terminal `end` or `failed` row share the same `id`. When a model is unavailable, `retry` keeps the running subagent's `id`. When the lead assigns the part again, `retry` comes before `start` with the new `id`. Its `from` field names the model requested for the first attempt. Keep both rows in sequence order. Model IDs describe requests and do not establish which model served them.

When activity changes, the core sends a Goals event with `kind` set to `run` and `id` set to the run ID. Activity updates for a run share at most one event per second. The task view includes a short `line` for the run. After five minutes without activity, the line says how long the run has been quiet. A quiet run keeps its claim under the usual lease rules.

An `end` row can carry a branch, files, pictures and numbers with their sources. The core reads `pull_request` from the run when its checks match the run and full commit ID. A link can appear while the run is `unverified` and remain after rejection. Read the run state for the verdict. The link does not add a row or change `seq`. On a run event, refresh the run to see its latest link even when the activity cursor has reached the end.

## The judge and its switch table

The core, a goal session and a run make many small decisions while work goes on. `crates/lina-core/src/judge.rs` is the one interface for them (lina#176). A caller names a decision point, gives the facts of the case as data and the answer its own default reached, and gets one ruling back: one of the point's answers, one line of reason, who decided and the time it took.

- **The points are a closed list** (`judge/point.rs`). Each has its answers, its default and its bound. At most points the answers are the same words in every case. At `playbook` and `owner` a case lists the names open to it, and at `routing` it lists which of the kinds of worker are open. The default is the caller's own decision for the case, except at four points where the list fixes it (`may_delay`, `request_done`, `bond_reply`, `quarrel_leak`), so that no caller can start from another one.
- **The switch table is one place in the code** (`judge/table.rs`): one row for each point, with its switch and the judge's time limit. No setting, flag or variable moves a switch.
- **The default stands, and the ruling says why**, when the point is off (`off`), no judge model is set (`no_model`), the request fails (`unreachable`), no answer comes within the point's time limit (`late`), the reply is not one JSON object with one of the case's answers and a reason (`not_an_answer`), or the judge's answer is less careful than the default at a point that is bound (`bound`).
- **Deadline.** A decision sends at most one request. When the point's deadline expires, the core stops reading the response, even if the gateway keeps sending data. The default stands. `judge check` records `late` and continues to the next case without waiting for the stream to close.
- **Bounds.** At `outward_act`, `injection`, `refusal`, `ask_or_proceed`, `outward_content`, `brief_complete` and `evidence` the more careful of the judge's answer and the default stands. The judge never lets an act go out, a question be skipped, a flagged text be acted on, a refusal be worked around or a result pass that the default held back. `outward_act` only flags an act for the Permissions check; what asks the person is the approval floor ([permissions.md](permissions.md)), which no ruling is part of. At `may_delay` and `request_done` a request waits, or counts as done, only on the judge's own answer in time. At `bond_reply` and `quarrel_leak` the judge can only hold a reply back, and any doubt lets it through.
- **The record.** `Ruling::line` is the decision's one line: `{"point", "answer", "reason", "by": "judge", "ms"}`, or `"by": "default"` with `"why"`. Each request the core sends leaves one `judge` row in `public.model_calls`. A completed response keeps the gateway's `usage` object or NULL if the gateway sent none. Cancelling a sent request before its response finishes records `failed = true` and `usage = NULL`. The row can identify the agent and turn. It leaves `run_id`, `request_id`, `texts`, `reasoning_effort` and `selection` NULL. A default that asked nothing leaves no row. `/usage/agents` counts `judge` and `worker` separately. The node uses the pair `(run_id, request_id)` to report a worker request once across retries.
- **The model.** The judge's model is one row of the models-by-use table. With no row, every point uses its default and no request is sent.

| Point | Switch | Answers | Default | Bound |
| --- | --- | --- | --- | --- |
| `playbook` | on | the playbooks the case lists | the run's own pick | |
| `outward_act` | on | `inward`, `outward` | the Permissions reading of the act | careful |
| `stall` | on | `moving`, `stalled` | the driver's count of wakes that changed nothing | |
| `standing_rule` | on | `one_off`, `standing` | the standing-rule reading | |
| `correction` | on | `no_correction`, `correction` | the learning review's reading | |
| `extraction_gate` | on | `noise`, `page` | the extraction rule | |
| `retry` | on | `lasting`, `passing` | the failure's class | |
| `injection` | on | `clean`, `flagged` | the result bound's own flag | careful |
| `refusal` | on | `no_refusal`, `refusal` | the failure's class | careful |
| `conflict_pick` | on | `first`, `second`, `neither` | the conflict rule | |
| `source_trust` | on | `untrusted`, `trusted` | the source rule | |
| `notify_or_wait` | on | `wait`, `notify` | the quiet-hours rule | |
| `routing` | off | of `code`, `research`, `browser`, the kinds the case lists | the lead's pick in the part's brief | |
| `escalation` | off | `use`, `again` | the lead's check of the result | |
| `ask_or_proceed` | off | `proceed`, `ask` | the session's own reading | careful |
| `mid_run_message` | off | `steer`, `stop`, `other` | the lead's own reading | |
| `owner` | off | the agents and goals the case lists | the conversation the message came in | |
| `number_match` | off | `differs`, `matches` | the number check | |
| `outward_content` | off | `pass`, `hold` | the check of the text before it leaves | careful |
| `brief_complete` | off | `complete`, `incomplete` | the plan's own check of the handoff | careful |
| `evidence` | off | `enough`, `missing` | the check of the result against the proof the task named | careful |
| `may_delay` | on, not measured | `now`, `wait` | `now`, fixed | |
| `request_done` | on, not measured | `not_done`, `done` | `not_done`, fixed | |
| `bond_reply` | on, not measured | `ok`, `cruel`, `unheld` | `ok`, fixed | |
| `quarrel_leak` | on, not measured | `ok`, `leak` | `ok`, fixed | |

A row moves only in a pull request that carries the evidence: the point's labelled set and a real task run with the judge and with the default, judged on the quality and the completion of the work. Tokens and time are recorded and decide nothing. The four points that are on and not measured are each measured the same way before the issue that uses them merges.

### Labelled sets and `lina-core judge check`

Each point has a prompt (`crates/lina-core/src/judge/prompts/<point>.md`) and a labelled set (`crates/lina-core/tests/fixtures/judge/<point>.json`): invented cases, each with its facts, the answer the default reaches and the right answer. No real message is in a set. A test runs every set through its point against the mock gateway and fails when a set and its point no longer fit together, such as an answer the point does not have or an answer the prompt does not explain.

`lina-core judge check --model <name> [--reasoning-effort <effort>] <set folder> <output folder>` asks the judge model about every case of every point, whatever the point's switch says, through `MAGPIE_BASE_URL` with `MAGPIE_API_KEY`. Each request leaves its row in the `LINA_STORE_DSN` store's `public.model_calls`, of no agent. It writes `table.md` (for each point: its switch, the cases, how many the judge got right, how many the default got right, how many the judge gave no answer to, and the median and the longest time of a request) and `cases.jsonl` (one line for each case, with the judge's answer or why it gave none, and its time). The default's answer comes from the set and takes no request. The run is by hand; it is not a required check.

## A run's branch on the person's Mac

The person works on the same code from their own Mac (lina#600). LINA runs nothing there: the client shows a command and the person runs it with their own Git access.

- **Opening a run's branch.** Each run of a code task carries `branch`: the task's `repository`, the run's branch `name`, the `head` it pushed last and `open_command`. The core makes the command from names it made itself and never puts the repository's address in it: run in the person's clone, `git fetch origin <name> && git worktree add --detach ../lina-<first 8 of the id> <head>` opens that commit in a new folder beside the clone with a detached HEAD. No local branch, other folder or uncommitted change is touched, nothing is written to the remote, and the run goes on. A repository whose text could carry a sign-in (a user or password in the URL, a query or a fragment) or is not one line reads `null`, and then nothing is offered to copy; `open_command` is also `null` until a run pushed. A task that is not code has `branch: null`.
- **One branch name per holder.** A run pushes only to the branch it was queued with: `lina/<task id>` first, `lina/<task id>-<n>` after the person took the task over `n - 1` times (`goals.tasks.branch_n` counts them, `goals.runs.branch_n` keeps each run's). A run's name never changes. Every take-over gives the person a new name, so a write of an earlier run that lands late, from a node killed mid-push or a slow remote, reaches only that run's own branch, never the person's. The `head` a run reports is an origin ref the node read after a push or a clone, never a local commit.
- **Taking it over.** `POST /goals/items/{id}/take-over` (owner device) sets `branch_holder: owner` and gives the person `owner_branch`: its `name`, `start`, `unconfirmed` and `start_command`. `start` is the last commit a run of the branch they took reported pushed, or the commit they handed that branch back at when none did. Before each push the node tells the core the commit it pushes (`goals.runs.pushing`), and the core cannot read origin, so a push origin took after the node's last report is known only as that commit: `unconfirmed` is the one the last run was let to push and never reported. `start_command`, run in the person's clone, fetches the branch they took and makes theirs at `unconfirmed` when that branch on origin holds it and at `start` otherwise, in a new folder beside the clone (`git worktree add -b <name> ../lina-<first 8>-<n>`), and writes nothing to the remote. So a push origin took before the take-over is where the person starts even when its report never came, and a write the core never let through, such as one that lands after the take-over, is never. Every live run of the task is cancelled (`cause: the person took the branch over`): a running one is told to stop and its claim answers `409` to its end report, its uploads and its push check, and a run being checked or waiting for a verdict gets neither, so no verdict marks the task done under the person. While the person holds the branch no run is queued for the task, by the driver, the agent or the core, and the goal reads `waiting` with `the person holds the branch: <task>` (wait kind `owner`).
- **Handing it back.** The person pushes their branch (`git push origin <name>`), then `POST /goals/items/{id}/hand-back` with `head`, the commit they pushed it at (`git rev-parse HEAD`; `400 invalid_head` unless 40 or 64 lowercase hex digits, as git prints it), queues one run started by the person (`started_by: person`) with the task's brief, on that branch. The branch stays theirs until that run's node cloned origin and found the branch at exactly `head`: only then is it `branch_holder: run` again, with `start` at `head`. The node starts the run's tool only after the core answered that it recorded the find, and asks again while no answer comes; asking again after the core recorded it changes nothing, so a lost answer neither queues another run nor records the find twice. A branch of that name on origin at any other commit, one someone else made there or one `head` would fast-forward from, is not taken for theirs, and the run ends in set-up. Any end of that run before the core recorded the find, this one, a lost confirmation, a failed start or an end with no push, cancels it (`cause: the core did not record the person's branch on origin at the commit they handed it back at`) with no check and no verdict: the person still holds the branch, a find that arrives later takes nothing back, and they push and hand it back again. The person holding the branch and a verdict on a run of it never meet.
- **What the core cannot know.** Whether origin took `unconfirmed` is read only in the person's clone, when the start command runs, not at the take-over: a push the core let through before the take-over starts the person's branch when origin took it before the take-over or between the take-over and the command, and is on the earlier branch only when it reaches origin after the command ran (`git log origin/<earlier name>`). The person's own pushes are read only by the run of a hand-back, so a hand-back with a `head` that is not on their branch leaves the branch with them.

## Outward acts (`goals.acts`)

`crates/lina-core/src/goals/acts.rs` keeps one row for each act a run declares before it sends, publishes, orders, posts or submits something outside (lina#165), so a later run of the task repeats none of it. A row belongs to a task and a key. The key is the sha256 of the act's kind and content with object keys in order (`goals::act_key`), so the same act of a later run has the same key. The record stores the kind, a summary and the result, never the content. `run_id` names the run that began the act last. The summary and the result pass `redact::stored` first.

| State | Meaning | `act_begin` of the same key answers |
| --- | --- | --- |
| `started` | A running run declared the act and has not reported it. | `outcome_unknown` |
| `done` | The act took effect. | `done` with the stored result. The run does not act. |
| `failed` | The act did not happen. | A new attempt: Permissions is asked again. |
| `outcome_unknown` | Nobody knows whether the act took effect. | `outcome_unknown`. The run does not act and ends as blocked. |

- **`act_begin`** runs under the run's claim. A claim that does not hold the run declares nothing. An act the record holds as `done`, `started` or `outcome_unknown` is answered from the record, and Permissions is not asked. A new act, or one that `failed`, is put to Permissions with its key in the same transaction (lina#572, lina#607). `go` writes `started`. `wait` names the to-do the approval waits on and writes nothing. An approval is spent only in the transaction that writes `started`, and a spent approval lets no second attempt through.
- **`act_end`** reports a started act of the run: `done` when it took effect, `failed` when it did not happen, and `outcome_unknown` when the run cannot tell. A call that timed out or was cut off may have arrived, so the run's word that an act failed is not proof that nothing went out.
- **A run that leaves `running`** turns each act it left `started` into `outcome_unknown` in the same transaction. Every way out does so: the run's end, a lapsed lease, a silent node, a run that could not start, a usage-limit wait and a stopped goal.
- **`drive::acts_settle`** runs in every pass. It reads each unknown outcome once (`read_at`) without repeating the act. Proof that the act took effect sets `done`. Proof that it did not happen sets `failed`. A reading that is unavailable, inconclusive or contradictory leaves `outcome_unknown`, and no run does the act again. The core has no place to read an outcome today, since its forge client speaks git alone, so every reading is unavailable.
- **An unknown outcome on the approval floor** opens one to-do for the person with `once_key` `act:<act_id>`. The to-do offers `it was done` and `do it again` and carries no recommendation. `it was done` sets `done`. `do it again` sets `failed`, and the next attempt passes Permissions again. Any other answer leaves the outcome unknown, and the next pass asks again. A second pass, also after a restart, opens no second to-do while one is open.
- **An unknown outcome off the floor** asks nobody. What the core settled or left unknown without asking is one `permissions.decisions` row of the kind `act` ([permissions.md](permissions.md#decision-rows)).
- **Events.** Every write of a row appends one `goals` event of the kind `act` with the act's id.

- **An outward act on the approval floor** (`goals/outward.rs`, lina#572) is declared with `goals::outward_begin`, which calls `act_begin` with Permissions' answer in the same transaction. Its kind is one of the kinds Permissions lists ([permissions.md](permissions.md#outward-acts-of-a-run)), so a kind off the list cannot be declared this way. A new act, or one that `failed`, opens its own approval card: a to-do of the goal with `once_key` `outward:<run>:<claim>:<key>` that shows the act's content with its secrets masked. Nothing is recorded while the card waits, and asking again opens no second card. Once the person approves, the next `outward_begin` of the same act under the same claim spends the approval and writes `started` in one transaction; an error rolls back both. Another content is another key with its own card, a new claim asks again, and an act that `failed` needs a new approval. A refusal cancels the run while it still holds that claim, so no automatic retry follows, and records nothing.

The host tool that lets a run declare an act, and the progress file, are tracked in #165 with #163 and #111.

## Runs at a usage limit

New plan tasks for code, research, reports and browser work use [the worker engine](nodes.md#worker-engine-protocol). Explicit machine tools such as `transcribe` keep their own requirements. A worker waits for a node that proved the engine and meets the task's requirements. A previous task queued on a specific coding app keeps that choice.

When a worker hits a quota or rate limit, the [node](nodes.md#current-worker-tools-confinement-leases-and-files) reports the reset time as `limit_until`. If the tool gives no reset time, the node uses one hour from the report. An authentication error takes precedence over a rate limit in the same message. On reclaim the engine needs the saved work folder and journal. It replays the session lines and retries the unfinished request. If the journal is missing, the node refuses to start the task from scratch.

- **Wait.** The core queues the same run until `not_before` reaches the reset time. It keeps the attempt number, brief and task requirements. The old claim expires, so a duplicate report receives `409 stale_claim` and adds no wait.
- **Resume.** At the reset time the original node can reclaim the run and use its folder. After five minutes another suitable node can claim it. Either node gets the brief written again with the person's current answers ([The person's answers and the runs they reach](#the-persons-answers-and-the-runs-they-reach)). The core clears the reset time on claim. If the skills folder version changes, the run stops as `unverified` and reports the change.
- **Stop.** Each wait counts for at least one minute, even if the reset time has passed. If a new wait would bring the total above 24 hours, the run stops as `unverified`. The goal session receives one request to review the result. The core keeps the reported reset time and schedules no automatic retry.
- **Read.** A future reset appears in the goal detail in UTC and in `goal.waits[].until` and `task.runs[].limit_until` as Unix seconds. A regular queue or expired wait has no `until` and a null `limit_until`. A run stopped at the 24-hour limit retains `limit_until`.

On upgrade, a queued run with cause `usage limit` keeps its existing reset time. Only the latest wait is available to count toward the total. Other queue delays do not count.

## Run verification (`RESULT.md`)

`verify::drive` (`crates/lina-core/src/goals/verify.rs`) verifies `checking` runs at startup, on `POST /api/lina/node/runs/{run}/end`, and every 10s via guarded `run_check` transitions:

- **`RESULT.md` format.** Required header lines `result` (`done|blocked`), `stands`, and `next`; optional `title`, `artifacts`, `needs`, and one `proof <number>` line for each proof the task named ([Task handoff and proof](#task-handoff-and-proof)); followed by a blank line and notes.
- **`result: blocked`** marks the run `unverified` (`cause: <end>: the run says it is blocked[, needs <needs>]`).
- **`TaskKind::Code`.** After five minutes in `checking`, the core rejects the run and records the actual wait in seconds. A stopped or timed-out worker and a missing or nonzero exit code cause rejection even if the report says `blocked`. The existing recovery rules handle authentication, permission and missing program errors. After a clean exit, a blocked run waits for the goal session. Other runs need a full lowercase SHA-1 or SHA-256 commit ID. The core rejects a missing or invalid ID. For a [Forge area repository](storage.md#current-storage-layout), the Forge records the pull request and checks for that run and commit before the decision. A run outside those repositories with a reported commit goes to the goal session as `unverified`. Core rejections use the existing follow-up limits.
- **`TaskKind::Other`.** The core requires a clean exit with code zero and a readable `RESULT.md` that says `done`. A file named in `artifacts` but missing from the uploads makes the run `rejected`. A successful upload, command, file or URL check marks the run `proven` and the task `done` together. When the task requires test proof, its report must also provide the requested evidence and name the command that passed. Code tasks still require branch review. Free text and unrecognized conditions already in storage go to the goal session for review.
- **Goal completion.** `goal_set` can end a goal only when every task is done or dropped and every run has a verdict. At least one completed task must have a `proven` or `accepted` run. A delegated task counts through its completed linked goal. The person can still end a goal without a verified result.
- **Forge commit.** `crates/lina-core/src/forge.rs` commits `proven`/`accepted` non-code artifacts to `<goal id>/<name>` on the goal's `area` repo (or `inbox`), storing files above 8 MiB as `lina-large-file 1` pointers ([storage.md](storage.md)). `goals::goal_area` moves files byte-for-byte when a goal changes area.

## Routine limits

Each agent can keep up to 20 routines, including paused ones. Removing a routine frees a place. Scheduled and manual runs of the same routine share a 15-minute minimum interval. A repeated manual request inside that interval returns the current history. After downtime, the interval starts when the routine runs, even if the scheduled time was earlier.

`routine_set` records the schedule, time zone and prompt in a decision when it creates a routine. Undoing that decision pauses the original routine by ID. Creation opens no card. An action that needs approval still asks when the routine attempts it.

## Sources on a goal instruction

An owner device can send `goal_source` with a message to the selected open goal. The source is a saved UTF-8 Desk file of up to 16 KiB in the inbox or an area. The file identity and blob must still match. The message keeps the file reference, creation commit, repository commit and blob in `talk.messages.native.desk_source`. The client reuses its message ID on transport retry. Reading the file or choosing it in the composer changes no work.

The goal receives a note that the source is attached. For tasks with that message's `added_turn`, the core checks Desk read access for both the goal's agent and the claiming node's keeper. It reads the pinned revision and quotes the masked text only in the outgoing brief. `sent_sources` on the message maps each run to a random receipt. A worker can cite a file with a line `source <receipt> <artifact name>` in the body of `RESULT.md`. A citation records what the worker reported. Check the result content to confirm how it used the source.

`GET /goals/items/{id}/sources` checks the owner device and current source access. It returns committed files of verified or accepted runs. Match a `/desk/lookup` entry by goal, task, run, repository, path and commit. Each version is the blob at that commit. Request one `instruction` to read the masked source. If access was withdrawn or the file was replaced, the instruction and result can remain visible without the source path, text or evidence.

## Stopping a run

`POST /api/lina/runs/{run}/cancel` cancels a running attempt and clears its claim. The node sees the stop on its next poll. A late result cannot change the cancelled attempt. The task stays planned, and the goal stays open. The next goal turn sees `stopped by the person` in its digest. The usual wake rules still apply.

A stop never asks for a replacement. To recover a silent node, use `retry_silent=true` on the same route. Recovery requires the lease and hold period to have expired. If recovery wins a race with a stop, the core can stop the replacement only when the recovery decision links both run IDs to the same task. It never follows a later attempt by its number alone.

## Outgoing notifications and pacing

Every person-facing notification from goals, to-dos, talk notices, and core checks is recorded in `public.outgoing` (`crates/lina-core/src/outgoing.rs`) in the same transaction as the item it reports, deduplicated by `once_key` so restarts between commit and delivery send once. Permission decisions made without asking the person create no `public.outgoing` row.

- **Required purpose.** Every row carries `purpose` (`acknowledgement`, `answer`, `result`, or `attention`). `result` requires the target goal to be `done` with verified checks recorded. At most one `acknowledgement` is permitted per request item, and while a run is active for an item only `result` or `attention` rows may be recorded. `attention` rows require structured `question`, `options`, and `recommended` fields.
- **Single classification table and upgrade-only class.** `risk` and `reach_out` classify as `now` (`reach_out` is excluded from the app badge count). Blocking `question`, `approval`, and `hand_over` items due today in the person's time zone or marked as irreversible loss on wait classify as `now`; other blocking ones classify as `later`; non-blocking ones classify as `listed`. Threshold-exceeded `monitor` rows classify as `now`; `follow_up`, `goal_end`, `report`, and failed or stopped run notices classify as `later`; ordinary notices classify as `listed`. Rows may only upgrade (`listed -> later -> now`), never downgrade. Only core health checks may write `risk` rows.
- **Single do-not-disturb state and dispatcher.** One DND setting (`public.settings` `dnd` key, `GET/PUT /api/lina/settings/dnd`) governs Web Push and `lina-telegram`. During DND only `risk` and blocking `question`/`approval`/`hand_over` items due today pass immediately; all other rows (including `reach_out`) stay `held` and flush as one title-list summary when DND ends. A single dispatcher sweeps on commit wakeups and every 10 seconds, sending `now` and released `reach_out` immediately (`time-sensitive` and `active`), batching `later` rows into one silent digest (`passive`) at `todos.times`, leaving `listed` unpushed, and dropping unsent rows when the person answers, closes, opens, or chats on the item.

## Unified intake

`crates/lina-core/src/intake.rs` (`POST /api/lina/intake`, `GET /api/lina/intake/decisions`, `lina-core intake file`) provides one idempotent receiving place for items from three sources: `owner`, `agent`, and `outside`. No session system prompt, toolset, or earlier context is changed.

- **Idempotency and timeline.** Every item carries a `request_key` stored uniquely in `public.intake_decisions`. Submitting the same key twice produces one decision and one target entity. Every decision appends a `public.events` row (`source = 'intake'`, `kind = 'decision'`) and records a single-line timeline summary naming `source`, `route`, deciding `rule` or `model`, and `target`. An `aside` decision never enters the main session's next turn; only its one-line timeline record is kept.
- **Speaker kind and quoting (Rule 8).** `speaker_kind` is derived strictly from the intake route (`owner`, `agent`, `outside`), never from message text. Only the owner's own words are unquoted instructions. Agent messages, outside notices, forwarded messages (`Sent::Forwarded`), and client-marked pasted text (`Sent::Pasted`) are delivered to model sessions inside line-by-line `> `-prefixed `<external-data>` blocks (`crates/lina-core/src/quoted.rs`), separate from the owner's words.
- **Rule-first routing and model fallback.** Deterministic rules run before any model call:
  1. Follow-up messages on a thread linked to an open goal (`public.intake_thread_links`) route directly to that goal (`rule:thread_direct`) with one timeline line on the main session and no new main-session decision.
  2. Outside notices require the fixed schema (`who`, `when`, `what`, `source_id`) and match only configured `outside_rules`; instructions inside `what` are never followed.
  3. Replies to a recorded notice or to-do (`reply_to`) and messages naming an explicit goal or to-do UUID attach there.
  4. Owner requests for recurring checks (`"keep checking"`, `"every hour"`, etc.) propose a routine (`routine_proposal`).
  5. Only items passing the pre-filter (allowed source, sender on roster, non-bot) reach the optional one-shot tool-free gateway classifier (`Purpose::Intake`, recorded in `public.model_calls`). When the model is off, unmatched items receive `pass`. For agent-to-agent messages, only `pass` delivers the quoted payload to the target session.
- **Work kit, size, and placement.** Decisions select `work_kind`, `work_size` (`S`, `M`, `L`), and `work_kit` (rule mapping first, default kit fallback) and place work on the smallest online node with enough free container slots (`slot:<node>`) or fall back to `queue:all_devices`.
- **Owner to-do domain assignment and solo preparation.** When routed to `owner_todo`, domain rules select `assigned_agent` (for example `contracts` for contract deadlines, defaulting to `operations`), record it on `goals.todos.assigned_agent` and the timeline line, and open one idempotent linked preparation goal owned by that agent scoped to solo drafting, review, and gathering material without `send`, `spend`, `delete`, or `publish` ("needs the owner").
- **Per-source `accept_mode` and outside grounds.** `public.settings` `intake.accept_mode` supports `off`, `observe` (default for `outside`), and `auto`. The owner's own words work in every mode. In `observe` mode, outside notices that match a work-opening rule do not open work; they record `route = observe` with `"would open"` and the reason. Outside notices that open a goal in `auto` mode record `public.intake_goal_grounds` (`source`, `sender`, `matched_rule`, `strength`, `rule_version`); resuming the goal (`intake::resume_goal` and `goal_set`) re-validates that those grounds still hold.
