# 0005. Memory keeps who said it and is built from originals

**Accepted** · [Decision index](README.md) · [Context and memory model](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/pages.md#context-and-memory-model)

## The choice

Someone tells their agent, "The rehearsal room is freezing, and the drummer says it's booked until May." A summary shortens this to "The room is cold and booked until May." In March the person asks for a rehearsal there in April. An agent that remembers the summary says the room is taken. An agent that remembers who said what knows that the booking is the drummer's account and checks the calendar.

Memory keeps what the person experienced, what they heard from someone else and what the agent inferred apart. Each entry names who said it and when. LINA forms memories by reading the original messages. A summary only helps it find them.

Repetition adds no evidence. The drummer's remark counts once, even after two summaries and three agents have repeated it.

## Alternatives

**Build memory from conversation summaries.** This reads less text and costs less. But a summary has already dropped details such as the speaker, an amount or a condition. Each further summary can lose more, and the memory cannot show what is missing.

**Store one clean fact without its origin.** Short facts are easy to search and fit into any prompt. When two of them disagree, nothing shows which one was a guess. A wrong reading of the person can then pass for something they said.

## Consequences

Every summary has to lead back to its originals, and every memory has to cite them. This costs storage and more model reading. When an agent changes its view, it keeps the earlier reading as history and stops using it as the person's current view. [Corrections](0004-corrections-keep-both-times.md) and [forgetting](0003-forget-originals-keep-later-understanding.md) follow the same links.

Refined memories already cite originals, and `open` expands a summary to the messages behind it. The code still differs from this decision in two places.

- The agent runtime should write conversation summaries. Today the memory module's [summary refiner](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/pages.md#background-refiners) writes them. The [memory model issue](https://github.com/lina-system/lina/issues/1923) tracks the move.
- `remember` [refuses a line](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/pages.md#whose-words-a-line-rests-on) that rests only on forwarded text, and agents are told to leave out quotes and guesses. Hearsay with a named speaker and guesses marked as guesses still need a place.

Nobody has tested how well a mixed sentence like the one above is separated, or whether amounts and dates survive several layers of summaries. How to link an old interpretation to the current one is [open research](https://github.com/lina-system/lina/issues/2163).

A later change may replace the summarizer or the search method. It must preserve the path from a memory to the original words and their speaker.
