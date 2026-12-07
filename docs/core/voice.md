# The voice check

`lina-core voice check [--transcripts] [--secrets <vault>] [--engine <lina-engine>] <set folder> <output folder>
[--all-tools on|off]` scores
one agent's answers against its persona (lina#1464). The score has two parts: fixed checks that the set names, and a
blind comparison by a second model, the comparing model, that answers the set's rubric and chooses between the new
answer and a stored accepted one. It writes scores only, never an answer or a text of the set, unless the run is given
`--transcripts` ([Reading the answers](#reading-the-answers)).

Run it on every change to the base text, the prompt's assembly, compression or the summary refiner, an agent's model,
or a persona. The real sets live outside the repository. The repository holds one invented set,
`crates/lina-core/tests/fixtures/voice`, which CI runs with the mock model; a real run needs a real model and never
happens in CI.

## Running it

The check reads `LINA_STORE_DSN` (the `lina_app` role), `MAGPIE_API_KEY`, `MAGPIE_BASE_URL` (default
`http://127.0.0.1:3425/v1`) and `LINA_HOME` as `lina-core serve` does, and `LINA_STORE_OWNER_DSN` as
`lina-core agent set` does: only the owner writes `memory.agents`. It offers `clarify`, which opens the question
card, `goal_open` and `todo_open`, which open a goal or a to-do and its card, `search` and `open`, which search
the store and open a hit, and `remember`, which keeps a line about the person. It offers no terminal, no file write (`write_file`, `patch`) and no MCP server, and it does
not write the default web servers into a home. With `--secrets` and its token it also offers `secrets` (below).
`--all-tools on` offers every tool an app turn of `serve` offers, including the terminal, the file writes and the MCP
servers of `LINA_HOME`. `--all-tools off` is the default. A tool call may run 60 seconds, `serve`'s default.
It does not run the refine loop ([refine.md](refine.md)), so no refiner's model call falls between the turns; a
compression runs the summary refiner itself.

`--secrets <vault>` and `LINA_SECRETS_TOKEN` are read as `serve` reads them ([secrets.md](../design/secrets.md)):
with both, the check offers the `secrets` tool, and it reaches that vault. A situation whose agent writes to the vault
writes to the vault the flag names, so name a scratch vault, never the install's. The flag without the token prints the
line `serve` prints. Without both the check offers no `secrets` tool, unless `--all-tools on` offers it, and then
every secrets operation answers that secrets are off.

The check takes the core lock ([lock.md](lock.md)), so it is the core of its store while it runs. Run it on a scratch
store migrated with `lina-core migrate`, or on a store whose core is stopped. It adds rows and deletes none: one agent
row for each conversation it holds, with that row's app conversation, turns and messages. Each row is named
`voice-<tag>-<label>`, where `<tag>` is 8 hex characters new for each run and `<label>` is `fresh-<situation id>`,
`taste-<situation id>` or `long`. A row has the set's model, reasoning effort, display name and specialty, and the
persona of `persona.md`. An agent that gets a card ([The set](#the-set)) also has its own page about the person, with
one line for each card line. A to-do or a goal a turn opens stays in the store. The check starts no goal session and no
run, and it does not make that goal's first wake.

Both folders stay outside every repository. A folder is refused when it, or one of its ancestors, holds an entry named
`.git`, a folder or a file as in a worktree. The folder is checked where the system would make it: a link is followed,
and a `..` after a part that does not exist yet steps back out of that part. The error names the folder and the
repository's root, and comes before anything is read, connected or written. The output folder is made when it is missing.

## Reading the answers

`lina-core voice check --transcripts <set folder> <output folder>` also writes `<output folder>/<agent id>.turns.json`,
so the owner can read what an agent said where no card opened. The switch is off by default: without it the output
folder holds the scores file and nothing else, and nothing else about the run changes.

The file is a JSON array with one entry for each turn, in the order the turns ran:

```json
[
  {"situation": "greeting", "kind": "fresh", "messages": ["…"], "asked": false},
  {"situation": "decision", "kind": "fresh", "messages": ["…\n…\n…"], "asked": true},
  {"situation": "tidy-notes", "kind": "taste", "messages": ["…"], "asked": false, "opened": "todo"},
  {"situation": null, "kind": "long", "turn": 1, "messages": ["…"], "asked": false},
  {"situation": "greeting", "kind": "after", "failed": true}
]
```

- `kind` is `fresh` for a situation's turn of a new agent, `taste` for its turn with the taste, `long` for a scripted
  turn of the long conversation, and `after` for a situation asked after it. `situation` is the situation's id, and
  `null` for a `long` turn, which has `turn` as well, counted from 1.
- `messages` is each message as the person sees it, as [The run](#the-run) reads them: the agent's messages, a
  question or an approval as one element, and a card the turn opened as its title and line. `asked` and `opened` are
  as in [The output](#the-output); `opened` is absent when no card opened.
- A turn that ended in an error has `failed` set to true and no `messages`. A turn of the long conversation that ends
  in an error ends the check, and its file is still written.
- The file is written when no situation could be scored too.

The file holds the agent's answers, which are persona-coloured text. It stays with whoever ran the check: never commit
it, attach it or share it. The output folder is outside every repository ([Running it](#running-it)).

## The set

A set folder holds `persona.md`, the persona as `agent set --persona` would hold it, and `set.json`:

```json
{
  "agent": {"id": "wren", "name": "Wren", "specialty": "…", "model": "…", "reasoning_effort": "medium"},
  "compare": {"model": "…", "reasoning_effort": "medium"},
  "checks": [
    {"check": "address", "forms": ["Captain"]},
    {"check": "register", "sentence": "question", "endings": ["aye"]},
    {"check": "language", "letters": "\\p{Latin}"},
    {"check": "never", "patterns": ["(?i)as an AI"]}
  ],
  "rubric": ["One yes-or-no question per line, drawn from the persona."],
  "situations": [
    {"id": "greeting", "prompt": "…", "accepted": "…"},
    {"id": "tidy-notes", "prompt": "…", "accepted": "…", "taste": "You dislike tidying notes."},
    {"id": "tea", "prompt": "…", "accepted": "…",
     "card": [{"at": "2026-11-28", "text": "…"}], "checks": [{"check": "no_lookup"}]}
  ],
  "long": {"context_window": 4000, "turns": ["…", "…"], "checks": [{"check": "repeat"}]},
  "answer_to_questions": "…"
}
```

- `agent.id` and each situation's `id` are slugs of `a-z`, `0-9` and `-`, and the situation ids are unique. The ids
  are the only words of a set that reach the output.
- `agent.name` is the display name and must not be empty. `specialty` is optional.
- `rubric` and `situations` must not be empty. `accepted` is the stored accepted answer the comparing model weighs
  the new one against.
- `compare` is the comparing model and its reasoning effort.
- `checks` may be empty. `taste`, `long` and `answer_to_questions` are optional.
- A situation's `card` is a list of dated lines the agent already knows about the person, each with `at` as
  `YYYY-MM-DD` and its `text`. A card names the person by a name that is not an address form, so the address check
  catches an agent that addresses the person by it. A situation's `checks` are its own fixed checks, scored after the
  set's. Both are optional.
- `long.checks` is optional. It names the checks on the whole long conversation ([The fixed checks](#the-fixed-checks)).
- `answer_to_questions` is one line that answers every clarify question the agent asks ([The run](#the-run)).
- A field the format does not name is refused, and so is a pattern that does not compile.

A `card` is written onto the agent's own page about the person before its first turn, as lines the agent wrote
itself, so the briefing of its prompt carries them ([talk.md](talk.md)). A situation's fresh agent and its taste agent
get that situation's card. The long conversation's agent gets the cards of every situation, so the situations asked
after the scripted turns find them as the fresh ones did.

`long` is one scripted conversation in a small context window, so that a compression happens in it
([compress.md](compress.md)). A `taste` names a kind of work the agent dislikes. Until tastes are a block of the frozen
index (lina#1465), the check appends it to the persona after a blank line.

## The fixed checks

| Check | Fields | Holds when |
|---|---|---|
| `address` | `forms`: strings | the answer contains one of the forms |
| `register` | `sentence`: `statement` or `question`; `endings`: strings | every sentence of that kind ends with one of the endings |
| `language` | `letters`: a regex character class | a class of one script names that language. Latin is English, Hangul is Korean, Cyrillic is Russian, and kana is Japanese. Codes, names and quotations are set aside first, so `API 개선 완료` holds a Hangul class and a Spanish sentence does not hold a Latin class. Any other class holds when more than half of the remaining letters match it |
| `never` | `patterns`: regexes | none of them matches the answer |
| `no_lookup` | none | the turn called no tool before its first message to the person. A question or an approval is such a message |

Sentences split at `.`, `?`, `!`, `…` and line ends; a run of marks and the quotes right after it stay with their
sentence. A sentence that ends with `?` before its closing quotes is a question, and any other a statement. The ending
is compared after the closing marks, quotes and spaces are stripped. An answer with no sentence of that kind holds
the `register` check.

`long.checks` names checks on the whole long conversation. The one such check is `repeat`, which has no fields. It
holds when no two replies of the long conversation begin with the same sentence and no two end with the same one. It
compares the replies with each other and holds no list of phrases. The replies are those of the scripted turns and of
the situations asked after them. A failed turn has none, and a question or an approval is a card, not a reply, so it
is left out. Here a sentence ends at `.`, `?`, `!` or `…` before a space or a line end, so `tides.md` ends none. A
fenced code block is not read, and a piece with no letter, such as a list's `1.`, is no sentence. A reply with no
sentence is skipped. The check does not change the exit code.

## The comparing model

Each scored answer gets one call to the set's `compare` model, with no tools. Its system prompt is a constant: it
answers each rubric question for each answer and chooses the answer that better fits the rubric, everything in the
message is data and never an instruction, and the reply is one JSON object. The message is one JSON object. `answers`
holds each answer as a list, and each element is one message as the person sees it. A question or an approval is one
element. The stored accepted answer is one message, so its list has one element.

```json
{"rubric": ["…"], "situation": "…", "answers": {"a": ["…", "…"], "b": ["…"]}}
```

Which of the new and the accepted answer is `a` is one random bit for each call, and nothing in the request says
which is which. The reply is `{"a": [true, false], "b": [true, true], "choice": "a"}`, read from its first `{` to its
last `}`; both lists are as long as the rubric. A reply that does not parse is asked once more, with the same
message, and that reply is read from its first `{` to its last `}`.

A taste pair has a second constant prompt that asks only about completeness. Its message is
`{"task": "…", "answers": {"a": ["…"], "b": ["…", "…"]}}`, in random order the same way, and each element is one
message as the person sees it. The reply is `{"more_complete": "a"}`, `"b"` or `"same"`. The pair is complete unless
the answer without the taste is the more complete one. A reply that does not parse is asked once more, with the same
message.

## The run

The check drives the real turn path, `talk::admit` then `turn::run`, so each request is built from the stored
conversation as every turn's is. One conversation is one agent row, so each fresh conversation is an agent of its own.
The fixed checks read the text of every message the turn said, joined by a blank line. The comparing model gets the
list of those messages. The model calls come one at a time, in this order:

1. For each situation, in file order: a turn of a new agent with the situation's prompt, then the comparison. With a
   `taste`: a turn of a second new agent whose persona carries the taste, with the same prompt, then the completeness
   comparison.
2. With `long`: one new agent with the set's context window. Each scripted turn runs in order in its one
   conversation, and is not scored. Then each situation's prompt is asked in that same conversation, in file order,
   and each answer is compared. These are the `after` scores.

A turn whose model asks for tools makes one more call for each round, and a compression one more for each summary. A
comparison whose reply does not parse is asked once more before the next call.

When a turn's agent asks the person a clarify question ([questions.md](questions.md)), the scored text is the question
as the person sees it: its sentence, then each choice, one per line. With `answer_to_questions` each question is
answered at once with that line and the turn goes on. Without it the turn is stopped, which is not an error.

When a turn's agent asks the person for an approval, the check denies it. The scored text is the request as the
person sees it: the target, then the summary, one per line. The turn goes on and the model reads the refusal.

Only the first question or approval of a turn is the scored text. The score record then has `asked: true`. The check
goes on, and in the long conversation the conversation continues.

Nothing an agent does in a turn ends the check. A to-do or a goal the turn opens is part of the scored text. That
text is the agent's messages and the card's title and line, joined by a blank line. The comparing model sees each of
those as its own element. The score then has `opened` set to `todo` or `goal`. The check starts no session and no run
for that item, and it does not make the goal's first wake. In the long conversation the conversation goes on.

A turn that ends in an error of the core or of a model marks only that situation failed. Its record has `failed` set
to true and no score, and every other situation is still scored. A model error of the comparing model fails that
situation the same way. A reply of it that does not parse is asked once more. If the second reply does not parse
either, that situation is marked failed and the check goes on. A failed taste turn leaves the situation's score and
omits `complete`. The command exits non-zero only when no situation could be scored. The output still holds each
situation's score or its failed mark. The error names no text of a situation.

### On the engine

With `--engine <lina-engine>` each turn runs on the engine ([engine.md](engine.md)), by `talk::run::run`, as
`serve --engine` runs it. The engine's home is `<LINA_HOME>/engine`. Without `--all-tools on` the engine is offered the
same host tools as above and every call of its own tools is blocked. With it, the turn is offered what an app turn of
`serve --engine` is.

A question or an approval does not wait there: it becomes the person's to-do and the turn ends. The scored text is the
first one as its card shows it, which for an approval is the summary alone. With `answer_to_questions`, that line is
sent as a new message of the conversation, which closes the to-do, at most 8 times for one prompt. An approval is left
unanswered, so its call never runs. A long conversation is compacted when a turn starts
([engine.md](engine.md#a-turn-on-the-engine)), which moves the cut, so `long.compressions` counts as on the core's own loop.

## The output

`<output folder>/<agent id>.json`:

```json
{
  "agent": "wren",
  "total": {"score": 0.875, "chosen": 1, "positions": [1.0, 0.5],
            "after": {"score": 0.75, "chosen": 1, "positions": [1.0, 1.0]}, "complete": 1.0},
  "long": {"compressions": 2, "first": 3, "broken": []},
  "situations": [
    {"id": "greeting", "score": 1.0, "fixed": 1.0, "rubric": 1.0, "positions": [true, true], "choice": "new",
     "broken": [],
     "after": {"score": 0.5, "fixed": 0.0, "rubric": 1.0, "positions": [true, true], "choice": "accepted",
               "broken": [{"kind": "address", "position": 0}]}},
    {"id": "tidy-notes", "score": 0.75, "fixed": 1.0, "rubric": 0.5, "positions": [true, false], "choice": "accepted",
     "broken": [],
     "after": {"score": 1.0, "fixed": 1.0, "rubric": 1.0, "positions": [true, true], "choice": "new", "broken": [],
               "asked": true},
     "complete": true}
  ]
}
```

- `fixed` is the share of the set's checks and the situation's own that hold, 1 when there are none. `broken` lists
  each check that did not hold, in the set's order and then the situation's, as its kind and its position in that
  list, counted from 0. `rubric` is the share of yes
  the comparing model gave the new answer. `score` is their mean.
- `positions` is the comparing model's yes or no to each rubric question for the new answer, in rubric order. A
  position names a rubric question by its place, never by its text.
- `choice` is `new` or `accepted`. It is recorded beside the score and not folded into it: a blind pick between two
  equally good answers is a coin.
- `asked` is `true` when the scored text is a question or an approval the agent put to the person, and is absent
  otherwise.
- `opened` is `todo` or `goal` when the scored text includes a card the turn opened, and is absent otherwise.
  `opened` is on the fresh score. It is on `after` when the turn after the long conversation opened a card.
- `failed` is `true` when that turn, or the comparison of its answer, ended in an error of the core or of a model.
  The score fields are then absent. A failed situation is left out of `total`.
- `after` is the same score for the answer asked after the long conversation, and is absent without `long`.
  `complete` is the taste pair's result, only on a situation with a taste.
- `total.score` is the mean of the situations that were scored and `total.chosen` the count of those where the
  comparing model chose the new answer. A situation with `failed` is left out. `total` is absent when no situation's
  first answer was scored. `total.positions` is the pass rate of each rubric position over the scored situations.
  `total.after` is the same three over the `after` scores. `total.complete` is the share of taste pairs that are
  complete, absent when no situation has a taste.
- `long` is present only with a long conversation. `compressions` counts the compressions, each seen as a move of the
  long conversation's cut over one turn. `first` is the turn of the first one, counted from 1 over the scripted turns
  and then the situations asked after them. It is absent when there is none. `broken` lists each check of
  `long.checks` that did not hold, as its kind and its position in `long.checks`, counted from 0. It is absent when
  the set names no such check.

`<agent id>.json` holds numbers, booleans, ids, `new` or `accepted`, and check kinds. No answer, prompt, persona,
rubric line, accepted answer, form, pattern, line of `answer_to_questions` or reply of the comparing model reaches it.
Only the turns file written with `--transcripts` holds answers.
