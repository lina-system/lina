# Judging a run

The core judges each run that ended (`checking`) and writes no message. There is no outbox, no cursor and no second
queue: a run still `checking` is the work left. A crash leaves the run `checking`, and the next pass judges it again.
The state guard of `run_check` makes a repeated pass change nothing.

`judge::drive` judges every `checking` run when the core starts and then every 10 seconds. The runner's end route
also judges its run at once, so its task does not wait for the tick.

## The memo

A run leaves `RESULT.md` (`crate::memo`): header lines of `key: value` up to the first blank line, then free text.
`result` is required and is `done` or `blocked`; `title`, `stands`, `next` and `artifacts` (a comma list of file
names) are optional.

## The check

A task of kind code is not judged here; it waits for the forge check of a later change. A task of another kind:

| The run left | It becomes |
|---|---|
| no `RESULT.md`, or one that does not parse | `unverified` |
| `result: blocked` | `unverified` |
| `result: done`, and a named file was not uploaded | `rejected` |
| `result: done`, and every named file was uploaded | `proven`, its task `done` |

The judgement's cause starts with the end's own cause (`exit`, `timeout`, `stopped`), for example
`timeout: RESULT.md is missing or does not parse`. The core never takes `done` as success without the files.

A proven run writes no message. `run_check` makes its task `done` and touches the goal in the same transaction, so the
goal's one item counts one more task proven and its `since` moves ([goal.md](goal.md#what-the-person-sees)). The
result and the files stay with the run, and the task's item lists them.

## Files

A runner uploads each file its result names with `PUT /api/lina/runner/runs/{run}/artifacts/{name}` under its claim,
with the body's sha256 in `x-lina-sha256` ([`docs/api/runner.yaml`](../api/runner.yaml)). A wrong hash is refused, so a
row of `work.artifacts` means the file arrived with that hash. The core writes the bytes first, to
`LINA_HOME/artifacts/<run>/<sha256>` through a temporary file and a rename, then the row under the claim in a
transaction. Bytes are addressed by their hash, so a write never changes bytes another row points at, and a refused
claim leaves only a file no row names. The app reads a file's bytes with `GET /api/lina/runs/{run}/artifacts/{name}`
([`docs/api/work-client.yaml`](../api/work-client.yaml)).

## The plain subagent

A run whose tool is `subagent` is never offered to a machine. The core starts it (`work::run_start`) with the model of
the goal's agent and the run's brief, and offers the model one tool, `artifact`, which keeps a text file of the run. The
model's last reply is the run's result, and the run is judged like any other. A run that ends with a model error, or
that still asks for tools after 8 replies, has no result and is `unverified`.
