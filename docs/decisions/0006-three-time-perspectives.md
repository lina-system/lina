# 0006. Past, present and future run separately over one record

**Accepted** · [Decision index](README.md) · [Cognition engine](../ARCHITECTURE.md#cognition-engine-moirai)

## The choice

An agent sends two invitations in one month, and both give the time in the wrong time zone. One event alone looks like a slip. Seen together, they call for a better method, and the agent needs that method before it writes the third invitation.

The cognition engine divides this work into three runs.

| Run | Starts | Writes |
| --- | --- | --- |
| Past, remembering | After a piece of work ends | Facts and consolidated memory |
| Present, gathering context | Right before an answer | Nothing in memory |
| Future, improving | When enough experience has built up | Ways of working |

All three read the same record, and none of them changes an original. Here the past run records both mistakes. The future run compares them and writes "name the time zone beside the time." The present run brings that up for the next invitation.

A direct correction from the person waits for none of them. The core stores it at once, and the next answer uses it.

## Alternatives

**Do everything in one pass after each turn.** One loop is simpler to build and has a single order of writes. But most turns add too little to reveal a pattern, and slow reflection delays plain remembering.

**Give each run its own store.** The runs could then change without affecting each other. A corrected time would have to reach three copies, and an answer could use the one that was missed.

## Consequences

Separate runs can overlap. A consolidated memory therefore records its sources and how far it had read. The present run also reads the originals that came later. Before saving, a run checks whether its sources have changed. If so, it rereads that part and overwrites nothing. A corrected fact also sends the interpretations and methods [built on it](0004-corrections-keep-both-times.md) back for review.

The three runs are not built. Today [one background loop](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/pages.md#background-refiners) runs the refiners and then the learning review for each agent. That review can also [write facts to Brain pages](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/learn.md#findings-proposals-offers-and-brain-knowledge), which this decision leaves to the past run. Beyond its briefing and learned findings, an agent must search for what its other sessions know. [Automatic recall](https://github.com/lina-system/lina/issues/2161) is missing.

[Separate cognition runs](https://github.com/lina-system/lina/issues/2195) tracks the work. Nobody has measured how much the split improves answers. Which run prevails when their conclusions disagree is also undecided.

A later change may adjust when each run starts. It must keep one shared record, untouched originals and a present run that leaves memory as it found it.
