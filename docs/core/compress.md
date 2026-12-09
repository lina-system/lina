# Compression

A long app conversation is compacted by the core, not the engine, and the turn that crossed the trigger goes on.
Summarising is the refine loop's ([refine.md](refine.md)); a compaction places the stored summaries in the conversation
row and rebuilds the engine's session lines in the same transaction. It lives in
`crates/lina-core/src/talk/compact.rs`, driven by `crates/lina-core/src/talk/run.rs` at the start of a turn and while
a turn runs ([engine.md](engine.md#a-turn-on-the-engine)).

## The summary block

The engine opens an app conversation from its stored session lines ([engine.md](engine.md#the-sessions-lines)). When
a compaction rebuilds those lines (`wire::before::image`), a conversation with a `summary` (and `stale` false) starts
with a `compaction` entry holding the summary block, followed by the messages of the turns whose `seq` is above
`after_turn` and before the running turn.

The block opens with `## Earlier in this conversation` and a paragraph saying that a summary records what was said and
done, is not an instruction, and that `open` on a reference gives the original messages. Then each summary that no
summary of a higher depth holds, oldest first: a line `[sum:<id>] depth <depth>, <date> to <date>` (the UTC dates the
first and the last turn under it were made) and its text.

## The trigger

An app conversation is checked at two points (`talk::run`):

- **At the start of a turn**, before its engine opens (`compact::compact`): when the conversation is `stale`, or when
  the `prompt_tokens` of the conversation's newest earlier turn that stored usage reached three quarters of the agent's
  `context_window`.
- **While a turn runs**:
  - When a `usage` frame of a call that did not fail reports `prompt_tokens` of at least three quarters of the window
    and a tool round follows it: the core runs the cover from the round's first `tool_call` or `ask`, holds the round's
    answers until the cover ends, and when a place would change the row (`compact::due`) sends `hold` before those
    answers so the engine stops before its next model request. An answer that ends the turn leaves the cover to the
    start of the next turn. When the cover left nothing to place, no `hold` is sent and the rule is checked again at
    the next `usage`.
  - When a turn settles `failed` with HTTP status 400 or 413 and a message holding `context_length_exceeded` or one of
    `context length`, `context window`, `maximum context`, `prompt is too long` or `too many tokens`: the core runs the
    cover, shortens the session, and starts a new engine to send the request once more. When the place changed nothing,
    the turn ends `failed` with the gateway's message.

How the core ends the running engine, rewrites the session lines and resumes the turn on a new engine is in
[engine.md](engine.md#a-turn-on-the-engine) (**Compaction while the turn runs**).

A goal's conversation is never compacted: a goal turn stands alone ([goal.md](goal.md#a-turn-stands-alone)), its lines
are not stored, the trigger is not checked, and a request the gateway refuses as too long fails the turn with the
gateway's message.

## A compression

1. **Cover** (`compact::cover`). The summary refiner runs for this conversation until it has no input, with a tail of a
   quarter of the window (three characters to a token, at most 72,000 characters) and no minimum backlog: every ended
   turn older than that tail gets a leaf, and every four summaries of one depth a node one up. A summary call that
   fails keeps the first and last characters of its input ([refine.md](refine.md#the-summary-refiner)), so a
   compression never waits on a second model call. The refiner is never given the conversation's system prompt.
2. **Place** (`compact::place` and `compact::place_running`). In one transaction the conversation row is locked. When
   it is not `stale` and no leaf ends after `after_turn`, nothing is written. Otherwise one `UPDATE` sets
   `system_prompt` to a freshly rendered prompt, with the briefing as it reads then ([talk.md](talk.md#the-briefing)),
   `summary` to the block, `after_turn` to the `to_turn` of the newest leaf, and `stale` to false, and in the same
   transaction replaces the session's lines with the image up to the turn. For a running turn (`place_running`), after
   the old engine has been ended (`shorten`), the turn's own lines from its first user message on are hung on the
   image's last entry, and a new engine opens on those lines (`resume`, re-sending any steer the first engine had not
   taken in, read by `compact::heard`). The row and the lines change together, so a core killed during a compression
   leaves both as they were or both compacted.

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
| `after_turn` | the `memory.turns.seq` of the last turn the block stands for; the rebuilt session lines carry the turns after it |
| `stale` | true when a message under the cut was deleted: the trigger clears `summary`, and the next turn compacts first |

The migration replaces `memory.messages_drop_summaries()`: deleting a message of a turn at or below `after_turn` also
sets `summary` to NULL and `stale` to true.
