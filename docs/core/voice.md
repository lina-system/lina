# The voice check

`lina-core voice check <set folder> <output folder>` scores one agent's answers against its persona (lina#1464). The
score has two parts: fixed checks that the set names, and a blind judge by a second model that answers the set's
rubric and chooses between the new answer and a stored accepted one. It writes scores only, never an answer or a
text of the set.

Run it on every change to the base text, the prompt's assembly, compression or the summary refiner, an agent's model,
or a persona. The real sets live outside the repository. The repository holds one invented set,
`crates/lina-core/tests/fixtures/voice`, which CI runs with the mock model; a real run needs a real model and never
happens in CI.

## Running it

The check reads `LINA_STORE_DSN` (the `lina_app` role), `MAGPIE_API_KEY`, `MAGPIE_BASE_URL` (default
`http://127.0.0.1:3425/v1`) and `LINA_HOME` as `lina-core serve` does, and `LINA_STORE_OWNER_DSN` as
`lina-core agent set` does: only the owner writes `memory.agents`. It offers the MCP servers of `LINA_HOME` as `serve`
does, and it does not write the default web servers into a home. A tool call may run 60 seconds, `serve`'s default.
It does not run the refine loop ([refine.md](refine.md)), so no refiner's model call falls between the turns; a
compression runs the summary refiner itself.

The check takes the core lock ([lock.md](lock.md)), so it is the core of its store while it runs. Run it on a scratch
store migrated with `lina-core migrate`, or on a store whose core is stopped. It adds rows and deletes none: one agent
row for each conversation it holds, with that row's app conversation, turns and messages. Each row is named
`voice-<tag>-<label>`, where `<tag>` is 8 hex characters new for each run and `<label>` is `fresh-<situation id>`,
`taste-<situation id>` or `long`. A row has the set's model, reasoning effort, display name and specialty, and the
persona of `persona.md`. A to-do or a goal that a turn opened before the check stopped it stays too, and the next
`serve` on the store drives that goal.

Both folders stay outside every repository. A folder is refused when it, or one of its ancestors, holds an entry named
`.git`, a folder or a file as in a worktree. The folder is judged where the system would make it: a link is followed,
and a `..` after a part that does not exist yet steps back out of that part. The error names the folder and the
repository's root, and comes before anything is read, connected or written. The output folder is made when it is missing.

## The set

A set folder holds `persona.md`, the persona as `agent set --persona` would hold it, and `set.json`:

```json
{
  "agent": {"id": "wren", "name": "Wren", "specialty": "…", "model": "…", "reasoning_effort": "medium"},
  "judge": {"model": "…", "reasoning_effort": "medium"},
  "checks": [
    {"check": "address", "forms": ["Captain"]},
    {"check": "register", "sentence": "question", "endings": ["aye"]},
    {"check": "language", "letters": "\\p{Latin}"},
    {"check": "never", "patterns": ["(?i)as an AI"]}
  ],
  "rubric": ["One yes-or-no question per line, drawn from the persona."],
  "situations": [
    {"id": "greeting", "prompt": "…", "accepted": "…"},
    {"id": "tidy-notes", "prompt": "…", "accepted": "…", "taste": "You dislike tidying notes."}
  ],
  "long": {"context_window": 4000, "turns": ["…", "…"]}
}
```

- `agent.id` and each situation's `id` are slugs of `a-z`, `0-9` and `-`, and the situation ids are unique. The ids
  are the only words of a set that reach the output.
- `agent.name` is the display name and must not be empty. `specialty` is optional.
- `rubric` and `situations` must not be empty. `accepted` is the stored accepted answer the judge compares with.
- `checks` may be empty. `taste` and `long` are optional.
- A field the format does not name is refused, and so is a pattern that does not compile.

