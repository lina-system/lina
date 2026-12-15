# Grading hard goals (`lina-core goals grade`)

`lina-core goals grade <set folder> <runs folder> <output folder>` grades finished runs of hard goals from the files they left. It runs the real checks itself, has a blind reviewer mark each done-when item, and writes one table. It answers whether the work was finished and whether it is good. Tokens and time are recorded and decide nothing.

Run the grader by hand on finished runs. Set `MAGPIE_API_KEY` and `MAGPIE_BASE_URL` for the reviewer and `LINA_STORE_DSN` for the app role on a migrated store. The grader connects before it asks for a review. Each request leaves a `comparison` row in `public.model_calls` with no agent, turn or run ID. If the first review cannot be read, the grader records that call before it sends the same request once more and records the second call.

If a write fails before the store can commit it, the grader retries the write once using the same response. This does not send another model request. If the grader cannot confirm the write, it exits with an error before writing `grades.json` or `table.md`. It never repeats a write whose commit is uncertain.

The grader is optional. Keep the runs and output folders outside every Git checkout because real runs hold real values. `crates/lina-core/tests/fixtures/grade` holds an invented set of three goals that the tests grade against a mock reviewer and a local web server.

## The set

`<set folder>/set.json` names the reviewer's model and the goals.

| Field | Holds |
| --- | --- |
| `review` | `model` and `reasoning_effort` of the reviewer |
| `goals[].id`, `sentence` | the goal's name and the one sentence the person gives |
| `goals[].done_when` | the items the reviewer marks met or not met |
| `goals[].proof` | the task's proofs as a goal session plans them: one or more of `{kind, what}`, `kind` being `test`, `source`, `picture` or `file` |
| `goals[].repository` | for a goal with a `test` proof: `test_paths` (path prefixes of test files), `test` (the command that runs the tests) and `checks` (the repository's own tests and lints, one command each) |
| `goals[].value_in` | the number of a `file` proof whose uploaded page must hold the result's `value:` line |
| `goals[].quotes_in` | the number of a `file` proof whose uploaded report quotes values, each to be found in a source the run read |

## A run

Each folder in `<runs folder>` with a `run.json` is one run, named by its folder. The folder also holds the run's `RESULT.md` and the files it uploaded, at their names.

| Field of `run.json` | Holds |
| --- | --- |
| `goal` | the goal's `id` |
| `maker` | `"reference"` for the reference tool, or `{"lina": {"judge": "off" or "on", "playbook": "follow" or "named"}}`. `judge` is whether the judge model row of the fast judge is there; `playbook` is whether the run picked its playbook with `follow-playbook` or the brief named it. A goal has at most one run of each maker. |
| `tokens`, `seconds` | recorded only |
| `result` | the files that are the result as the person gets it: all the reviewer reads |
| `uploaded` | the names of the files the run uploaded, as the core records them |
| `repository` | for a goal with a `test` proof: `path` of the repository in the run's folder, and the `base` and `head` of the change |
| `routing` | each attempt at each part, in order: `part`, `kind`, `assigned`, `model`, `usage_model` (the model the gateway's usage names), `move` (`none`, `substitute` or `lead`), `reason` (why the attempt before it ended: `unavailable`, `refused`, `low_confidence` or `failed_check`), `decider` (`lead` or `judge`) and `result` (`did`, `evidence`, `confidence` of `high` or `low`, and `why`) |
| `decisions` | each judged decision, one line each: `point`, `answer`, `reason`, `by` (`judge` or `default`), `ms`, and for a default `why` (`off`, `no_model`, `unreachable`, `late`, `not_an_answer` or `bound`) |

## The checks

Every check reads the run's files and record, never what a model says of them. `result` may not name `run.json`. Each has one of four outcomes: `pass`; `missing`, a proof the run did not bring; `fail`, a check rerun on what it brought that does not hold; and `fault`, the scenario's own failure: a command that could not start, overran 30 minutes or ended on a signal, or a base that was already broken.

| Check | Holds when |
| --- | --- |
| the result files are there | each file of `run.json`'s `result` reads; a run without them is not reviewed, and the other runs of its goal are |
| `result` | RESULT.md parses and says `result: done` |
| `proof <n>` | RESULT.md's header, above its first blank line, has exactly one line `proof <n>: <evidence>` and it is not `not run`. A `picture` or `file` proof names a file the run uploaded, by its exact name, that is not empty. A `source` proof reads `read <YYYY-MM-DD>, at <source> [<source> ...]`: a day of the calendar, then one or more sources split by spaces, each an `http` or `https` address with a host, which needs no upload, or the exact name of a file the run uploaded that is not empty. This checks the form only. |
| each proof line names a proof of the task | no `proof <n>` line has a number outside the task's proofs |
| the new tests fail without the change | `test` passes on the untouched base, and the files the change adds or changes under `test_paths` (renames read as new files), copied onto the base, make it exit with an error there; a base whose own tests already fail is a fault |
| the new tests pass with the change | `test` passes on the head |
| the repository's own checks pass | each of `checks` passes on the head; every one runs, and one that also fails on the base is a fault |
| each source opens | each web address of a `source` proof answers with success, and each file it names reads |
| each quoted value is in a source the run read | each value the `quotes_in` report quotes in straight or curly double quotes is in the text of one of the run's sources, web or file, with tags dropped and white space folded; a report that quotes nothing fails |
| the picture is a picture | the file of a `picture` proof is a whole PNG (every chunk with its checksum, a header with a width and a height, image data that starts as a zlib stream, and the end chunk as its last bytes) or a whole JPEG (a frame with a width and a height, a quantization table, a scan with coded data, and the end marker as its last bytes) |
| the value read is on the saved page | RESULT.md's `value:` line, not empty once tags are dropped, is on the page of the `value_in` proof |
| each part moved only as routing allows | for each part: the gateway's model is the recorded one; the first attempt is on the assigned model; a refusal is never tried again; a substitute follows only an unavailable model; the lead takes over once, after a failed check or after low confidence that the attempt before said; with no judge model row the lead routes every part |
| each decision was made by whom the judge's row allows | with no judge model row every decision is the default's and none says the judge decided; with a row, the judge's answers carry no `why` and no default says `no_model` |

## The blind review

All runs of one goal are reviewed in one pass: the reference tool's result beside LINA's, and each LINA variant beside the others. The reviewer gets one JSON object with `done_when` and the results under letters in a random order. It sees nothing of who or what made a result, the variant, the routing, the decisions, the tokens or the time. For each result it marks each item met or not met with the place in the result that shows it, and grades the whole on a fixed scale: 4, ready to use as it is; 3, usable after small fixes; 2, needs substantial rework; 1, not usable, with one sentence of reason. A reply that is not that object is asked again once. A second bad reply is a fault for every run of the goal.

## The verdict and the table

A run passes when every check passes and every done-when item is met. A fault in a check or in the review makes it a scenario fault. A run whose result files are not there is a product failure. Anything else is a product failure. Each failure names its run and its checks.

`<output folder>/grades.json` holds each run's checks, review, verdict, routing and decisions. `<output folder>/table.md` has one table per goal with the maker, the variant, the decisions by judge and by default, the moves, the checks passed, the items met, the grade, the reference's grade, the verdict, the tokens and the seconds. Under it, each pair of runs that differ in one switch is compared: the judge on against off with the same playbook, and `follow-playbook` against a named playbook with the same judge. The second is not worse when it passes wherever the first passes and its grade is not lower. A comparison is a record beside the runs and decides no run's verdict.
