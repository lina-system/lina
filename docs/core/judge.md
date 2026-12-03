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

The staged copy is not the original: the forge copy is. `lina-core serve --forge <git url>` names each repository with
`{repo}` in the URL, for example `https://github.com/<owner>/{repo}.git`, and git signs in as the core's environment
has it set up. Every 10 seconds the core commits the files of each `proven` or `accepted` run of a task that is not
code (`crates/lina-core/src/forge.rs`), in this order:

1. One commit on the default branch of the goal's area's repository, or of the `inbox` repository for a goal with no
   area, adds every file of the run at `<goal id>/<name>`. The push is not forced, so a branch that moved is left as
   it is.
2. The run's rows of `work.artifacts` get that repository in `repo` and that commit in `commit` (migrations
   `0070_work_artifact_commit.sql` and `0076_work_artifact_repo.sql`).
3. `LINA_HOME/artifacts/<run>/` is removed.

A step that fails leaves the steps after it undone, so the next pass starts again at step 1, and it never changes a
setting of the forge. A pass that finds the files on the branch with the same bytes, after a commit whose rows were
not written, makes no new commit and records the branch's head. The read path reads a file from the forge at its
row's repository and commit once it has them (`502 forge_error` when the forge cannot be read), and from the staged
copy before. Without `--forge` the files stay staged. A task of code is unchanged: its result is a branch and a pull
request.

`work::goal_area` gives an open goal with no area an area (lina#1408) and sets `work.goals.leaving_inbox_since`. While
it is set, the same pass moves the goal's folder as the `inbox` repository holds it, files the owner edited or added on
the Desk included:

1. One commit in the area's repository adds the folder's files at `<goal id>/<path>`; its message names the inbox
   commit they came from. A file the area's repository already holds with other bytes stays, because a run or the
   Desk wrote it there after the goal got its area, unless an earlier copy of this move wrote it.
2. The goal's rows whose name and bytes went there get the area's repository and commit. A row whose bytes did not
   move, such as a version the owner edited since, keeps its inbox commit, which still holds them.
3. One commit in the inbox repository takes `<goal id>/` out of the tree; its message names the area's commit. The
   forge refuses it when the folder changed since the commit the files were copied from, such as by a Desk save
   during the move, and the next pass copies again. Every earlier version stays readable at its earlier commit.
4. `leaving_inbox_since` is cleared, so the pass leaves the goal alone from then on.

A move that stops between steps leaves each row naming a commit that holds its file, and the next pass finishes it
with no second commit. A push the forge refuses, such as one with a token that cannot write to the area's repository,
is reported and leaves the files and rows where they were. No history is carried across repositories.

## The plain subagent

A run whose tool is `subagent` is never offered to a machine. The core starts it (`work::run_start`) with the model of
the goal's agent and the run's brief, and offers the model one tool, `artifact`, which keeps a text file of the run. The
model's last reply is the run's result, and the run is judged like any other. A run that ends with a model error, or
that still asks for tools after 8 replies, has no result and is `unverified`.
