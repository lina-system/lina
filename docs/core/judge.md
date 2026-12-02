# Judging a run

The core judges each run that ended (`checking`) and tells the person in the same transaction as the change. There is
no outbox, no cursor and no second queue: a run still `checking` is the work left. A crash or a failed report leaves
the run `checking`, and the next pass tries the change and its report again. The state guard of `run_check` and the
one-card index (`messages_one_card`, [point.md](point.md)) make a repeated pass change nothing.

`judge::drive` judges every `checking` run when the core starts and then every 10 seconds. The runner's end route
also judges its run at once, so a report does not wait for the tick.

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

A proven run writes, in the same transaction: a card for the task in the owner's app conversation (one short message
that the app draws from the item, so it changes in place), and a report in the goal's conversation with the memo's
text and the list of files.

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
