# Request kinds

`talk` sorts each request of the person by kind ([ARCHITECTURE.md](../../ARCHITECTURE.md#core-domains)). A request is one message the person sends to an agent. Its kind is what the person wants done, not the topic. The person never names a skill and never sees the route. They see the kind only as a short label, and only where the agent commits to something ([cards.md](../design/cards.md#kind-label)).

## The table

[`library/kinds.yaml`](../../library/kinds.yaml) is the only place a kind is defined. Each row holds the kind's `key`, the `phrase` a client shows as its label, its `route`, a `when` line, and the `skills` its steps come from. The file also holds the `rules` for telling two kinds apart.

| Route | Meaning |
| --- | --- |
| `answer` | The base rules are enough. The agent answers in the turn. |
| `chat` | The kind has steps, and the agent follows them inside the conversation. |
| `goal` | The work runs in a goal. |

`lina-core` reads the table when it is built. Nothing under `LINA_HOME` is read for kinds, so a file written at runtime cannot add or change one. A change to the table is a pull request.

## How a request is sorted

The agent's own model names the kind inside its turn, with the `kind` tool. There is no separate sorter and no model call before the turn's first one.

- **Offered to.** Every conversation turn. A goal session does not have the tool.
- **Call.** `kind` takes the kind's `key`, an optional `reading` (one line, when the request had two readings and the agent took the likelier one without asking), and an optional `corrects` (true when the message corrects how the agent sorted or handled the person's previous request).
- **Stored.** On the person's message of that turn, as `native.kind`. A second call in the turn replaces the first.
- **Result.** The kind's phrase, the skills of that kind the agent may load now, and one sentence on what comes next. For `apply-a-decision` the sentence is to say in one line what the decision approves and then act on it. A skill the agent's role may not start, and any skill that is not in the table, is never listed.
- **No kind named.** The turn runs on the base rules, as before this change. Plain talk is meant to go this way: a status, a catch-up, a simple explanation, a chat, a decision that starts nothing.

## Where a label appears

A label is the kind's `phrase`. The core stores it as `native.kind_label` on the one message it sits above, and sends it as `kind_label` on that message in the `message.started` frame and in the history.

| Commitment | What carries the label | Rule in the core |
| --- | --- | --- |
| The agent opens a goal | The goal's card | `goal_open` needs a `kind`. A call without one opens no goal and no card. |
| The agent shows an approval-floor card | That card | A turn that holds a message of the person must have named a kind. With none, the call is refused, no card opens, and the agent is told to name the kind and make the same call again. A turn the person did not open (a routine, a note from the core) holds no request to sort, so its card opens with no label. |
| The agent starts work | One reply of the turn | The named kind has steps (route `chat` or `goal`) and a call that does more than look something up started: a command, a file write, a todo, a routine, a record. Reading a file, a page or a skill, searching, and asking the person start no work. |
| The agent read an ambiguous request one way | One reply of the turn | `kind` was called with a `reading`. |

- A plain answer never carries a label: a turn that names no kind, or names a kind with route `answer` without a `reading`, has none.
- At most one reply of a turn carries a label, and no reply after the turn opened a goal does. A goal card and an approval-floor card carry their own, so a turn that starts work and then shows a card has the label on both.
- Whether a call asks first is decided by Permissions alone ([permissions.md](permissions.md)). The kind never lets an act run that would have asked, never skips a card and never counts as approval; it only makes the card wait for one more call when the turn has not named it. A call that an earlier approval already lets through needs no kind.
- A label is display only. No client can change the kind from it.

## Corrections

When the person corrects how a request was sorted ("not that, I meant ..."), the agent names the kind they meant and sets `corrects`. The core writes one row of `memory.corrections` with `about = 'sorting'`: the person's words, their message, the kind that was given (or none) and the kind that was meant. A turn holds at most one such row. The next turn of that agent starts with a short note (`[LINA kinds]`) that lists its newest five sorting corrections whenever one of them has not been told in that conversation, so a request like them is sorted the person's way. The note is a stored row of that turn, sent with the turn's opening message, so the system prompt and the earlier rows stay the same bytes. The person never sees it.

## How the sorter was chosen

A test set of labelled real requests, kept outside the repository, compared the sorters below. Two labellers from different model vendors labelled every request on their own (kind agreement 87.1%, Cohen's kappa 0.858; route agreement 82.2%, kappa 0.689), and a person-led pass decided the rows where they differed. The set was split into development and held-out rows before any sorter was built. Every sorter was built from the development rows only and frozen before the 235 held-out rows were scored.

Budgets, as the delay a sorter adds before the turn's first model call (95th percentile):

| Channel | Budget |
| --- | --- |
| Voice | 300 ms |
| Glasses | 300 ms |
| App | 1,000 ms |
| Telegram | 1,500 ms |

Held-out results:

| Sorter | Kind right (18 kinds) | Right, with the five base kinds as one | Wrong kind with steps named | Added delay, p50 / p95 | Voice | Glasses | App | Telegram | Cost for 1,000 sorts |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Rules (word and pattern table) | 47.2% | 61.7% | 23.0% | 0 / 0 ms | pass | pass | pass | pass | 0 |
| Embeddings with nearest examples, invented English examples | 34.8% | 49.9% | 31.5% | 1,013 / 8,271 ms | fail | fail | fail | fail | not listed |
| Embeddings with nearest examples, invented English and Korean | 43.1% | 53.6% | 31.3% | 1,036 / 5,060 ms | fail | fail | fail | fail | not listed |
| Embeddings with nearest examples, plus the development rows | 44.8% | 59.4% | 17.7% | 1,008 / 2,464 ms | fail | fail | fail | fail | not listed |
| Small model, `claude-haiku-5-5` | 61.8% | 70.8% | 11.6% | 1,756 / 3,122 ms | fail | fail | fail | fail | $0.87 |
| Small model, `gpt-6-luna` | 67.0% | 74.6% | 14.3% | 1,196 / 1,686 ms | fail | fail | fail | fail | $0.70 |
| Large model, `claude-opus-5-5` | 86.7% | 88.4% | 4.0% | 1,807 / 3,601 ms | fail | fail | fail | fail | $32.00 |
| Nearest examples, else the small model | 52.9% | 66.0% | 15.0% | 1,629 / 4,394 ms | fail | fail | fail | fail | sum of its parts |
| In the turn (the agent's own model, `claude-opus-5-5`) | 47.9% | 84.0% | 3.6% | 0 / 0 ms | pass | pass | pass | pass | no extra call |

In the turn, the tool adds about 1,665 prompt tokens to each request of a turn, in the cached tool list. The kind was named on 75% of the requests that need steps in the conversation and on 86 to 90% of the requests that become a goal, and 85 to 88% of the named kinds were right. Almost every kind was named in the turn's first step beside the lookups the turn starts anyway; 2 to 6 turns of 235 took one more model round for it.

**Chosen: in the turn.** The rule fixed before the run was: drop every sorter that breaks a budget, take the lowest mean mistake cost, and when two are inside each other's interval take the simpler one. Applied as written, that rule picks the rule table: it and the in-turn way are the only two inside every budget, and their mistake costs (0.766 and 0.694) are inside each other's interval. The in-turn way was chosen instead, by a second measure that was written down after the development pilots and before any held-out row was scored: with the five kinds the base rules cover counted as one class, the mistake cost is 0.291 against 0.596 and the intervals do not overlap, and the rule table names a wrong kind with steps on 23.0% of requests against 3.6%. This is a departure from the registered rule.

Limits of the result:

- The labels come from models, and one labeller is the model of the large-model and in-turn rows, which may flatter them.
- The in-turn row is one simulated first step with the real base text and tool list, not the engine, and only `claude-opus-5-5` was run.
- The requests are one person's, mostly Korean.
- About one request in four that needs steps gets no kind in the turn and runs on the base rules, as before this change.
