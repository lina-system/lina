# Resume a design experiment

One account per experiment: what the person wants, what was tried, what each attempt showed and why the current version
was chosen. A fresh process can continue from it. The account is a correction record (see `../README.md`) with one more
field, `experiment`. It needs Node 24 and no packages.

## Run it

`stairwell/` is an invented project: a watering card that wet hands keep unticking. From this folder:

```sh
cp -R stairwell /tmp/stairwell
node cli.mjs start /tmp/stairwell stairwell/experiment.json
node cli.mjs play /tmp/stairwell stairwell/sessions/first.json          # five tries and a premise test
node cli.mjs correct /tmp/stairwell stairwell/sessions/correction.json  # the person changes their mind
node cli.mjs open /tmp/stairwell                                        # what a fresh session reads first
node cli.mjs play /tmp/stairwell stairwell/sessions/second.json
node cli.mjs packet /tmp/stairwell                                      # one page for a new reader
```

| Command | Input | Does |
|---|---|---|
| `start` | request | Replays the baseline and creates `account.json`. The stop condition is required. |
| `open` | optional summary | Checks every link, replays the chosen version and prints the account. Writes nothing. |
| `try` | `by`, `version`, `path`, `premise`, `hypothesis`, `changed`, `expected: {wrong, says}` | Replays a version. |
| `test-premise` | as `try`, plus `vary: {start, values}` | Varies one start value to see whether any value could work. |
| `learn` | `by`, `says`, `next` | What the last attempt taught, and what to do next. Required before another attempt. |
| `decide` | `by`, `says` and one of `chooses`, `rejects`, `drops` (a premise), `continues` | An authored decision. |
| `correct` | a later request | Replaces the choices it names. |
| `propose`, `prefer`, `opine`, `ask` | `by`, `says`, and `id` or `about` | A premise, a person's preference, an agent's opinion, a question. |
| `end` | `by`, `says`, `because`: `budget`, `access` or `no-useful-attempt` | Ends the work. |
| `play` | a list of the steps above, each with `step` | Runs them in order. |
| `tell` | `{to, says}` and a receiver address | Sends a message to a receiver on this computer, at most once. |
| `packet`, `check` | none, the reader's answer | Prints the page, checks an answer. |

Exit codes: 0 done, 1 the project cannot be continued as it is or the answer fails, 2 the command could not run.

## What `experiment` holds

| Field | Meaning |
|---|---|
| `direction`, `outcome`, `people` | What is wanted, and who may say it. Each name is a `person` or an `agent`. |
| `links`, `versions` | A path inside the project and the revision it had. Never the content. |
| `task` | The outcome choice that lists how every row of the recurring task should end. |
| `proxies` | Other measurements, each with `better`: `higher` or `lower`. |
| `stop` | `plateau` (tries in a row on one premise without improving the task) and `attempts` (the budget). |
| `premises`, `decisions`, `judgements`, `questions`, `effects`, `end` | Written by the commands above. |

An entry in `attempts` adds the plan, the `inputs` hash, the `reference` version, `learned` and `next` to #1237's fields.

## Rules

- The task result, each proxy, a person's preference and an agent's opinion are separate. Only the task and the
  conditions decide what is best. An agent cannot choose a version that does worse on the task. A person can.
- Where the experiment stands is worked out from the saved replays each time, against the newest corrections.
- No attempt starts while the chosen version is missing, changed or replays differently. Other missing originals are
  shown and do not block.
- A plateau closes its premise to more tries until the premise is tested. A dropped premise and an exact version that
  was already tried stay closed.
- A new attempt stops one that is still running. A version whose folder differs before or after any of its replays
  stops its own attempt.
- A stopped attempt uses budget and is never a result. Ending the work never makes it reached.
- After the outcome is reached, another try needs a person to say that more work still helps. Words from before it
  was reached, or from before the latest correction, do not count.
- A summary is only compared with the account and reported as `stale`. Nothing is read from it.

## Limits

- The recording stands for the task. It cannot show how a person would react to a changed card.
- The account embeds the recorded action, because #1237's record does. The original is linked as well.
- A premise reworded under a new name counts as a new premise.
- `check` cannot tell whether an explanation is right. It prints what a person should look for.
- Names are taken as given. Nothing proves that a person really said something.
- Only one process at a time writes an account. A command that meets another one writing is refused, and has to be run
  again. If that happens at the end of a replay, the attempt stays stopped. If it happens after `tell` got its reply, the
  message stays `unknown`. A correction that arrives while a version is replayed is kept, and the replay is judged against it.
- A version runs as ordinary code with your permissions, and its revision covers only its own folder. If a
  replay leaves that folder different, its attempt is stopped, also when the version itself wrote there.
