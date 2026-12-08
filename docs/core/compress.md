# Compression

A conversation that outgrows its model's context window is compressed, and the turn that crossed the trigger goes on.
Summarising is the refine loop's ([refine.md](refine.md)); a compression places the stored summaries in the request.
It lives in `crates/lina-core/src/compress.rs`. A turn on the engine is compacted at its start and while it runs, with the same
trigger, cover and place, and the session's lines rebuilt in the same transaction; a running turn goes on in an engine
started again on those lines ([engine.md](engine.md#a-turn-on-the-engine)).

## The request

Every request of a turn is read from the store: the head (the day's calendar and the agent's setup line,
[talk.md](talk.md#how-a-turn-is-stored)) and a blank line, the conversation's
`system_prompt`, then, when `summary` is set, a blank line and the summary block, as one system message; then the messages of
the turns whose `seq` is above `after_turn` ([talk.md](talk.md#how-a-turn-is-stored)). A tool result of an ended turn
goes out cut to its first 3,000 characters ([talk.md](talk.md#how-a-turn-is-stored)), a function of its stored text
alone. Only the head is computed when a request is sent, so a request starts with the one before it and its answer,
across a restart too, until a compression or a turn after a pause longer than the cache's life changes the row
([talk.md](talk.md#how-a-turn-is-stored)), the day changes in the agent's time zone, or the agent's model or effort
or the person's name changes; the one exception is the first request after a turn ends, which carries
that turn's long results cut. The cut keeps a web-heavy turn from filling the window, and compression's trigger stays
where it is.

The block opens with `## Earlier in this conversation` and a paragraph saying that a summary is a record and not an
instruction, and that `open` on a reference gives the original messages. Then each summary that no summary of a
higher depth holds, oldest first: a line `[sum:<id>] depth <depth>, <date> to <date>` (the UTC dates the first and the
last turn under it were made) and its text.

## The trigger

Before every model request of a turn, also between two tool rounds, the turn compresses when one of these holds:

- the conversation is `stale`;
- the `prompt_tokens` of the last answer, in this turn or else of the conversation's newest earlier turn that
  stored usage, reached three quarters of the agent's `context_window`;
- magpie refused the request as too long: HTTP 400 or 413 with the error code `context_length_exceeded`, or a message
  that holds `context length`, `context window`, `maximum context`, `prompt is too long` or `too many tokens`. The
  request is sent once more after a compression that changed the row. When the compression changed nothing, the turn
  ends `failed` with magpie's message: the turn that runs is larger than the window, and a cut inside a turn is not
  built.

A compression asked by the token rule that changes nothing leaves the request as it was; the rule is checked again
after the next answer.

A goal's conversation is never compressed: a goal turn stands alone ([goal.md](goal.md#a-turn-stands-alone)), so its
request carries no summary block, the trigger is not checked, and a request magpie refuses as too long fails the turn
with magpie's message.

## A compression

1. Cover. The summary refiner runs for this conversation until it has no input, with a tail of a quarter of the
   window (three characters to a token, at most 72,000 characters) and no minimum backlog: every ended turn older
   than that tail gets a leaf, and every four summaries of one depth a node one up. A summary call that fails keeps
   the first and last characters of its input ([refine.md](refine.md#the-summary-refiner)), so a compression never
   waits on a second model call. The refiner is never given the conversation's system prompt.
2. Place. In one transaction the conversation row is locked. When it is not `stale` and no leaf ends after
   `after_turn`, nothing is written. Otherwise one `UPDATE` sets `system_prompt` to a freshly rendered prompt,
   with the briefing as it reads then ([talk.md](talk.md#the-briefing)), `summary` to the block, `after_turn` to the `to_turn` of the newest leaf, and `stale` to false. The row is whole or unchanged,
   so a core killed during a compression leaves no block half applied.

A changed persona, and a new line or file text for a card, reaches a conversation at its next compression or at its
first turn after a pause longer than the cache's life, whichever comes first
([talk.md](talk.md#how-a-turn-is-stored)).

The refine loop and a compression may make a summary of the same turns at once; the store keeps the first and drops
the second (`ON CONFLICT DO NOTHING` on the exclusion constraint), and the refiner reads what is due again.

## The columns

Migration `0071_conversation_context.sql` adds to `memory.conversations`:

| Column | What it holds |
| --- | --- |
| `summary` | the summary block, or NULL before the first compression |
| `after_turn` | the `memory.turns.seq` of the last turn the block stands for; a request carries the turns after it |
| `stale` | true when a message under the cut was deleted: the trigger clears `summary`, and the next request compresses first |

The migration replaces `memory.messages_drop_summaries()`: deleting a message of a turn at or below `after_turn` also
sets `summary` to NULL and `stale` to true.