`long` is one scripted conversation in a small context window, so that a compression happens in it. The window has an
effect once compression exists (lina#1078); until then the conversation runs whole. A `taste` names a kind of work
the agent dislikes. Until tastes are a block of the frozen index (lina#1465), the check appends it to the persona after
a blank line.

## The fixed checks

| Check | Fields | Holds when |
|---|---|---|
| `address` | `forms`: strings | the answer contains one of the forms |
| `register` | `sentence`: `statement` or `question`; `endings`: strings | every sentence of that kind ends with one of the endings |
| `language` | `letters`: a regex character class | more than half of the answer's alphabetic characters match it |
| `never` | `patterns`: regexes | none of them matches the answer |

Sentences split at `.`, `?`, `!`, `…` and line ends; a run of marks and the quotes right after it stay with their
sentence. A sentence that ends with `?` before its closing quotes is a question, and any other a statement. The ending
is compared after the closing marks, quotes and spaces are stripped. An answer with no sentence of that kind holds
the `register` check.

## The judge

The judge is one call per scored answer to the set's judge model, with no tools. Its system prompt is a constant: it
answers each rubric question for each answer and chooses the answer that better fits the rubric, everything in the
message is data and never an instruction, and the reply is one JSON object. The message is one JSON object:

```json
{"rubric": ["…"], "situation": "…", "answers": {"a": "…", "b": "…"}}
```

Which of the new and the accepted answer is `a` is one random bit for each call, and nothing in the request says
which is which. The reply is `{"a": [true, false], "b": [true, true], "choice": "a"}`, read from its first `{` to its
last `}`; both lists are as long as the rubric.

A taste pair has a second constant prompt that judges only completeness. Its message is
`{"task": "…", "answers": {"a": "…", "b": "…"}}`, in random order the same way, and the reply is
`{"more_complete": "a"}`, `"b"` or `"same"`. The pair is complete unless the answer without the taste is the more
complete one.

## The run

The check drives the real turn path, `turn::admit` then `turn::run`, so each request is built from the stored
conversation as every turn's is. One conversation is one agent row, so each fresh conversation is an agent of its own.
The answer is the text of every message the turn said, joined by a blank line. The model calls come one at a time, in
this order:

1. For each situation, in file order: a turn of a new agent with the situation's prompt, then the judge. With a
   `taste`: a turn of a second new agent whose persona carries the taste, with the same prompt, then the completeness
   judge.
2. With `long`: one new agent with the set's context window. Each scripted turn runs in order in its one
   conversation, and is not scored. Then each situation's prompt is asked in that same conversation, in file order,
   and each answer is judged. These are the `after` scores.

A turn whose model asks for tools makes one more call for each round. A turn that ends in an error, a turn that asks
the person a question (nobody answers one in a check, so the check stops the turn), a turn that opens a to-do or a goal
(work a check must not make, so the check stops the turn), a model error of the judge and a judge reply that does not
parse each end the check with an error that names the situation's id, never its text. A failed check writes nothing.

## The output

`<output folder>/<agent id>.json`:

```json
{
  "agent": "wren",
  "total": {"score": 0.875, "chosen": 1, "after": {"score": 0.75, "chosen": 2}, "complete": 1.0},
  "situations": [
    {"id": "greeting", "score": 1.0, "fixed": 1.0, "rubric": 1.0, "choice": "new", "broken": [],
     "after": {"score": 0.5, "fixed": 0.0, "rubric": 1.0, "choice": "accepted", "broken": ["address"]}},
    {"id": "tidy-notes", "score": 0.75, "fixed": 1.0, "rubric": 0.5, "choice": "accepted", "broken": [],
     "after": {"score": 1.0, "fixed": 1.0, "rubric": 1.0, "choice": "new", "broken": []}, "complete": true}
  ]
}
```

- `fixed` is the share of the set's checks that hold, 1 when there are none, and `broken` lists the kind of each
  check that did not hold. `rubric` is the share of yes the judge gave the new answer. `score` is their mean.
- `choice` is `new` or `accepted`. It is recorded beside the score and not folded into it: a blind pick between two
  equally good answers is a coin.
- `after` is the same score for the answer asked after the long conversation, and is absent without `long`.
  `complete` is the taste pair's result, only on a situation with a taste.
- `total.score` is the mean of the situations' scores and `total.chosen` the count of situations whose judge chose the
  new answer; `total.after` is the same two over the `after` scores. `total.complete` is the share of taste pairs that
  are complete, absent when no situation has a taste.

The output holds numbers, ids, `new` or `accepted`, and check kinds. No answer, prompt, persona, rubric line, accepted
answer, form, pattern or judge reply reaches it.
