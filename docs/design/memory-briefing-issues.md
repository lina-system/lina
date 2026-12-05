# Build issues of the memory design: drafts

Drafts of the six new build issues of [memory-briefing.md](memory-briefing.md), in their order. None is filed yet. They are filed when the design has been read (lina#1873). Each gets `enhancement` from its title, the size label from its Size line, and the tool label the routing rules give it.

---

## 1. feat(talk): an agent's prompt names the other agents and what each is for

### Summary

An agent does not know which other agents there are. No prompt names one, and an agent that does not watch every goal learns their ids only when `plan` refuses an id it made up. Asked who looks after something, an agent cannot say. After this, every agent's stored prompt lists the other agents the core serves, each with its name, its id and its domain, after the line that says who the agent is.

### Done when

- [ ] End to end on the talk path with the mock model: agents `a` and `b` have a model, a name and a domain, and `c` has no model. The first request of a new conversation of `a` holds one line with `b`'s name, id and domain, after who `a` is and before the persona. It holds no line for `a` and none for `c`. A scripted `plan` then hands a part to `b` by that id.
- [ ] A goal session's stored text holds the same list.
- [ ] An agent added while a conversation runs is in that conversation's stored text after its next compression, and the stored text is the same bytes until then.
- [ ] With no other agent served, the stored text is byte for byte what it is today.
- [ ] With a real model: in a new conversation, an agent asked which agent takes a named kind of work answers from the list, with no tool call. The pull request gives the result.
- [ ] Every agent's prompt changes, so the voice check runs on the head before the merge queue.
- [ ] `docs/core/talk.md` says it.

### Context

- Part of #1873. The design: `docs/design/memory-briefing.md`, "Its parts and their order".
- Depends on: none
- Size: S

---

## 2. feat(memory): what the person says about an agent is kept on that agent's page

### Summary

When the person tells one agent something lasting about another agent, such as that it is away until Friday or that anything about the house goes to it, nothing keeps it. No page is about an agent, and the person refiner knows two subjects only: the person, and the person with this agent. After this, such a fact is one line on the page of the agent it is about, and every agent finds it.

### Done when

- [ ] End to end on the talk path with the mock model: the person says something lasting about agent `b` in passing to agent `a`, and the scripted extraction answers with `about: b`. The line is on `agent:b`. A scripted `search` in agent `c`'s conversation finds it and names its page.
- [ ] A scripted conclusion whose `about` names no agent the core serves lands on `a`'s own page about the person, as any value but `person` does today.
- [ ] `brain.page_of(subject, own)` makes the page of any subject, a person or an agent, in the person's own view or the caller's own, and `brain.person_page` is gone with its callers moved. A page about an agent has the type `agent`.
- [ ] The store refuses a line on `agent:<agent>`, the page every agent reads, unless every source is the person's own message. A test tries an assistant message and a message the core wrote, and both are refused.
- [ ] A kept message about a person whose name an agent shares still lands on the person's page, never on the agent's.
- [ ] The extraction request holds the list of the other agents and the subject rule of the design, and the pull request gives the prompt's size in characters before and after.
- [ ] With a real model: something said in passing to agent `a` about agent `b`, with no word about remembering, is known the next day to agent `c` in a new conversation. The pull request gives the result.
- [ ] `docs/core/brain.md` and `docs/core/refine.md` say it.

### Context

- Part of #1873. The design: `docs/design/memory-briefing.md`, "What writes each cell" and "Where a write lands".
- Depends on: #1871
- Size: M

---

## 3. feat(tools): remember takes another agent as what a line is about

### Summary

`remember` (#1738) keeps what the person says about themselves and about the two of them. What the person says about another agent can be kept only by the background path, which is late. After this, `about` takes the id of another agent, and the line lands on that agent's page at once.

### Done when

- [ ] End to end on the talk path with the mock model: the person says in passing that agent `b` is away until Friday, and the scripted model calls `remember` with `about: b`. A scripted `search` in `c`'s conversation finds the line on `agent:b`.
- [ ] A call whose `about` names the calling agent, or an agent the core does not serve, is refused with the ids the core serves.
- [ ] The duplicate check, `replaces` and `keeps` work on a page about an agent as on the person's page.
- [ ] The row "when to write" of the base text gains its two clauses that name an agent, and the base text is not longer than it needs to be: the pull request gives its size before and after.
- [ ] With a real model: the check of issue 2, with the line known to agent `c` in the same hour.
- [ ] `docs/core/tools/` says it.

### Context

- Part of #1873. The design: `docs/design/memory-briefing.md`, "The write tool".
- Depends on: #1738, and issue 2 of this list
- Size: S

---

## 4. feat(memory): the self card, and the card about another agent when that agent takes part

### Summary

An agent carries nothing of what is known about an agent: not about itself, and not about the agent it hands work to. After this, one renderer makes a card about an agent. An agent carries its own in its briefing. An agent that hands a part to another gets the card about that agent in the result of `plan`. The agent that takes the part gets the card about the agent that handed it, and is told which agent that was.

### Done when

- [ ] End to end on the talk path with the mock model: a line is seeded on `agent:b`, one on `agent:b@a` and one on `agent:a`. A new conversation of `b` holds the first line in its self card, before who `b` is, and not the second. A new conversation of `c` holds no self card.
- [ ] A scripted `plan` in `a`'s goal hands a part to `b`. The tool's result holds the first two lines, and the stored part of `a`'s system message is the same bytes before and after.
- [ ] The first request of `b`'s goal session holds the third line, and names `a` as the agent that handed the part.
- [ ] The self card is at most 2,000 characters, and a card about another agent at most 2,000, of which what the person says of that agent takes at most 800. A `plan` call that hands parts to two agents returns both cards whole.
- [ ] A goal session that is rendered again because the fixed rules changed still holds the card about the agent that handed its part.
- [ ] A conversation with no line about its agent is byte for byte what it is today.
- [ ] With a real model: the voice check with a seeded self card before the persona and after it, and a handed part with a seeded card about the taker. The pull request gives both results.
- [ ] `docs/core/talk.md` and `docs/core/goal.md` say it.

### Context

- Part of #1873. The design: `docs/design/memory-briefing.md`, "What a card is" and "Caps".
- Depends on: issue 2 of this list
- Size: M

---

## 5. feat(refine): what an agent learns from a part it handed is kept on its own page about the other agent

### Summary

When an agent hands a part to another agent, how it ended is in the work record and nowhere an agent carries. The next time it hands that agent a part, it knows nothing of the last one. After this, a refiner reads a handed part once it has ended and keeps what the record states on the handing agent's own page about the other agent. No other agent reads that page.

### Done when

- [ ] End to end on the talk path with the mock model: agent `a` hands a part to `b`, and `b`'s goal stops with a reason. After `a`'s goal session is told the end, the refine loop runs with a scripted conclusion. One line is on `agent:b@a`, and its source is the row that told `a` the end.
- [ ] `a`'s next hand to `b` holds the line in the card of the `plan` result.
- [ ] A scripted `search` in `b`'s conversation and in `c`'s does not find the line.
- [ ] A second pass makes no model call. A part whose end no row told `a` gives no line.
- [ ] The refiner has an extract request and a verify request, drops a conclusion that holds a secret, and writes in the language of the row it cites. It is shown the task's brief and done-when as context, and keeps only what the row that told the end states.
- [ ] With a real model: after a real handed part that stopped, the handing agent's next plan of that kind of work shows that it knows how the last one ended. The pull request gives the result.
- [ ] `docs/core/refine.md` says it.

### Context

- Part of #1873. The design: `docs/design/memory-briefing.md`, "What writes each cell".
- Depends on: issue 4 of this list
- Size: M

---

## 6. feat(store): a memory row names whose memory it is, and no person reads another's

### Summary

The store can tell one agent from another and cannot tell one person from another: every row of memory is the owner's, and nothing says so. After this, every row of memory names whose memory it is, a person or a group, and a row rule of the store keeps every reader inside the conversation's person and that person's groups. The owner is still the only person, and no second person can talk to an agent. The tables change now so that none needs a second migration for its holder when another person can. A transaction that names no person reads as the owner's, so the Python tree and the store reader read what they read today.

### Done when

- [ ] The test `a_person_reads_nothing_of_another_persons_memory_or_of_a_group_they_are_not_in`. Seeded with the owner's connection: a second person and a group the owner is not in, and for each a page, a line with its source message, a summary and a vector. On the talk path with the mock model, in the owner's conversation: a scripted `search` returns none of those rows, `open` on each reference says it is not readable, a new conversation's cards hold none of their text, and a direct read of each table returns 0 of their rows.
- [ ] In the store, with the second person named: 0 rows of the owner's memory and 0 rows of a group that person is not in, through `memory.search` and through a direct read. The rows of a group that person is in are read.
- [ ] `lina_app` cannot write a row into another person's memory or into a group: the functions that write a page and a line take no holder, and a test that tries a direct write is refused.
- [ ] `search` and `open` return a goal, a to-do or a decision only in a conversation with the owner.
- [ ] Every table named in the design's "Who reads each cell" has the column, and a store test fails when a table of memory with an `agent_id` has none.
- [ ] With a real model: something said in passing today is known in a new conversation the next day, and to another agent, as before the migration. The pull request gives both results.
- [ ] The Python tests that run on the same store pass on the head as on `dev`, with both times in the pull request.
- [ ] `docs/store.md` and `docs/core/brain.md` say it.

### Context

- Part of #1873. The design: `docs/design/memory-briefing.md`, "Who reads each cell" and "Built now, and only kept possible".
- Depends on: #1844
- Size: M
