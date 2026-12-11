# Goals, driver loop, and run verification

Goals and tasks live in the `goals` schema (`crates/lina-core/src/goals.rs`, shared across agents without agent RLS; see [docs/api/goals-client.yaml](../api/goals-client.yaml) and [docs/api/board-client.yaml](../api/board-client.yaml)). Every committed state change appends an event to `public.events`.

## Goal sessions and the driver loop

A goal owns a dedicated `goal` session (`crates/lina-core/src/goals/{goal,drive}.rs`) that plans tasks, reviews outcomes, and writes reports without executing work directly. Each goal wake opens an empty `lina-engine` session with a fresh `[LINA goal]` status digest (`goal_stand`, decisions, tasks/runs, proven node tools, open/answered to-dos, recent owner chat context, and `Why you are woken`).

`drive::pass` runs at startup, on commit events, and on a 10s tick (`--goal-driver off` disables it in tests):
1. Verify `checking` runs and release due held judgements.
2. For each `open` or `stopped` goal:
   - **Owner input:** wake (uncounted) on untold owner messages (unless the last `tries = 3` wakes failed) or newly answered goal to-dos.
   - **Limits:** hitting `runs = 40` or `wakes = 60` stops the goal and opens a `limit:<goal>` to-do (`continue`/`stop`, `continue` recommended).
   - **Auto-retry:** a core-rejected non-`lost` run with no open to-do queues one automatic retry up to `attempts = 3`.
   - **Start tasks:** queue ready `planned` tasks (dependencies done, no open to-do) while active runs `< live = 3`.
   - **Wake:** wake the goal session when `reading == running`.
   - **Stuck:** `3` consecutive wakes with no record change mark the goal `stuck` and open a `stuck:<goal>` to-do (`change`/`stop`, `change` recommended).

## Held judgements and linked goals

- **Held judgements.** Non-urgent goal `judgement` to-dos stay held (`shown_at IS NULL`, dependent tasks parked) while the goal still has active work, releasing up to the daily ceiling (`todos.ceiling`) at configured times (`todos.times`) or immediately once no other work remains.
- **Linked goals (agent delegation).** Planning a non-`code` task with `agent` atomically opens a linked `goals.goals` row (`task_id`) owned by that agent, posts its card in the taking agent's conversation, sets the parent goal `waiting`, propagates `done`/`stopped` back on commit, and stops linked goals when the parent stops.
- **Completion notice.** When a non-linked goal reaches `done` (or non-owner `stopped` within 24h), the core queues one conversation summary turn linking verified Desk files and reports.

## Run verification (`RESULT.md`)

`verify::drive` (`crates/lina-core/src/goals/verify.rs`) verifies `checking` runs at startup, on `POST /api/lina/node/runs/{run}/end`, and every 10s via guarded `run_check` transitions:

- **`RESULT.md` format.** Required header lines `result` (`done|blocked`), `stands`, and `next`; optional `title`, `artifacts`, and `needs`; followed by a blank line and notes.
- **`result: blocked`** marks the run `unverified` (`cause: <end>: the run says it is blocked[, needs <needs>]`).
- **`TaskKind::Code`.** `blocked` transitions here; `done` waits on Forge checks.
- **`TaskKind::Other`.** Non-`"exit"` ending, non-zero exit code, or missing/unparseable `RESULT.md` -> `unverified`. `done` with a missing artifact upload -> `rejected`. `done` with all artifacts uploaded -> `proven` (marking the task `done` atomically).
- **Forge commit.** `crates/lina-core/src/forge.rs` commits `proven`/`accepted` non-code artifacts to `<goal id>/<name>` on the goal's `area` repo (or `inbox`), storing files above 8 MiB as `lina-large-file 1` pointers ([storage.md](storage.md)). `goals::goal_area` moves files byte-for-byte when a goal changes area.

## Plain subagents

Tasks with `tool: subagent` run on `lina-engine` (`crates/lina-core/src/goals/subagent.rs`), claimed via `goals::run_start` with the goal agent's model, a max of `8` reply turns (`REPLIES = 8`), the `artifact` host tool, and read-only engine tools. Their final reply uses the same `RESULT.md` contract and passes through `verify::one`.
