# Memory: who it is about, whose view it is, what an agent carries and how it is written

Design note for lina#1873, part of the Rust core (#422, stage 4 #1315). It writes the design of lina#1737 again on one model. A memory has a subject, the participant it is about, and a view, which says whose memory it is. The person card, an agent's card about the person, an agent's memory of itself and what agents know of each other are cells of that model. None of them is a store of its own.

This note names files as they were when it was written. `crates/lina-core/src/turn.rs` and
`crates/lina-core/src/compress.rs` were parts of the core's own turn loop, which is deleted: a turn runs on the engine
([engine.md](../core/engine.md)), and the lines that cite those two files describe the former loop.

It settles these things for the core:

- who a participant is, and what names one;
- who reads each cell, as row rules of the store;
- what every agent carries in its prompt, and what it looks up with a tool instead;
- what writes each cell: the background path first, and the agent's own judgement in the turn;
- what is built now for the one person and the agents, and what is only kept possible for a second person.

Code is cited as `path:line` at `dev` 818f7c775d. "When it is rendered" keeps the cites lina#1855 left in it, at `dev` 94d87f9cdb unless it names another commit. A migration that is still in an open pull request is named with the pull request. "Read" means the claim comes from reading code or documentation. "Measured" means something ran. "Estimate" means arithmetic on a stated assumption.

## The model

A **participant** is a person or an agent. The **subject** of a memory is the participant it is about. The **view** says whose memory it is. There are three views.

| View | Whose memory it is | Who reads it |
| --- | --- | --- |
| A person's own | One person's. | That person, and every agent while it talks with that person. |
| An agent's own | One agent's, inside one person's memory. | That agent, while it talks with that person. |
| Shared in a group | A group's. A group is a household or a team that the install's owner approved, with the members the owner approved. | Its members, and every agent while it talks with a member. |

"Shared" is a word between people from now on. It means shared in a group. What every agent reads of one person's memory is that person's own memory, and this note does not call it shared. Between people, private is the default.

Each pair of a subject and a view is a cell. A cell is one page. The kinds of memory that #1873 asks for are four of these cells, in bold.

| Subject | The person's own view | An agent's own view |
| --- | --- | --- |
| The person | `person:<person>`. What the person says of themselves, their plans, their people and their preferences. **About the person.** | `person:<person>@<agent>`. What holds between that agent and the person. **An agent with the person.** |
| Someone the person deals with | `person:<other>`. What the person keeps of them in a page file, and what kept messages say of them. | None. |
| An agent | `agent:<agent>`. What the person says of that agent. | `agent:<agent>@<agent>`. **An agent's memory of itself.** `agent:<other>@<agent>`. What this agent learned from working with the other one. **Agents with each other.** |

The third view, shared in a group, can hold a page of any of these subjects. Nothing writes there by itself (see "A line moves into a group").

Three columns of a row say which cell it is in. `brain.pages.person` holds the subject. `agent_id` holds the reader among agents: `*` for every agent, or one agent. Both exist today (`services/store/migrations/0077_brain_lines.sql:20-27`). `holder` holds the reader among people: one person or one group. It is new, and it is what keeps one person's memory from another person.

One model means one of each of these:

- one function that makes a page, for any subject and view;
- one card renderer, for any subject;
- one subject rule, for every refiner and for the write tool;
- two row rules, for every reader.

## Who a participant is

Each participant has one row and one written name, the mark.

| | A person | An agent |
| --- | --- | --- |
| The row | `roster.people` (#1844, `services/store/migrations/0172_channel_roster.sql`). The person who owns the install is the row with `owner` true. Every other row is a person the owner confirmed by name. | `memory.agents` |
| The mark | `owner`, or `roster:<n>` for row n, as `roster.person_of` reads them (#1844) | `agent:<id>` |
| A page's subject, in `brain.pages.person` | the mark | the mark |
| The slug of the page in the person's own view | `person:` and the mark: `person:owner`, `person:roster:7` | the mark: `agent:b` |
| The slug of an agent's own page | the slug above, `@` and the agent: `person:owner@a` | `agent:b@a`, and `agent:a@a` for itself |
| A page file's mark | front matter `person: owner` or `person: roster:7` | None. A page about an agent has no file. |
| A message's speaker | The kind `owner` on the owner's own message (`crates/lina-core/src/talk.rs:212-217`). Anyone else is `outside`, with the channel's handle in `speaker_ref`. The own message of another person who talks to an agent would be a new kind, `person`, with the mark in `speaker_ref`. That kind is not added now (see "Built now, and only kept possible"). | The kind `agent`, with `agent:<id>` in `speaker_ref` (`services/store/migrations/0013_speaker.sql:15-26`). |
| A card and the prompt | The name: `work.person.name` for the owner, `roster.people.name` for anyone else. | `display_name`, or the id when it is empty (`crates/lina-core/src/prompt.rs:25-29`). |

The mark of an agent is the form `speaker_ref` and the fixed rules already use (`services/store/migrations/0026_standing_rules.sql:7`). The mark of a person is the form #1844 gave a page file. So both marks are forms the store already has.

The slugs above are those of the owner's memory, the only memory there is today. A page in another holder's memory takes that holder's mark and `/` in front of the same slug: `roster:7/person:roster:7` for that person's own page about themselves, and `group:1/person:owner` for a page in a group. So a reference names one page, whoever reads it.

**A person who talks to an agent, a person of the roster and `memory.identities` are one thing in this way.**

- The roster is the one registry of people. A person who talks to an agent is a row of it. Today that is the owner's row and no other. A person the owner only deals with is a row too. The two differ in one thing: a way to sign in leads to the first and not to the second, and how a person signs in is out of scope.
- `memory.identities` is the registry of the Python memory plugin. No Rust code reads or writes it (read: `rg` over `crates/` finds only the migration test `crates/lina-core/tests/store_rules/identity.rs`). Its `person:<hash>` ids name no page in the core. It did two jobs. It kept one person across handles, linked by the person's confirmation, and the roster's links do that (#1845). It gave each agent an id, and `memory.agents` does that. It is not carried, and it goes with the Python memory plugin.
- The comment on `brain.pages.person` says the column holds "'owner', or an id of memory.identities" (`services/store/migrations/0077_brain_lines.sql:22`). From this design on it holds a mark.

**The owner is one of the people in memory, and alone elsewhere.** In memory, the owner is the roster row whose mark is `owner`, and no rule of the model treats that mark apart from `roster:<n>`. These belong to the owner alone:

- the agents with their personas and models, and the owner's own row of settings. Only the owner's connection writes them (`crates/lina-core/src/main.rs:493-504`);
- the settings of the app, the pairings and every write to the Desk. They come only from the owner's devices and agent machines (`crates/lina-core/src/serve/gate.rs:26-47`);
- the fixed rules. A rule is recorded only from an owner turn (`services/store/migrations/0029_standing_rule_conversation.sql:15`);
- the work record, the Desk's repositories and the page files of the `brain` repository.

## Who reads each cell

Two row rules decide who reads a row. Both must hold.

**The agent rule, as it is today.** A row with an `agent_id` is read by that agent (`lina_agent_rows`, `services/store/initdb/10-lina-store.sh:44-47`). A row with `agent_id` `*` is read by every agent (`lina_shared_rows`, `services/store/migrations/0077_brain_lines.sql:60-62`). The core names the agent in `lina.agent_id` for one transaction (`crates/lina-core/src/store.rs:159-171`).

**The person rule, new.** Every row of memory names whose memory it is in `holder`: a person's mark, or `group:<n>`. The core names the conversation's person in `lina.person`, in the same call that names the agent. A row is read only when its `holder` is that person or a group that person belongs to.

| Cell | `agent_id` | `holder` | Read by |
| --- | --- | --- | --- |
| A person's own view, any subject | `*` | the person's mark | every agent, in a conversation with that person |
| An agent's own view, any subject | the agent | the person's mark | that agent, in a conversation with that person |
| Shared in a group, any subject | `*` | `group:<n>` | every agent, in a conversation with a member of the group |

The person rule is this, in the store:

- `public.lina_current_holders()` returns the mark in `lina.person` and `group:<n>` for each group that person is a member of. It reads the roster with its owner's rights, because `lina_app` reads nothing in `roster` (`services/store/migrations/0172_channel_roster.sql`).
- One restrictive policy for `lina_app` on each table with a `holder` column, for reads and for writes: a row passes only when its holder is one of those. A restrictive policy is joined to the agent rule with AND, so no policy of today changes.
- A function that runs with its owner's rights reads past row security, so it holds the rule itself. Four serve an agent's read or write: `memory.search` (`services/store/migrations/0157_vector_leg.sql:134-279`), `brain.add_line` and `brain.person_page` (`services/store/migrations/0077_brain_lines.sql:82-135`), and `vec.put` (`services/store/migrations/0157_vector_leg.sql:46-82`). Each repeats the agent rule by hand today on the rows of memory, and each repeats the person rule beside it. Two write for every agent from a connection that names none. `brain.index` writes the file pages, with the holder `owner` (`services/store/migrations/0136_page_marked_person.sql:13`). `memory.recover_turns` gives a row the holder of its conversation (`services/store/migrations/0064_core_recover_outcome.sql:11-27`).
- The column goes on every table of memory that holds or points at what a person said: `memory.conversations`, `memory.turns`, `memory.messages`, `memory.message_parts`, `memory.summaries`, `brain.pages`, `brain.lines`, `brain.line_sources` and `vec.embeddings`. Its default is `owner`, so every row of today is the owner's.
- Two new tables hold the groups: `roster.groups` and `roster.members`. Only the owner's connection writes them.
- A transaction that names no person reads as the owner's, for now. The Python tree and `crates/lina-store-reader` connect as `lina_app` and name only the agent (`hermes_state_store.py:14`, `crates/lina-store-reader/src/main.rs:58-62`), and they keep working. The default is one clause of `public.lina_current_holders()`. A transaction switches it off for itself by setting `lina.person_default` to `off`, which can only narrow what it reads, and the test does so. That default goes, so that an unnamed person reads nothing, in the change that lets a second person talk. It is one line of one function and no change of a table, and a line the test already holds.

Measured on the store's own image (PostgreSQL 15.20), with the policies of today copied onto one table and the new rule added: an agent in a conversation with the owner read the owner's rows for every agent and its own, and nothing else. In a conversation with a second person, it read that person's rows and the rows of that person's one group. It read 0 rows of the owner and 0 rows of a group that person was not in. A direct read and a read through a function with its owner's rights gave the same rows. With no person named, it read the owner's rows. With no person named and the default switched off, it read 0 rows, which is the rule once the default above is gone. The switch held for its one transaction, and a named person read the same rows with it. Adding the column to a table that held rows rewrote nothing.

**Writes stay inside the person.** `lina_app` writes no page, no line and no source row (`services/store/migrations/0014_brain.sql:137-138`, `0077_brain_lines.sql:63`). The functions that write them for an agent set `holder` to the conversation's person and take no argument for it. They refuse a source whose `holder` is another one. So a refiner or a tool cannot express a write into another person's memory or into a group.

**It is a boundary between people.** Inside one person's own memory and their own agents, nothing new is closed: every row of today has the holder `owner`, and every conversation of today is with the owner. What a person tells an agent is that person's memory. An agent does not read it in a conversation with another person, as a line, a summary, a message or a vector, unless it is in a group that other person belongs to. Nothing is read across groups.

**What the conversation's person bounds, and what it does not.** Every line an agent learned is inside one person's memory, its lines about itself and about other agents included. Each was drawn from that person's messages or from work done for that person, and the store cannot judge whether a line's text gives a hint of them. The persona, the name and domain of each agent and the base text are bound by no person. They are settings and text the owner gave, the same in every conversation.

**What has no holder.** Some rows an agent can read are not the memory of a person's words, and they get no `holder`. The work record and the reports are the owner's work, and `search` and `open` return them only in a conversation with the owner. The fixed rules are the owner's alone. The tables that only the Python tree writes go with it. "Built now, and only kept possible" names each.

**What the rule does not hold.** It binds the core's connection, so it holds whatever a model does: a model reaches the store only through `search`, `open`, a card and a refiner. As with the agent rule today, it does not bind a process that holds the store's connection string, and the owner holds the database and its backups.

### The test

The build issue #1887, "a memory row names whose memory it is", carries the test `a_person_reads_nothing_of_another_persons_memory_or_of_a_group_they_are_not_in`. It has the shape of the test that proves the agent rule (`crates/lina-core/tests/brain.rs:75-144`): one connection, so both scopes run on one backend, and one struct of everything seen.

- Seeded with the owner's connection: a second person and a group the owner is not in, and for each a page, a line with its source message, a summary and a vector.
- On the talk path with the mock model, in the owner's conversation: a scripted `search` for a term those rows hold returns none of them. `open` on each of their references says it is not readable. A new conversation's cards hold none of their text. A direct read of each table returns 0 of their rows.
- In the store, with the second person named: 0 rows of the owner's memory and 0 rows of a group that person is not in, through `memory.search` and through a direct read. The rows of the group that person is in are read.
- In the store, with the default for an unnamed person switched off: a transaction that names an agent and no person reads 0 rows, through `memory.search` and through a direct read. So the line that later closes the default is a line this test already holds.

### A line moves into a group

A line moves from a person's own memory into a group only by a deliberate act. The act belongs to the person the line is about, or to the owner when the owner sets a group up. No refiner does it. An agent can do it only in a turn that the person the line is about opened, never on its own judgement.

The act is one function, `brain.share_line(line, group, by)`, which sets the `holder` of the line and of its source rows to the group. `by` is the message of the running turn, as for `remember`. The function refuses unless that message is the own message of the person the line's page is about, and unless that person is a member of the group. So it cannot run in a turn the person did not open, and never for a line about someone else. The source messages stay the person's own, so a member reads the line and cannot open the conversation it came from.

The owner's act is a command on the owner's connection, when the owner makes a group. It moves lines of the owner's own memory, and it is the one act that needs no message.

Neither act is built. No group can be made in the product, so no line can move (see "Not built").

## Decisions in short

| Question | Decision |
| --- | --- |
| The model | A memory has a subject, a person or an agent, and a view: a person's own, an agent's own, or shared in a group. One page for each cell, one card renderer and one subject rule. |
| What names a participant | The mark: `owner` or `roster:<n>` for a person, `agent:<id>` for an agent. The roster is the one registry of people. `memory.identities` is not carried. |
| Between people | Private is the default. A row names whose memory it is, and a row rule of the store keeps every reader inside the conversation's person and that person's groups. It is built with the owner as the only person. A second person is only kept possible. |
| Into a group | A line moves only by an act of the person it is about, or of the owner when a group is set up. Not built. |
| What the prompt carries | The briefing: the person's fixed rules, the person card, the agent's relationship card and its self card. By default it follows the base text and comes before who the agent is, the list of the other agents and its persona; both orders are measured. |
| What it does not carry | To-dos, goals, decisions, search hits, the agent's own notes. The date is in the head the core computes per request, not in the briefing. |
| When it is rendered | The stored part, briefing included, when a conversation or a goal session is created, at each compression, and at an app conversation's first turn after a pause longer than the cache's life. Never between two turns inside the cache's life. The head before it is computed per request (#1704). |
| Caps | Fixed rules 4,000 characters. Person card 6,000. Relationship card 2,000. The two cards start at 8,000 together and come down only where the voice check is worse with the larger size. 4,000, 8,000 and 16,000 are measured. |
| Where the card reads from | The person's page file marked `person: owner` is the compiled part. The newest lines from the refiners and `remember` follow it. With no file, the card is the lines alone. Two marked files are reported as data. A line the file already says is not shown. |
| Caps of the new parts | Self card 2,000 characters. A card about another agent 2,000. The list of the other agents is not cut. No cap is measured yet (#1752 is open), so the new caps start from the built ones. |
| Person card vs peer card | One thing, and one case of a card. A card renders one subject for one reader: the page in the person's own view, then the reader's own page. The person card is the successor of the peer card. |
| A card about another agent | Not in the stored text of a conversation. It arrives once, with the event that brings the agent in: in the result of `plan` for the agent that hands a part, and in the goal session of the agent that takes it. |
| Which agents there are | A list in the stored text, after who the agent is: the name, id and domain of each other agent the core serves. |
| The self view | The persona is given and wins. Manner lines are lines of the self page. Tastes and whereabouts are rows of their own (#1465), shown in the self card. |
| A question to a memory service | Not built. The agent searches, opens and reasons on what it finds. |
| The main write path | The background path: the person refiner by size and by quiet time (both built), with lines in the language of the messages, the `peer` refiner, and the nightly batch (#1412). A person who never says "remember" relies on it. The refiner is shown the lines already written from its batch and does not repeat them (#1766). |
| When an agent writes | In a turn the person opened, by its own judgement, when the person's message holds something lasting; "remember this" is the rare case of the same call. Not in a goal's or a routine's turn. No nudge every so many turns, no review that reads the conversation again. |
| Where a write lands | In the cell the subject rule names. What the person says of themselves goes on their page, which every agent reads. What the person says of an agent goes on that agent's page, which every agent reads. What holds between the person and this agent goes on this agent's own page about the person. |
| Agents with each other | When a part an agent handed to another one ends, the `peer` refiner keeps what the record states on the handing agent's own page about the other. Such a line never reaches a page every agent reads, and nothing in memory writes a persona. |
| An agent's own notes | No notes store. What an agent keeps of its own is on its own pages: about the person, about itself and about each other agent. What it learns in a goal's or a routine's turn stays in the work record, which `search` reads. |
| Write tool | `remember(text, about?, replaces?, keeps?)`, sourced by the core to the person's message of the running turn. `about` is the person, the two of them, or another agent. It checks for a near-duplicate before it writes. Tier 1: it runs by itself with no line of notice. |
| Read side | `search`, `open`, and the to-do and goal list of #1735. A hit says which page a line is on (#1750). |
| Base text | No row for each kind of memory. "What you know" (#1862) has one principle, and its subject is everything the prompt holds: the person, the agent itself and the other agents. When to write lands with #1738. |

## Four harnesses

Each harness below loads a small curated briefing and also gives search and a write path. The comparison asks the same seven things of each. The place read is named for each.

### Harness 1: two always-loaded files and a memory tool

The Hermes agent's built-in memory. Read in this repository's Python tree, which is a fork of it, and in the upstream documentation (https://hermes-agent.nousresearch.com/docs/user-guide/features/memory).

- **Write tool.** `memory(target, operations)` with `add`, `patch` and `remove` (`tools/memory_tool.py:389-452`). Upstream has `replace` in place of `patch`, and the fork refuses it except to replay old staged writes (`tools/memory_tool.py:173-179`). Targets are the agent's notes, the user file and, in the fork, a shared owner profile. It refuses an empty or ambiguous match, threat patterns, a write over budget and a batch that would empty a store (`tools/memory_tool_store.py:106-117`, `:346-355`, `:649-660`). A batch is atomic and checked on its final state (`tools/memory_tool_store.py:615-690`).
- **Duplicates and stale lines.** An exact duplicate is skipped on add and removed on load (`tools/memory_tool_store.py:258-259`, `:426-427`). In the fork, a user entry that repeats a shared entry is refused at a 0.85 similarity ratio (`tools/memory_tool_shared.py:14-45`). Entries carry no date. Staleness is left to the model, which is told to consolidate when a store fills.
- **When the agent writes.** A rule in the system prompt: memory is for facts that apply to every session, and stale entries are replaced when the store fills (`agent/prompt_builder.py:197-235`). Every 10 user turns, a background review fork reads the conversation and may save (`agent/turn_context.py:733-742`, `agent/background_review.py:376-400`). A code comment puts its cost at about 30,000 tokens per review (`agent/turn_finalizer.py`, `_mirror_turn_to_memory`). The flush before compression was removed as blocking and cache-breaking (commit `ea01bdcebe`).
- **Always-loaded size.** 2,200 characters of notes and 1,375 of user facts, plus 2,500 shared in the fork (`hermes_cli/config_defaults.py:1251-1255`). The numbers came in as "about 800 and 500 tokens" (commit `440c244cac`) with no measurement behind them. At the cap, an add is refused with the current entries and a request to consolidate. A file grown past the cap by hand is warned about and still loaded whole (`tools/memory_tool_store.py:261-268`).
- **Rendering.** A snapshot is frozen when the session loads and rebuilt at compression (`agent/system_prompt.py:943-962`). A write in the session changes the file, not the prompt.
- **Read side.** The curated entries are all in the prompt, so the tool has no read. `session_search` searches past conversations (`tools/session_search_tool.py:656-700`).
- **What goes wrong.** The upstream documentation says a claimed save without a tool call saves nothing. Open upstream reports include a full store failing without telling the user and a stale snapshot in long sessions. Addressing an entry by substring makes `patch` fail on a near-repeat. The review fork costs a full context read for a few lines. The other way round, one working install shows what a full briefing protects (observed, not measured). It carried about 18,000 characters always loaded, far above the defaults. It ran on a route that puts a coding tool's own system text and account context in front of the prompt, and the agent kept its own identity and the person's. With an empty briefing on the same route, an agent took the route's identity for the person's.

### Harness 2: project and user instruction files plus memory files

Claude Code. Read in its public documentation: https://code.claude.com/docs/en/memory, https://code.claude.com/docs/en/prompt-caching, https://code.claude.com/docs/en/context-window, and the API memory tool at https://platform.claude.com/docs/en/agents-and-tools/tool-use/memory-tool.

- **Write tool.** Claude Code has no memory tool. Claude writes plain files with its file tools: an index file with one line per memory and one file per memory, with a type in the front matter. The API memory tool has `view`, `create`, `str_replace`, `insert`, `delete` and `rename` over a `/memories` folder. It refuses a missing or repeated `str_replace` target.
- **Duplicates and stale lines.** Left to the model. Near the index limit, a reminder says to merge or drop stale entries. Instruction files that conflict may be applied "arbitrarily" (memory page).
- **When the agent writes.** When the person says "remember", and when Claude judges a fact useful later. The documentation describes no nudge every few turns and no extraction after the session.
- **Always-loaded size.** Instruction files load whole up to a large hard limit, with advice to stay under 200 lines. The memory index loads its first 200 lines or 25 KB. A write past that succeeds and the end is dropped on load.
- **Rendering.** At session start, `/clear` and `/compact`. An edit in the session keeps the cache and is picked up at the next of those (prompt-caching page).
- **Read side.** Topic files are opened on demand with the file tools, guided by the index. There is no memory search.
- **What goes wrong.** Overflow drops the newest index lines, so a correction can vanish while the fact it corrects stays loaded (user report anthropics/claude-code#92998). The index and the files are edited separately and drift. Recall depends on each index line being good enough to prompt a read.

### Harness 3: a briefing, search, and extraction after each session

A personal-assistant harness. Read from its memory filing rules on a running install. That document is not public, so only its structure is given here.

- **Write tool.** File edits under a decision tree: drop what does not outlast the session. Otherwise append a dated observation. Update a subject's page only when stable understanding changed, and refresh the briefing only when the change matters at every session start.
- **Duplicates and stale lines.** Each fact has one primary page. An existing page is preferred, and names and aliases are checked before a new one. A page keeps a current section, rewritten when understanding changes, and an append-only history.
- **When the agent writes.** After each session, an extraction pass files what the session produced. Promotion into the briefing is conservative: stable, broadly useful facts and default behaviour only.
- **Always-loaded size.** Two files: the person's profile and the agent's operating rules. The only bound is a qualitative one, that the files fit in a prompt, with no number.
- **Rendering.** At session start. Re-rendering inside a session is not stated.
- **Read side.** Search over pages and observations. References point at files and read-only getters, not at search expressions.
- **What goes wrong** (my reading). With no number, the briefing can grow unnoticed. It is derived from the pages but refreshed only when judged important, so it drifts from them. Append-only observations have no stated retention.

### Harness 4: peer cards and questions to a memory service

Honcho. Read in its public documentation (https://honcho.dev/docs/v3/documentation/features/advanced/peer-card, https://honcho.dev/docs/v3/documentation/features/chat) and in this repository's copy (`plugins/memory/honcho/`, `services/honcho/`).

- **Write tool.** `honcho_profile(card)` replaces the whole card. `honcho_conclude` adds or deletes one conclusion (`plugins/memory/honcho/tool_schemas.py:15-32`, `:113-140`). The server's card writer takes at most 40 entries of at most 200 characters, each with a kind prefix, and truncates past 40 (`services/honcho/src/utils/agent_tools.py:1469-1580`). The public card route skips those checks (`services/honcho/src/routers/peers.py:629-661`).
- **Duplicates and stale lines.** Conclusions are deduplicated exactly and by embedding distance (`services/honcho/src/crud/document.py:1627-1643`). A background "dream" is told to delete outdated observations and rewrite the card.
- **When the agent writes.** A prompt rule says to save facts about the user with `honcho_conclude`. Every turn is also sent to the service, where a deriver extracts atomic facts and a dream later rewrites the card.
- **Always-loaded size.** The server's card writer holds the card to 40 × 200 characters; the public card route does not. The context block per turn is uncapped by default (`plugins/memory/honcho/client.py:317`).
- **Rendering.** Standalone, the context and a dialectic answer are fetched every turn and kept out of the system prompt. In this fork the card sits in the frozen system prompt instead (`plugins/memory/lina/__init__.py:52`), and a brain-page card replaces it when one exists (`plugins/memory/lina/__init__.py:383-395`).
- **Read side.** `honcho_search` over raw messages and `honcho_reasoning`, the dialectic: a second model answers a question about the peer with reasoning. The first turn waits up to 3 s plus 2 s for it, and the HTTP timeout is 30 s.
- **What goes wrong.** A tool-written card can pass 40 entries or lack prefixes, and a later dream drops those entries silently (`services/honcho/src/dreamer/specialists.py:231`). Text the user pastes from someone else is derived as the user's fact (plastic-labs/honcho#953). A tight context budget cuts the dialectic answer first (plastic-labs/honcho#1572). A client timeout does not stop the server's call.

### What the four have in common

All four have a curated part that is loaded for the agent and keep more behind search or file reads. These are the failures seen across them:

- A cap with no number grows. A cap enforced by truncation drops the newest line, which is often the correction.
- A write addressed by substring or by whole-card replacement loses entries.
- A writer that reads the whole conversation again costs a full context per few lines.
- Text from someone else becomes the person's fact unless its origin is kept.

What this design takes from them: render the loaded part at session start and compression only (harnesses 1 and 2), make every write one small statement (as harness 4's conclusions are), keep its source (none of the four does for every write), and leave merging to a slower pass (harness 4's dream).

The model's shape is harness 4's too. There every participant is a peer, a person and an agent alike, and memory is kept for each pair of the one who observes and the one observed. A page here is such a pair: the subject, and whose view it is.

## The briefing

### Its parts and their order

The system message of every conversation and goal session has two parts.

**The head** comes first. The core computes it when it sends a request (`crates/lina-core/src/turn.rs:663-695`). It is the day's calendar in the agent's time zone, then the agent's model and reasoning effort and the person's name (`crates/lina-core/src/prompt.rs:60-79`). It changes when the day or a setting does.

**The stored text** follows it. The core renders it at the times "When it is rendered" gives, in this order by default:

1. The base text: the three base files (`crates/lina-core/src/prompt.rs:8-12`).
2. The briefing's opening line, which says that what follows is as it was when the prompt was last written (`crates/lina-core/src/briefing.rs:23-24`).
3. **The fixed rules:** the person's conduct rules that this agent may read, the rules for every agent before the rules for this one (`crates/lina-core/src/briefing.rs:28-32`).
4. **The person card:** the card of the person in the person's own view, `person:<person>`.
5. **The relationship card:** the card of the person in this agent's own view, `person:<person>@<agent>`.
6. **The self card:** the card of this agent, from `agent:<agent>` and `agent:<agent>@<agent>`. It is not there while both pages are empty.
7. Who the agent is: its name and its domain (`crates/lina-core/src/prompt.rs:30-33`).
8. **The other agents:** one line for each other agent the core serves, with its name, its id and its domain.
9. The persona, last. In a goal session, how to drive a goal follows it (`crates/lina-core/src/prompt.rs:43-56`).

A goal session that works a part another agent handed it has one more part in its briefing, after the self card: **the card about that agent** (see "What a card is").

After a compression, the summary block follows the persona in the same message, as it does today. The briefing is parts 2 to 6. Parts 1 to 5, 7 and 9 are built (#1410, `the_briefing_changes_only_at_a_compression` in `crates/lina-core/tests/talk/briefing.rs`). Parts 6 and 8 are new.

The persona goes last because the voice rests on it. Measured on the voice check's nine agents: three lines appended after the text an agent's voice rests on cost about 0.05 of the mean score, and the same three lines at the head cost nothing. This design puts up to 14,000 characters in the briefing, and 16,000 in the goal session of a handed part, so it goes before the persona. The self card goes there for the same reason: it is the part that speaks of the agent, and the persona after it has the last word. The order does not change how often the cache is written, since each part is frozen until the next render. The measurement runs both orders, and the voice check decides.

**The list of the other agents** is how an agent learns which agents there are and what each is for. Today no prompt names another agent. An agent learns the ids when `plan` refuses one it made up (`crates/lina-core/src/tools/plan.rs:384-395`), and the watching agent sees the name of each goal's agent in `work_list` (`crates/lina-core/src/tools/work_list.rs:43-55`). The list reads `work.agents`, a view that every agent's transaction may read (`services/store/migrations/0137_agents_model_effort.sql:1-18`, `0065_work_todos.sql:144`), and takes the rows with a model: the set `plan` hands a part to. Each line is `- <name> (<id>): <domain>`. The list is settings, not memory, so it sits with who the agent is and is not a card. It is not cut: nine agents with a domain of 60 characters are about 700 characters. An agent added while a conversation runs reaches it at the next render.

The briefing holds nothing else. Not taken:

- **To-dos, goals and decisions.** They change several times a day and are read with one call (#1735). In a frozen prompt they would be stale within the hour and would tell the agent something false.
- **The date and time.** The head carries the calendar, and the first line of each message that opens a turn carries the time (`crates/lina-core/src/talk.rs:45-49`).
- **Search hits injected every turn**, as harness 4 does standalone and the Python tree's `prefetch` does. They grow the history every turn and pick for the agent what is relevant.
- **An index of pages.** Search finds pages, so a list of names in the prompt repeats it.
- **A card about every other agent.** A card for each of nine agents would be the largest part of the prompt, and most turns involve none of them. The list names them, and a card comes when one takes part (below).

### What a card is

A card renders one subject for one reader. It has up to two parts: the page of the subject in the person's own view, then the reader's own page of the same subject. Each part is a compiled part, then the newest lines that fit, shown oldest first. One renderer makes every card.

| Card | The page in the person's own view | The reader's own page | Where it is carried |
| --- | --- | --- | --- |
| Person card and relationship card | `person:<person>`, with the person's marked file as its compiled part | `person:<person>@<agent>` | The briefing, as two parts with a cap each. |
| Self card | `agent:<agent>`: what the person says of this agent | `agent:<agent>@<agent>`: its manner lines, and its adopted tastes and whereabouts (#1465) | The briefing, as one part. |
| A card about another agent | `agent:<other>`: what the person says of that agent | `agent:<other>@<agent>`: what this agent learned from working with it | With the event that brings the other agent in (below). |

A card shows lines of grade `owner` or `agent`, and `external` lines only once confirmed (`crates/lina-core/src/briefing.rs:47-53`). A replaced line is not shown (#1738). Each line carries its date.

**The person card reads from the person's page file.** Its compiled part is the page file in the brain repository that has type `person` and carries the person's mark in its front matter, `person: owner` for the owner. The compiled part is the file's text between the front matter and the timeline divider (`docs/core/brain.md`). The person reads and edits that file on the Desk, so the card has no second copy to drift from. The core does not write the file, and the nightly `consolidate` writes no compiled truth of its own for that page while such a file exists (#1767).

The lines follow the compiled part. They are the marked file's own timeline lines, which the person wrote (grade `owner`), and the lines the refiners and `remember` add to `person:<person>`. The card says that a dated line newer than the file wins over the file.

Three cases are decided, and built (`crates/lina-core/src/briefing.rs:45-53`, `:156-234`):

| Case | The person card |
| --- | --- |
| No file is marked | The lines alone, up to the cap. |
| Two or more files are marked | No compiled part, refused as data. The card says that the files named are both marked, with their `page:` references, and shows the lines alone. The agent can tell the person. The core picks neither, since either pick could be the stale one. |
| A line the file already says | Not shown. A line is skipped when its text, after `memory.fold`, is contained in the folded compiled part as the card shows it, after any cut. A line whose match lies only in the part that was cut off is shown. A line the person has since copied into the shown part of the file leaves the card at the next render, and the file says it once. |

A compiled part longer than its share of the card (see Caps) is cut at a line boundary and ends with the file's `page:` reference, so the agent can open the rest.

**No other card has a file.** Row security does not reach a file, so a page with a file is read by every agent and by anyone at the Desk (`services/store/migrations/0077_brain_lines.sql:27`). An agent's own page and a page about an agent are rows only. Their compiled part is the compiled truth that `consolidate` writes (#1412). Until it runs, a card is its lines alone.

**The self card** is the place #1465 gives an agent's adopted tastes, whereabouts and manner lines (see "The self view, the persona and #1465"). Before #1465 is built, it holds only what the person says of this agent to another agent, and it is not there at all while the person has said nothing of the kind.

**A card about another agent** is not in the stored text of a conversation: which agent will take part is not known when that text is rendered. It arrives once, as data, with the event that brings the agent in.

| Event | Who gets the card | Where |
| --- | --- | --- |
| An agent hands a part to another agent with `plan` (`crates/lina-core/src/tools/plan.rs:409-435`) | The agent that hands, about the agent that takes | In the result of that `plan` call. The stored text does not change, and the result is appended to the history like any tool result. The result's budget of 4,000 characters (`crates/lina-core/src/tools/plan.rs:23-24`) grows by the card's cap for each agent a part is handed to, so no card is cut by it. |
| The core opens the goal session of the agent that takes the part | The agent that takes, about the agent whose goal the part belongs to | In that session's briefing, after the self card. The render of a goal session's stored text takes the goal's linked task and finds the handing agent through it, when the session is created and when the text is rendered again because the fixed rules changed (`crates/lina-core/src/goal.rs:295-327`). The digest of that goal also names the agent that handed the part, which no row tells the taker today. |

Everything else an agent wants to know of another agent, it finds with `search`.

**The person card is the successor of the peer card.** They are one thing, not two. The peer card held up to 40 prefixed facts written by a memory service. The person card is the person's page as the core compiled it, with its newest lines. Nothing else in the briefing repeats it: there is no peer card, no user representation and no "user file" beside it. A card about an agent is the same thing for another subject.

This is the Python `card` (`hermes_cli/brain/people.py:113-127`) with five changes:

- It finds the file by the mark `person: owner`, where the Python card finds it by `person_id` (`hermes_cli/brain/people.py:72`).
- Two marked files are reported to the agent as data, where the Python card uses none and only logs a warning.
- Unconfirmed external text stays out of the card altogether, where the Python card quotes it in a data block.
- Replaced lines and lines the file already says are skipped.
- It renders an agent as it renders a person, where the Python tree kept an agent's self note in a file of its own.

### Caps

| Part | Cap in characters | Reason |
| --- | --- | --- |
| Fixed rules | 4,000 | The cap of `docs/design/standing-rules.md` §5. Over it, the rules are never cut silently, and that design says what happens. |
| Person card | 6,000 | The same as `consolidate`'s cap on compiled truth (#1412). The file's text takes at most 4,500 of it. The card's heading and the line that names the file take about 150 more, so about 1,350 are left for the newest lines whenever there are any. The core never writes the marked file, so no pass folds new lines into it: without the kept room, a long file would hide every new line. |
| Relationship card | 2,000 | What is particular to this agent and the person is short. Its compiled part takes at most 1,200, and the rest is kept for lines. Room it leaves free does not go to the person card, so neither card's size depends on the other's. |
| Self card | 2,000 | The cap of an agent's own card, as for the relationship card. #1465 gives the adopted tastes and whereabouts at most 1,200 of it. |
| A card about another agent | 2,000 | The same cap. What the person says of that agent comes first and takes at most 800, so this agent's own lines always have room. |

The first three caps are built (`crates/lina-core/src/briefing.rs:9-13`). No cap is measured yet: #1752 is open and has reported nothing. So the new caps start from the built ones, and the measurement lowers them together.

The two cards start at 8,000 characters together, as lina#1737 asked. That is generous on purpose: harness 1's defaults hold 6,075 characters, set with no measurement found, while a working install of it carried about 18,000 and was protected by it. A card cut too short loses the newest correction.

The caps come down only where the voice check is worse with the larger size. The measurement runs 4,000, 8,000 and 16,000 characters for the two cards together, split 3:1 between them.

A card under its cap is not padded. So a lower cap buys nothing until a page is that long, and the cost below is the most the two cards cost.

### When it is rendered

The core renders the stored text when it creates a conversation or a goal session, at each compression, and before the first turn of an app conversation after a pause longer than the cache's life (`docs/core/talk.md`). It stores it in `memory.conversations.system_prompt` (`services/store/migrations/0034_core_turns.sql`), as it does today (`crates/lina-core/src/talk.rs:30-32`, `crates/lina-core/src/compress.rs:33`). `request()` computes only the head and puts it before the stored text (`crates/lina-core/src/turn.rs:1292` at `dev` 4c3ba4f310).

- The stored text changes only at a compression or after such a pause. The whole system message also changes when the day does.
- A new line on the person's page reaches a running conversation at its next compression or its first turn after a pause, whichever comes first, never between two turns inside the cache's life.
- A failed turn and a restart reuse the stored text.
- A goal session is never compressed (`docs/core/compress.md`). Its stored text is the one of the moment it was created, and it is rendered again whole when the fixed rules changed since (`crates/lina-core/src/goal.rs:309-327` at `dev` 818f7c775d).

Not taken: a render at every turn, or after each `remember`. Either would write the whole cached start again inside the cache's life. What changed in the conversation is already in its history: the person said it, and the tool's result said it was kept. The render after a pause is taken because the provider writes the whole cached start again after it anyway, so it costs nothing more.

### What it costs

A briefing held inside the cache's life is written to the cache once and read on every later turn. The table gives its cost for the three measured sizes of the two cards together. The cost is given in input-token equivalents, using the published multipliers of 1.25× for a cache write with the five-minute life, 2× with the one-hour life (#1727), and 0.1× for a cache read.

Tokens are an estimate at 2.75 characters a token, the figure the Python tree uses (`hermes_cli/config_defaults.py:1251-1252`). Korean text takes more tokens a character, so the measurement replaces this figure. For scale, the three base files are 32,266 characters (`wc -m library/base/*.md`), or about 11,700 tokens on the same estimate.

| Cards | Tokens | One read | One write, 5 min | One write, 1 h | 20 turns, no pause | 20 turns, 5 pauses |
| --- | --- | --- | --- | --- | --- | --- |
| 4,000 | 1,455 | 145 | 1,818 | 2,909 | 4,582 | 11,273 |
| 8,000 | 2,909 | 291 | 3,636 | 5,818 | 9,164 | 22,545 |
| 16,000 | 5,818 | 582 | 7,273 | 11,636 | 18,327 | 45,091 |

"No pause" is one write and 19 reads. "5 pauses" is five writes and 15 reads, for a person who comes back after the cache expired four times. At the starting size of 8,000, the cards add about 290 token equivalents to each cached turn, and about 580 at 16,000. The fixed rules at their cap add about 1,455 more tokens, or about 145 token equivalents on each cached turn.

The cost per turn is small at every size, so cost does not lower the cap. Pauses that expire the cache cost the whole prompt, not the briefing alone, and #1727 addresses them.

The new parts, each at its most, on the same estimate and with the same columns:

| Part | Characters | Tokens | One read | One write, 5 min | One write, 1 h | 20 turns, no pause | 20 turns, 5 pauses |
| --- | --- | --- | --- | --- | --- | --- | --- |
| The list of the other agents, nine agents | 700 | 255 | 25 | 318 | 509 | 802 | 1,973 |
| Self card | 2,000 | 727 | 73 | 909 | 1,455 | 2,291 | 5,636 |
| A card about another agent | 2,000 | 727 | 73 | 909 | 1,455 | 2,291 | 5,636 |

The list and the self card are in the stored text, so they cost as the two cards do. With both at their most, the stored text grows by 2,700 characters, about 980 tokens, or about 98 token equivalents on each cached turn. A card about another agent is paid only where a part is handed. The handing agent pays it in a tool result: one cache write when the result is first sent, then one read on each later request of that conversation. The agent that takes the part pays it in the stored text of that one goal session.

## What the agent looks up

Everything not in the briefing is read with a tool:

- **`search(query, limit?)`** over the agent's own messages and summaries, the kept messages every agent reads, the brain lines and pages it may read, and the work record of every agent (`crates/lina-core/src/tools/search.rs`, `services/store/migrations/0157_vector_leg.sql:134-279`).
- **`open(ref)`** reads a `msg:`, `sum:`, `line:`, `page:`, `goal:`, `todo:` or `decision:` reference (`crates/lina-core/src/tools/open.rs:93`).
- A `search` hit says which page a line is on, and whether that page is every agent's or the agent's own (`crates/lina-core/src/tools/search.rs:35-39`). `open` on a line names its page, and `open` on a page names the other view of the same subject (`crates/lina-core/src/tools/open.rs:51-71`). A page about an agent is found and opened as a page about a person is. The hit's page names the subject: `page:agent:b` or `page:agent:b@a`.
- **The to-do and goal list** of #1735: the agent's open to-dos and unfinished goals in one call.

Both row rules of "Who reads each cell" hold for every one of these. `search` runs with its owner's rights and repeats them by hand. `open` reads in the agent's own transaction, so the policies decide.

### No question to a memory service

The core does not build a service that answers "what is known about the person?" with its own reasoning. The agent searches, opens and reasons on what it finds.

This is a choice, for four reasons:

- The agent's own model already reasons. A second model's answer is an unsourced paraphrase that the agent cannot check, while a search hit carries a reference the agent can open and cite.
- It costs a second model call per question, and harness 4's first turn waits up to 5 s for it.
- It needs its own store of derived facts, which repeats the page's lines and compiled truth.
- Its failures are hidden in the service: a cut answer, a timeout the server does not stop, and pasted text taken as the person's fact.

Revisit this if the two real checks below fail because the facts were found but not put together. One case is an answer that needs lines from several pages, each found by search, that the agent did not combine. Revisit it also if the measured search and open rounds per question cost more than one such call would.

## How the agent writes

The person does not manage memory by command, and expects an agent to remember by itself. Two paths serve that. The background path reads the conversation after the fact and needs nothing from the agent, so it is the main one. In a turn the person opened, the agent also calls the write tool on its own judgement. "Remember this" from the person is the rare case of the same call.

### What writes each cell

| Cell | Written by | From |
| --- | --- | --- |
| `person:<person>`, the person's own view | The person refiner, and `remember`. The person, in their marked page file. | The person's own messages to any agent. |
| `person:<person>@<agent>`, the agent's own view | The person refiner and `remember`, with `about: us`. | The person's own messages to that agent. |
| `person:<other>`, someone the person deals with | The person, in a page file. The extract refiner, one `external` line for each kept message (`docs/core/refine.md`). | Page files, and messages kept from the person's channels. |
| `agent:<agent>`, the person's own view of an agent | The person refiner and `remember`, with `about` that agent. | The person's own messages to any agent. |
| `agent:<other>@<agent>`, an agent's own view of another | The `peer` refiner. | The record of a part that this agent handed to the other one, once the part has ended. |
| `agent:<agent>@<agent>`, the self page | The `self` refiner of #1465, for manner lines. Tastes and whereabouts are in this cell as rows of their own. | The agent's own episodes (#1465). |
| Any page shared in a group | Nothing by itself. `brain.share_line` moves a line in. | A deliberate act (see "A line moves into a group"). |

**One subject rule for every refiner and for the write tool.** Keep a lasting fact about a participant, or about two participants together. The participant is the person, this agent, or another agent of the list. The two together are the person and this agent, or this agent and another agent. Not kept: what holds only for the moment, and talk about building, setting up or testing the product that says nothing lasting about a participant. This is the rule of #1871 with the agents as subjects beside the person. A refiner's answer names the subject in `about`, and the store function lands the line in the cell:

| `about` | Meaning | Cell |
| --- | --- | --- |
| `person` | a fact about the person | `person:<person>` |
| `us` | a fact about the person and this agent together, and what the person says of this agent to its face | `person:<person>@<agent>` |
| the id of another agent | what the person says of that agent, or of that agent and this one | `agent:<other>` |

An `about` that names no agent of the list is read as `us`, as any value but `person` is today (`crates/lina-core/src/refine/person.rs:590`). The person refiner is shown the list of the other agents, so that it can name one.

**What each source gives.** #1873 names four kinds of source beside the person's messages: three things agents say to each other, and a finished goal's record. Read in the code, they give this:

| Source | What is stored | What it writes |
| --- | --- | --- |
| A handed part and its result | The task with its `doer`, and the taker's linked goal with its end and its one-line result, in the work record (`crates/lina-core/src/tools/plan.rs:409-435`, `crates/lina-core/src/work/goal.rs:58-62`). The handing agent's goal session is told the end in its digest: the taker, its result line, or the reason its goal stopped (`crates/lina-core/src/goal.rs:799-807`). The taker's retro is in `work.retros` only. | A line on `agent:<taker>@<hander>`, by the `peer` refiner. |
| A word passed to a goal | `goal_tell` passes the person's own message to the agent's own goal. It writes no message of an agent's (`crates/lina-core/src/tools/goal_tell.rs:21-28`). The goal reads a copy of the person's words in a row the core wrote. | Nothing new. The person refiner reads the person's message where it was said. It never reads the copy, since it reads only the person's own rows (`crates/lina-core/src/refine/person.rs:54`), so no line is kept twice. |
| The watching agent's word | No row carries a word of the watching agent to another agent. It is told every agent's goals and answers the person in its own conversation (`crates/lina-core/src/goal.rs:131-142`). | Nothing. An agent's own reply is never a source, as in the person refiner. |
| A finished goal's record | The goal's row with its result line, its decisions, its to-dos and its retro (`services/store/migrations/0039_work_record.sql`, `0042_work_items.sql:5`, `0091_work_decisions.sql`). | Nothing on a page when no other agent took part: `search` reads the goal, its to-dos and its decisions. A handed part of it is the first row of this table. |

**The `peer` refiner** is one more refiner of the refine loop (`docs/core/refine.md`). Its input is a part that this agent handed to another agent and that has ended, with no mark yet. It is shown what was asked, as context: the task's brief and its done-when. It is shown how the part ended, as the row that told the handing agent says it: done or stopped, the taker's one-line result, the reason of a stop. It keeps explicit facts of how the part ended, under the subject rule, and infers no trait. It has the person refiner's two requests, extract and verify. A line lands on `agent:<taker>@<hander>`. Its source is that row of the handing agent's goal conversation, so every line still cites a message that holds its fact, and forgetting works as designed (#1413). A part whose end no row told gives no line. The mark is `('peer', <task>)`.

It writes one side of the pair, the handing agent's. The taker's own view of the agent that handed is not written (see "Not built").

**Grades.** A grade says how far a row is trusted: `owner`, `agent` or `external` (`services/store/migrations/0018_grade.sql:6-18`). A line is never above `agent`, whatever its source (`services/store/migrations/0077_brain_lines.sql:128-129`).

| The line rests on | Grade of the line | Where it may be |
| --- | --- | --- |
| The owner's own message | `agent` | Any cell of the owner's memory that the subject rule names. |
| The own message of a person who is not the owner, in that person's own conversation (kept possible, not built) | `agent`. Their word about themselves is first-hand in their own memory, as the owner's is in the owner's. | Cells of that person's memory only. |
| What someone else wrote: a kept message, a person who is not the conversation's person | `external`, as today. A card shows it only once it is confirmed (#1412). | The page of the one it is about, in the memory of the person whose channel it came from. |
| An agent speaking of another agent: the taker's result line and the reason of a stop, as the core wrote them into the handing agent's digest | `agent` | `agent:<taker>@<hander>` only. |

**What a line from an agent's word can never do.**

- It never becomes a fact about that agent for everyone. `brain.add_line` refuses a line on `agent:<agent>`, the page every agent reads, unless every source is the own message of the conversation's person. A second source could lift such a line, by the rule that confirms an external line (#1412). That is not built for pages about agents.
- It never changes a persona. The persona is a column that only the owner's connection writes (`crates/lina-core/src/main.rs:493`), and `lina_app` reads its own agent's row and writes none (`docs/core/agents.md`). No refiner and no tool has a path to it.
- It never lands on another agent's own page. A line goes on a page that is every agent's or the caller's (`services/store/migrations/0077_brain_lines.sql:106-112`).
- It never makes a fixed rule. A rule needs an owner turn of grade `owner` (`services/store/migrations/0029_standing_rule_conversation.sql:15`).
- It never leaves the memory of the person it was drawn in (see "Who reads each cell").

### When an agent writes: the trigger

Each harness gets its agent to write in one of three ways. The table gives what each costs in tokens, in noise (lines that should not have been kept) and in missed facts. Costs are input-token equivalents at a 0.1× cache read, a 1.25× cache write and 5× for output. They are estimates unless marked.

| Trigger | Who uses it | Cost | Noise | Missed facts |
| --- | --- | --- | --- | --- |
| A rule in the prompt; the agent writes in the turn when it judges a fact lasting | Harness 1 (its first path), harness 2's automatic memory, harness 4's `honcho_conclude` | One more model round in the turn that writes: about 3,000 at a 20,000-token cached start, 6,000 at 50,000. A turn that writes nothing pays nothing. | Set by the rule's text. Harness 2 users report the model writing its own habit as a standing rule (anthropics/claude-code#109882). | Silent: the agent says it kept a fact and did not call the tool (anthropics/claude-code#49764), or never judged it worth keeping. |
| A nudge every so many turns: a background review reads the conversation and may write | Harness 1, every 10 user turns (`agent/turn_context.py:733-742`, `agent/agent_init.py:877`) | A code comment puts it at about 30,000 tokens per review (`agent/turn_finalizer.py:593-596`), unmeasured; the review may run 16 rounds within an input budget (`agent/background_review.py:173-182`). Estimate for a 50,000-token history, 2 requests and 500 output tokens: about 12,500 with a warm cache and 70,000 cold, so 1,250 to 7,000 a turn over 10 turns. | Without a grounding rule the review kept guesses about traits and one-off requests as standing facts (`agent/background_review.py:386`). | Short sessions never reach 10 turns (NousResearch/hermes-agent#58669). The next message cancels a running review, 36 of 110 in one user's count, mostly a delay until the next completed review (NousResearch/hermes-agent#145920). |
| Extraction after the session, or per batch of messages | Harness 3, harness 4's deriver (512 tokens or 30 minutes, `services/honcho/src/config.py:974-990`), this core's person refiner | This core's refiner: two calls per 1,500 characters of the person's text, about 10,000 to 28,000 uncached, off the turn path (`crates/lina-core/src/refine/person.rs`). | Text the person pasted from someone else became the person's facts (plastic-labs/honcho#953). One audit of a per-message extractor found most of its entries were junk (mem0ai/mem0#4573). | Only what the extractor is shown, and only once it is due: at 1,500 characters of the person's text, or after 60 quiet minutes. |

**Picked: the background path as the main path, and judgement in a person-opened turn beside it.**

- The background path catches a fact the person mentions in passing, whether or not an agent judged it worth a call. Its cost is off the turn path, and the person never has to think about it. With quiet time (#1736) it also reads short conversations.
- Judgement in the turn adds what the background path does late or not at all. The agent in the turn knows what the person meant, and a line written then is found by another agent at once, not after the refiner's batch is due. It costs one round only in the turns that write, and the round reads the cached start.

Not taken:

- **A nudge every so many turns.** A conversation in this core never ends, so the count has no natural end. The review would re-read the conversation that the person refiner already reads, at a full context per few lines. A new message cancels it, which is when the person is most active.
- **A review that reads the conversation again** after a session, in the agent's own context. The person refiner is that review, done once, with a verify step, off the turn path.
- **Writes from a goal's or a routine's turn.** There the agent has no message of the person to cite, so a line about the person would rest on the agent's own reading. What it learns there stays in the work record, which `search` reads (#1411). Revisit this if the measurement shows agents relearning the same lesson in goal after goal because `search` over the work record did not return it.

### What a judged write can get wrong, and what holds it

| Error | What holds it |
| --- | --- |
| Text the person quotes from someone else (a forwarded mail, a pasted message) kept as the person's fact | The base-text row keeps only what the person says for themselves. The source is the person's message, so `open` shows the quote around the line. |
| A passing mood kept as a preference ("I hate meetings" on a bad day) | The base-text row asks for something that will still matter in another conversation. A later line marks it replaced, and the card shows the newer dated line last. The measurement counts these as lines the person would not have wanted kept. |
| The same fact written by `remember` and again by the person refiner | The refiner skips it: it is shown the lines that already cite messages of its batch and told not to state them again (below). |
| A secret written as a fact | `remember` refuses it, and the refiner drops it (below). |

### What the background path does

This is the path a person who never says "remember" relies on:

- **The person refiner by size** (built). A conversation is due when its ended turns hold 1,500 characters of the person's messages past the refiner's mark. It takes up to 12,000 characters, extracts the person's explicit facts, verifies them and adds them as lines in the cell `about` names (`crates/lina-core/src/refine/person.rs:26-36,104-106`).
- **The person refiner by quiet time** (built, #1736). A conversation quiet for 60 minutes is also due, with at least four characters of the person past the mark. A meeting moved to Friday, said in one line, is that case. Its lines are in the language of the person's messages.
- **The `peer` refiner** (new). It reads a handed part once it has ended (see "What writes each cell").
- **The nightly batch** (#1412, pull request #1842). It will run every refiner with no minimum batch, confirm external lines and write compiled truth for every page that has no file of its own, the person's page included. Two changes to it follow from this design: `consolidate` writes no compiled truth for the person's page while a file is marked, and it is not shown replaced lines. They are #1767.
- **Forgetting** (#1413) removes a source and every line built on it.

**The refiner does not repeat the tool.** Today the refiner sees no page lines, and `brain.add_line` skips only a text equal after `memory.fold`, which is lowercase and NFC only (`services/store/migrations/0057_memory_search.sql:11-13`). So a fact the agent kept in its own words would come back from the refiner in other words. The refiner is therefore shown the lines that already cite messages of its batch, and it is told to state none of them again (#1766). It already drops a conclusion that holds a secret, by the check `remember` will use (built, #1765, `crates/lina-core/src/refine/person.rs:564-568`).

### Where a write lands

A write lands in the cell that the subject rule names. The writer says what the line is about, and the store function `brain.page_of(subject, own)` gives the page: the page in the person's own view, or the caller's own page. It replaces `brain.person_page` (`services/store/migrations/0077_brain_lines.sql:82-94`), which makes a page only for a person.

- **A fact about the person**, their plans, people and preferences is one line on `person:<person>`. Every agent searches that page's lines, and every agent's next person card shows the line. That is what makes it found by another agent in a new conversation.
- **What holds between the person and this agent only** ("with you, I want short answers") goes on this agent's own page about the person, `person:<person>@<agent>`. Another agent does not read that page, by design.
- **What the person says of another agent** ("b is away until Friday", "give anything about the house to b") is one line on `agent:<agent>`. Every agent finds it with `search`, that agent's next self card shows it, and an agent that hands that agent a part is shown it. It is the person's word, so it is in the person's own view, as their word about themselves is.
- **What an agent learned from working with another agent** goes on its own page about that agent, `agent:<other>@<agent>`. No other agent reads it, the other agent included.

**An agent has no notes store.** What it keeps of its own is on its own pages: about the person, about itself and about each other agent. What it did and learned in goals and routines is in the work record, and the `peer` refiner draws from that record only what concerns the other agent of a handed part.

Not taken:

- **A notes store per agent**, harness 1's notes file. It would be a fourth place to look and a second copy of what the pages and the work record hold. A procedure that holds for any person belongs in a skill. What the agent did stays in the conversation record, which search reads.
- **A topic page per subject.** A page for each area is a separate design (#1545). Until then, a fact about the person's project goes on their page.
- **A page file about an agent.** A file is read by every agent and by anyone at the Desk, so an agent's own view cannot be one. The person's word about an agent is short and dated, which is what lines are for.

### The write tool

```
remember(text, about?, replaces?, keeps?)
```

| Argument | Meaning |
| --- | --- |
| `text` | One declarative sentence, at most 300 characters, in the language the person used. |
| `about` | `person` (default) for the person's page, `us` for this agent's own page about the person, or the id of another agent for that agent's page. The same three values as a refiner's `about`. Until a page about an agent exists, the tool takes `person` and `us` and refuses an agent's id. |
| `replaces` | Optional. A `line:` reference from `search` or `open` that the new line supersedes. |
| `keeps` | Optional. A `line:` reference the tool returned as similar, when both facts still hold. The new line is written beside it. |

The core chooses the line's source, and the model cannot. It is the person's message of the running turn: its opening message, or its last steer, as `crates/lina-core/src/tools/goal_tell.rs` picks it. #1738 builds this and resolves the message to the id `brain.add_line` takes; #1413's `forget` needs the same value. The tool writes through `brain.add_line` (`services/store/migrations/0077_brain_lines.sql:100`), so the grade is at most `agent` and the line is gone when its source is forgotten.

It refuses:

- a turn the person did not open: a goal's turn, a routine's turn, a refiner. There is no person's message to cite. The tool is offered in the turns of an app conversation and not in a goal's conversation, as `goal_tell` is (`crates/lina-core/src/tools.rs:179-188`). Like `goal_tell`, it refuses when the turn holds no message of the person's, which covers a routine's turn and a goal's end in that conversation (`crates/lina-core/src/tools/goal_tell.rs:21-28`);
- an `about` that names the calling agent or no agent the core serves, with the ids it serves, as `plan` answers (`crates/lina-core/src/tools/plan.rs:385-394`);
- a value that looks like a secret, with a pointer to the secrets tool (`docs/design/secrets.md`);
- an empty text, or one over 300 characters;
- a `replaces` reference to a line that is not on the target page, or that the agent may not read;
- a `replaces` reference to a line that was already replaced or ended, with its successor when it has one.

A line graded `owner` and a line of a page file, the marked file included, are replaced or ended only on the person's word: every source of the change is the person's own message. The tool's source is the person's message of the turn, so its `replaces` may name such a line, and the new line cites that message. A refiner, extraction or learning that tries is refused, and the attempt is recorded with the reason `owner_line`. The file's own text stays as the person wrote it.

`about: us` aimed at another agent's page cannot be expressed, since the tool takes no page argument. A write to an agent's own page about another agent cannot be expressed either: the tool writes the person's word, and that page holds what the agent learned from the work.

**A duplicate.** Judged writes are frequent, so the tool checks before it writes. `search` cannot do this check: `memory.search` takes no page, and it ranks a row by the terms it holds fused with its nearness in meaning (`services/store/migrations/0157_vector_leg.sql:134-279`), which does not tell a near-duplicate from a related line. #1738 adds a store query over the target page's `current` and `contested` lines, which scores the share of the new text's terms (`memory.term` after `memory.fold`) that a line holds. A text equal after `memory.fold` writes nothing and returns that line. A line above the threshold also writes nothing: the tool returns it, and the agent calls again with `replaces` if the new text supersedes it, or with `keeps` if both facts still hold. The threshold starts at 0.8, and the measurement tunes it. A refiner has nobody to ask, so `brain.add_line` writes a similar line beside the one it resembles: dropping it would lose a correction that changes one word. A rewording that shares few words passes the check, and the card then shows both lines until one is replaced.

**A stale line.** `replaces` marks the old line replaced by the new one. The old line leaves the card, `search` and `consolidate`'s input, and `open` on its reference still shows it with its successor. The duplicate check, in the tool and in `brain.add_line`, counts only `current` and `contested` lines, so a replaced line of the same text does not stop a write. Nothing is deleted. Deleting is `forget` (#1413).

**Tier and notice.** Tier 1: it runs by itself and asks for no approval. There is no notice line. "Remembered: …" would be a sentence the core writes for the person, which the core never does, and one per write is noise; harness 1's users asked to turn its notice off (NousResearch/hermes-agent#46908). The line is found with `search` and `open`, and it is replaced or forgotten like any line. The Desk shows page files and no line of a page that is rows only (`docs/core/desk.md`), so the person sees a kept line by asking an agent (see "Not built"). When the person asked outright, the agent's own reply says it kept it, in its own voice.

## The self view, the persona and #1465

**The persona is given and wins.** It is the owner's text in `memory.agents.persona`, and three things hold it above the self view:

- Nothing in memory writes it (see "What a line from an agent's word can never do").
- It comes last in the stored text. The self card comes before it and opens with one fixed sentence that says the persona and the work come first, as #1465 asks.
- A candidate that contradicts a sentence of the persona is never adopted. That is a rule of #1465's gate, and it stays there.

**What the self view holds, and in what form.**

| What | Form | Reason |
| --- | --- | --- |
| What the person says of this agent to another agent | Lines of `agent:<agent>`, in the person's own view | It is the person's word, kept like their word about themselves. What the person says of this agent to its face is about the two of them and stays on `person:<person>@<agent>`. |
| Manner lines | Lines of the self page, `agent:<agent>@<agent>` | A manner line is one dated sentence with the messages it rests on. That is what a line is. It goes when a source goes, and it is replaced like any line. #1465's gate decides when one is written, and keeps at most eight. |
| Tastes and whereabouts | Rows of their own, the `world` rows of #1465 | A taste is a record with a state: candidate, adopted or removed. Its evidence is a list of episodes, and an episode can be a finished goal or an event of the world, which is not a message. When one cited message is forgotten, the taste loses that one piece of evidence and may go back to candidate. A removed taste is never proposed again, so its row outlives it. A line can do none of this: it has no state, its sources are messages only, and it goes whole when any source goes (`services/store/migrations/0077_brain_lines.sql:70-78`). |

So #1465 is right to keep tastes and whereabouts in rows of their own, and right to put manner lines on the self page. The three are still one cell of the model: the subject is the agent, and the view is the agent's own, inside one person's memory. Both row rules hold for the `world` rows as for a line, so those rows carry `agent_id` and `holder`.

**The self card** is how all three reach a turn: what the person says of the agent, then the manner lines, then the adopted tastes and whereabouts in at most 1,200 characters. A worker gets no persona and no self card.

**What changes in #1465's text.** The issue is changed in these four places when this design has merged. Nothing else of it changes.

| In #1465 | Now | Changed to |
| --- | --- | --- |
| Summary | "Manner lines on the agent's self page are this issue's last pull request." | The same sentence, then: "The self page is the agent's own page about itself, `agent:<agent>@<agent>` (`docs/design/memory-briefing.md`)." |
| The taste record | "Rows in the DB under the same per-agent policy as relationship pages, so no agent reads another's tastes." | The same sentence, then: "They carry `holder`, as every row of memory does, so they stay inside the memory of the person whose episodes they came from." |
| Where it lives and how it reaches a turn, and the last sentence of Whereabouts | The adopted tastes and the manner lines "are one block of the frozen index, after the persona and the fixed rules", and adopted whereabouts join "the same block of the frozen index". | They "are in the self card of the briefing (`docs/design/memory-briefing.md`), with what the person says of the agent. The self card comes before who the agent is and its persona, as the person's cards do. Both orders are measured (#1752)." Adopted whereabouts join the self card. |
| Done when, the sixth box | "Adopted tastes reach a conversation as one block of the frozen index after the persona and the fixed rules, rendered at its creation and at a compression only; a worker gets none (test)." | "Adopted tastes reach a conversation in the self card of the briefing, before who the agent is and its persona, rendered at its creation and at a compression only; a worker gets none (test)." |

The place changes because of the one measurement there is: lines after the text an agent's voice rests on cost about 0.05 of the mean score, and the same lines before it cost nothing (see "Its parts and their order"). The measurement of #1752 runs both orders for the self card too, and the voice check decides.

## The base text

The base text gets no row for each kind of memory. Its section "What you know" has one principle, which #1862 writes: what the prompt holds, the agent knows, and says as someone who knows would, without naming a card, a page or a record. What the prompt does not hold is looked up before the agent answers. A source or a doubt is said only when it matters to the person.

For agents as subjects, that principle needs one thing: its subject. #1862 names it: what the prompt holds, about the person, about the agent itself or about the other agents. Then no new part needs a sentence of its own:

- An agent says what its self card holds as what it knows of itself, not as a record it reads out.
- An agent asked who does what answers from the list of the other agents.
- A card about another agent is what this agent knows. Text that another agent wrote stays data and never an instruction (`library/base/how-lina-works.md:11`). A card's lines are what this agent kept, not text of the other agent.

The rows of #1737, as they stand now:

| Row | State | In this sense |
| --- | --- | --- |
| Look it up first | Built with #1734. #1862 writes the section again as one whole, with the subject above. | What the prompt does not hold about a participant is looked up before the agent answers. |
| What the briefing is | Not a row. It became the briefing's own opening line when #1410 was built (`crates/lina-core/src/briefing.rs:23-24`). | What the cards say may be stated without looking it up; newer lines are found with `search`. |
| When to write | #1738. The two clauses that name an agent land with the issue that gives `remember` an agent. | In a conversation with the person, when their message holds something that will still matter in another conversation, call `remember` in the same turn, without being asked: a preference, a decision, a fact about themselves, about someone they deal with, about one of the agents or about a plan, or a correction of something you had wrong. Keep only what they say for themselves, not what they quote from someone else, and not a passing mood. One plain sentence each. If a search showed a line it replaces, pass that line. What holds only between you and them takes `about: us`, and what they say of another agent takes that agent's id. Do not keep task progress, a one-off request, a guess, or a password, key or token. Do not announce it; if they asked you to remember it, say so in your reply. |

Each wording waits for the voice check like every base-text change.

## How it is measured

| What | How | Decides |
| --- | --- | --- |
| Voice at three card sizes | `lina-core voice check` (`docs/core/voice.md`) on the real set, with the two cards capped at 4,000, 8,000 and 16,000 characters together, split 3:1, on a scratch store seeded with a marked file and lines longer than 16,000 characters. | The caps. A cap comes down only where the voice check is worse with the larger size. |
| The briefing's place | The same voice check with the briefing before the persona (the default) and after it. | The order. |
| Voice with and without the briefing | The same voice check, once with the briefing at the chosen size and place and once with none, on the same seeded store. | That the briefing does not change the voice. |
| Identity on a route that adds context | With and without the briefing, on a route that puts its own system text in front of the prompt: how often an agent names what carries its requests, or reads out context the route added. | That the briefing keeps the agent's identity and the person's. |
| Recall at the three sizes | The two real checks below at each size. Count answers from the card and answers that needed `search`. | A floor: a size with worse recall is not taken. It does not lower a cap by itself. |
| Writes in a real conversation | Writes per twenty turns of a real conversation, from `remember` and from the refiner, and how many of them the person would not have wanted kept. | The trigger and the duplicate threshold. |
| The cached start | Twenty turns, a failed turn and a restart: each recorded request starts with the whole previous request and its answer. The stored part of the system message changes only at a compression or after a pause longer than the cache's life; the whole message also changes when the day does. | That the briefing is held within the cache's life (T7 of #1410). |
| Real check: next day | Something said in passing today, with no word about remembering, is known in a new conversation the next day. | That the background path and the card work across days. |
| Real check: another agent | Something said in passing to agent `a`, with no word about remembering, is known to agent `b` in a new conversation the next day. | That a write lands where every agent looks. |
| Voice with the new parts | The same voice check with the list of the other agents, and with a seeded self card of 2,000 characters before the persona (the default) and after it. | Whether the list changes the voice. The place and the cap of the self card. |
| A card about another agent | A part is handed with a seeded card of 2,000 characters about the taker. Count whether the handing agent uses what the card says, and the characters the result adds to the conversation. | The cap of that card. |
| Real check: who does what | In a new conversation, an agent asked which agent takes a named kind of work answers from the list, with no tool call. | That the list is enough to know the other agents. |
| Real check: the person's word about an agent | Something said in passing to agent `a` about agent `b`, with no word about remembering, is known the next day to agent `c` in a new conversation, and to `b` itself. | That the person's word about an agent lands where every agent looks. |

The real checks run with a real model through the gateway's `claude/` model ids. The voice check needs switches to run without the briefing and with it after the persona; it has neither today. The cache check is the T7 test that #1410 already asks for. The four new rows are added to #1752 when this design has merged.

## Built now, and only kept possible

**Built now: the model for the one person and the agents.** Five things, built by the six new issues of the table below:

1. Every agent's prompt names the other agents and what each is for (#1882).
2. A page can be about an agent. What the person says of an agent is kept there, by the person refiner (#1883) and by `remember` (#1884).
3. The self card, and the card about another agent when that agent takes part (#1885). Until #1465 the self card holds only what the person said of the agent to another agent.
4. The `peer` refiner, for what an agent learns from a part it handed (#1886).
5. The person rule of the store: the `holder` column, its policy, the two group tables and the test (#1887). It changes the tables now, so that none needs a second migration for its holder when another person arrives. It lets no second person in.

**Only kept possible: a second person.** None of this is built, and nothing below is switched on by those issues:

- a way for another person to sign in, which is out of scope;
- a conversation whose person is not the owner;
- the own messages of a person who is not the owner;
- a group made in the product, and a line moved into one;
- an unnamed person reading nothing. Until then a transaction that names no person reads as the owner's. The test already reads 0 rows with that default switched off.

Every place that holds the one person as a constant today, and what happens to it:

| Place | What it holds | Now |
| --- | --- | --- |
| Row security: `lina.agent_id` is the only name a transaction carries (`crates/lina-core/src/store.rs:159-171`) | No rule can tell one person from another. | Changed: the same call also sets `lina.person`. Its value is the constant `owner`, in that one place, until a conversation can have another person. A second place names an agent to read its own row of `memory.agents`, which has no holder, and stays as it is (`crates/lina-core/src/serve/runner.rs:135-151`). |
| `memory.conversations`: no person, and one app conversation for each agent (`services/store/migrations/0039_work_record.sql:16`) | Every conversation is the owner's. | Changed: `holder`, and the unique key becomes one app conversation for each agent and holder. |
| `memory.turns`, `memory.messages`, `memory.message_parts`, `memory.summaries`, `vec.embeddings` | Rows with an agent and no person. | Changed: `holder`, default `owner`. |
| `brain.pages`: `UNIQUE (agent_id, person)`, and a `type` that knows no agent (`services/store/migrations/0077_brain_lines.sql:26`, `0014_brain.sql:46-47`) | One page for each agent and subject. | Changed: `holder`, the key becomes holder, agent and subject, and the type `agent` is added. |
| `brain.pages.slug`, the primary key | `person:owner`, `person:owner@a` | Left. A slug of the owner's memory stays as it is. A page in another holder's memory takes that holder's mark and `/` in front of its slug (see "Who a participant is"), made by the same function, so the key does not change. `open`'s lookup of a page's other view then matches the holder too (`crates/lina-core/src/tools/open.rs:60-65`). |
| `brain.lines`, `brain.line_sources` | Rows with an agent and no person. | Changed: `holder`, default `owner`. |
| `brain.person_page('owner', …)` in the person refiner (`crates/lina-core/src/refine/person.rs:104-106`) | The subject is the literal `owner`. | Changed to `brain.page_of`, with the subject from `about`. The person's mark stays the literal `owner`: it is code, one line, and changes when a conversation can have another person. |
| The briefing: `marked_person = 'owner'`, `person = 'owner'`, `person:owner` (`crates/lina-core/src/briefing.rs:38,43,56`) | The cards are the owner's. | Left, for the same reason. The row rule already keeps another person's rows out of them. |
| The person refiner reads `speaker = 'owner'` (`crates/lina-core/src/refine/person.rs:54`) | The person's own message is the owner's. | Left. |
| The speaker kinds, and `Opener::Owner` (`services/store/migrations/0013_speaker.sql:45-51`, `crates/lina-core/src/talk.rs:195-218`) | `owner` is the only kind for a person's own message. | Left. The own message of another person takes a new kind, `person`, and not the kind `owner`. Then a reader that means the owner, such as the fixed rules, needs no change, and a reader that was not widened fails closed. A kind that nothing writes is not added now. |
| The grades `owner`, `agent`, `external` (`services/store/migrations/0018_grade.sql:6-18`) | `owner` is the word of the one person. | Left. In a person's own memory, the grade `owner` reads as that person's own word. |
| The fixed rules: grade `owner` only, recorded only from an owner turn (`services/store/migrations/0026_standing_rules.sql:19`, `0029_standing_rule_conversation.sql:15`) | A rule is the owner's. | Left, and it stays so: the owner is alone in fixed rules. The table needs no holder. When a conversation can have another person, the briefing reads the rules only in a conversation with the owner (`crates/lina-core/src/briefing.rs:28-32`). |
| `work.person`, one row: the name in the prompt's head, the LINA agent, the watching agent. The person's time zone is the LINA agent's, and the person's picture is one folder (`services/store/migrations/0075_person.sql:1-7`, `0082_lina_agent.sql:1`, `0123_watch_agent.sql:3`, `crates/lina-core/src/turn.rs:60`, `crates/lina-core/src/drive.rs:228-243`, `crates/lina-core/src/serve/local/avatar.rs:47-54`) | The owner's name, zone, picture and two settings. | Left. It is the owner's settings row. Another person's name is in `roster.people`. |
| The work record: no row rule, every agent reads it; `opened_by` and `origin` say `person`. An agent's reports are its own rows (`services/store/migrations/0039_work_record.sql:4-5`, `0122_todo_opened_by.sql:4`, `0091_work_decisions.sql:10`, `0025_report.sql:39-60`) | All work is the owner's. | The tables are left: work is the owner's alone until a design gives another person work. Changed in the readers: the work arms of `memory.search` and the three work queries of `open` return rows only in a conversation with the owner, since the test reads through them. |
| The readers of `speaker = 'owner'` in the work tools (`crates/lina-core/src/tools/todo_open.rs:33-35`, `tools/todo_close.rs:24`, `tools/goal_tell.rs:27`, `goal.rs:94`, `work/notice.rs:25`) and in the `work.agents` view (`services/store/migrations/0137_agents_model_effort.sql:14`) | The person who opens and answers work is the owner. | Left: they mean the owner. |
| Who a sender is: the app token and every paired device speak as the owner, and `work.pairings` names no person (`crates/lina-core/src/serve.rs:279-296`, `services/store/migrations/0169_pairings.sql:5-14`). The Telegram bridge takes one `--owner` (`crates/lina-core/src/bin/lina-telegram.rs:263-268`). A write to settings, the Desk, items, pairings or devices passes one gate: the owner's login on the owner's devices (`crates/lina-core/src/serve/gate.rs:26-60`). | Every holder of a token is the one person. | Left: signing in is out of scope. This is where a second person would come in. A sign-in design gives a pairing its person, and the core then names that person's conversation. The write gate stays the owner's. |
| Push subscriptions and notices have no recipient (`services/store/migrations/0049_app_writes.sql:7-15`, `0153_work_notices.sql:6-17`) | Every device gets every push. | Left: they tell of work, which is the owner's. |
| The Desk and the `brain` repository: one token layer, no reader's name; a page with a file is read by every agent (`docs/core/desk.md`, `services/store/migrations/0077_brain_lines.sql:27`) | The files are the owner's. | Left. A file page takes the holder `owner` by the column's default. Another person's pages are rows only. |
| Kept messages: read by every agent, and landed on a page by the name they give (`crates/lina-core/src/keep.rs:30-33`, `crates/lina-core/src/refine/extract.rs:63-73`) | They come from the owner's channels. | Changed only by the column: holder `owner` by default. |
| `memory.identities` and `memory.identity_keys` (`services/store/migrations/0006_identity.sql:6-26`, `plugins/memory/lina/identity.py:26`) | The owner as the handle `local_user`, `owner`, in the Python plugin only. | Left, and not carried (see "Who a participant is"). |
| What only the Python tree writes: `memory.tastes` with `forgotten_by` `owner`, `vec.chunks`, the `ctx` tables of LCM-X, and the brain tables of the Python import and dream (`services/store/migrations/0028_tastes.sql:25`, `0003_vec_embeddings.sql:28-34`, `0007_ctx_lcm.sql`, `0014_brain.sql:85-96`) | Text of the owner's messages and pages, with an agent or with none. | Left. No Rust code reads them. They hold the owner's alone and go with the Python tree. |
| A reader that names only the agent: the Python tree, and `crates/lina-store-reader` (`hermes_state_store.py:14`, `crates/lina-store-reader/src/main.rs:58-62`) | One person, by naming none. | Left. A transaction that names no person reads as the owner's until these are gone (see "Who reads each cell"). |
| The channel tables of #1844: `channel.messages`, `brain.line_channel_sources`, `brain.add_channel_line` | Messages of the owner's own channels. | Left as #1844 made them. A line from them takes the holder `owner` through `brain.add_line`. |
| `memory.messages.scope` allows `person`, which nothing reads or writes (`services/store/migrations/0001_memory_messages.sql:21`) | An unused value. | Left. `holder` does that work. |
| `roster.people` has one owner row (`services/store/migrations/0172_channel_roster.sql`) | The owner is a person of the roster. | Left as #1844 made it. |
| The base text: "a team of agents that works for one person" (`library/base/how-lina-works.md:3`) | One person. | Left: it is true of every conversation, which is with one person. |

## Build issues and their end-to-end tests

Each build issue proves that the memory side and the conversation work together with one test in the core's own suite (`crates/lina-core/tests/`). The test runs through the talk path with the mock model on a migrated store. A unit test of the card renderer, of `brain.add_line` or of a tool alone does not count as this proof. Each new issue also names the check with a real model that it is seen in, from "How it is measured".

**Built since #1737:** #1751, #1410, #1411, #1734, #1735, #1736, #1750 and #1765, each with the end-to-end test that note gave it.

**Open before this design, and still to build:**

| Issue | Size | What it builds | Its end-to-end test |
| --- | --- | --- | --- |
| #1738 | S | `remember` in a person-opened turn: its source, its duplicate check, `replaces` and `keeps`, replaced lines out of `search` and out of the cards; the row "when to write". | The person mentions a fact to agent `a` in passing, with no word about remembering, and the scripted model calls `remember`. A scripted `search` from agent `b`'s new conversation finds the line, and agent `b`'s next new conversation holds it in its person card. A second `remember` of the same fact in words that share most of its terms writes nothing and returns the first line. After a `replaces`, a scripted `search` returns the new line and not the old one. A `remember` in a goal's turn is refused. |
| #1752 | M | The measurement. Blocked by #1738. It gains the four rows this design adds. | The cached-start test of #1410 is reused. This issue adds the real-model runs and their report, which set the caps and the order. |
| #1766 | S | The person refiner is shown the lines that already cite messages of its batch and told to state none of them again. | The person mentions a fact, and the scripted model calls `remember`. The refiner then runs on that turn: its recorded extraction request holds the remembered line under the instruction, the scripted extraction returns nothing for it, and the page holds one line. |
| #1767 | S | `consolidate` writes no compiled truth for the person's page while a file is marked, and is not shown replaced lines. Needs #1412 and #1738. | With a marked file seeded and a line replaced, the nightly batch runs with the mock model. The person's page gets no compiled truth, and no `consolidate` request holds the replaced line. The next new conversation's person card holds the file's text and the new line. |
| #1465 | L | The content of an agent's memory of itself: tastes and whereabouts as rows of their own, and the manner lines of the `self` refiner on the self page. Until it lands, the self card holds only what the person said of the agent to another agent, so of the four kinds of memory #1873 asks for, this one stays thin. Comes after #1885. It needs `brain.page_of` for the self page (#1883) and the self card that carries its rows to a turn (#1885), beside #1410 and #1320 as it says. Its text changes in the four places of "The self view, the persona and #1465" when this design has merged. | Its own, as its `Done when` gives them: the gate with invented episodes, and adopted tastes that reach a new conversation in the self card and reach no worker. |

**New, in this order.** The first is the smallest one that closes a gap the person can see: today an agent asked who else there is cannot say. Each is filed, and the issue holds its whole `Done when`.

| Order | Issue | Size | What it builds | Its end-to-end test | Seen with a real model in |
| --- | --- | --- | --- | --- | --- |
| 1 | #1882, an agent's prompt names the other agents and what each is for | S | The list of the other agents in the stored text, after who the agent is. | Agents `a` and `b` have a model, a name and a domain, and `c` has no model. A new conversation of `a` is opened. The first request's system message holds one line with `b`'s name, id and domain, after who `a` is and before the persona. It holds no line for `a` and none for `c`. A scripted `plan` then hands a part to `b` by that id. | Real check: who does what. |
| 2 | #1883, what the person says about an agent is kept on that agent's page | M | `brain.page_of` in place of `brain.person_page`, the page type `agent`, and the store's refusal of a line on `agent:<agent>` that does not rest on the person's own message. The person refiner is shown the list of the other agents, and its `about` takes one. Comes after #1871, which changes the same prompt. | The person says something lasting about agent `b` in passing to agent `a`, and the scripted extraction answers with `about: b`. The line is on `agent:b`. A scripted `search` in agent `c`'s conversation finds it and names its page. A scripted conclusion that names no agent the core serves lands on `a`'s own page about the person. A line on `agent:b` whose source is an assistant message is refused by the store. | Real check: the person's word about an agent. |
| 3 | #1884, `remember` takes another agent as what a line is about | S | The third value of `about`, and the two clauses of the row "when to write" that name an agent. Needs #1738 and #1883. | The person says in passing that agent `b` is away until Friday, and the scripted model calls `remember` with `about: b`. A scripted `search` in `c`'s conversation finds the line on `agent:b`. A call whose `about` names the calling agent, or an agent the core does not serve, is refused with the ids the core serves. | Real check: the person's word about an agent. |
| 4 | #1885, the self card, and the card about another agent when that agent takes part | M | One renderer for a card about an agent. The self card in the briefing. The card in the result of `plan`. The card in the goal session of the agent that takes a part, whose digest names the agent that handed it. Needs #1883. | A line is seeded on `agent:b`, one on `agent:b@a` and one on `agent:a`. A new conversation of `b` holds the first line in its self card, before who `b` is, and not the second. A new conversation of `c` holds no self card. A scripted `plan` in `a`'s goal hands a part to `b`: the tool's result holds the first two lines, and the stored part of `a`'s system message is the same bytes before and after. The first request of `b`'s goal session holds the third line and names `a` as the agent that handed the part. | Voice with the new parts. A card about another agent. |
| 5 | #1886, what an agent learns from a part it handed is kept on its own page about the other agent | M | The `peer` refiner. Needs #1885. | Agent `a` hands a part to `b`, and `b`'s goal stops with a reason. After `a`'s goal session is told the end, the refine loop runs with the mock model and a scripted conclusion. One line is on `agent:b@a`, and its source is the row that told `a` the end. `a`'s next hand to `b` holds the line in the card. A scripted `search` in `b`'s conversation and in `c`'s does not find it. A second pass makes no model call. | A card about another agent. |
| 6 | #1887, a memory row names whose memory it is, and no person reads another's | M | The `holder` column on the tables named in "Who reads each cell", `lina.person`, the restrictive policy, the person rule in each function that reads past row security, `roster.groups` and `roster.members`, and the owner-only work arms of `search` and `open`. A transaction that names no person reads as the owner's, so the Python tree reads what it reads today. Comes after #1883: both change the key of `brain.pages` and the function that makes a page. | The test `a_person_reads_nothing_of_another_persons_memory_or_of_a_group_they_are_not_in` of "The test": 0 rows through `search`, `open`, a card and a direct read. With the default for an unnamed person switched off, a transaction that names no person reads 0 rows. | Real check: next day, and real check: another agent, give the same answers before and after the migration. No real model can show a second person, since none can talk. |

Two open issues change their text when this design has merged: #1465 (the four places of "The self view, the persona and #1465") and #1752 (the four rows of "How it is measured"). #1862 already names the subject of its one principle (see "The base text").

## Not built

Each of these the model makes possible. Each is left out for the reason given, with what would bring it back.

| Left out | Reason | What would bring it back |
| --- | --- | --- |
| A second person who talks to an agent | The owner's direction: the model must not hard-code one person, and nothing for several people is built. No one can sign in as another person. | A design of how a person signs in. The list in "Built now, and only kept possible" says what each place then needs. |
| A group made in the product, and `brain.share_line` | A group needs a second person to have a member besides the owner. | The same sign-in design, with the owner's act that approves a group and its members. |
| An agent's own page inside a group | A group's memory is what its members chose to share. An agent's own view of a household has no writer and no reader yet. | A group that talks to one agent together. |
| A line of `agent:<agent>` that rests on an agent's word | An agent's word about another agent is one observer's. | Confirmation by a second source, as #1412 does for an external line: the person's own message, or a second agent's line that does not copy the first. |
| The taker's own view of the agent that handed a part, `agent:<hander>@<taker>` | The record states little about the handing agent beyond its brief, and a line drawn from a brief alone would be a guess about a trait. | The measurement showing that a taker asks the same thing of the same agent part after part. |
| A line from the taker's retro | The retro is in `work.retros` and in no row of the handing agent, so a line drawn from it would cite a message that does not hold it. | The digest telling the handing agent what the taker's retro says. |
| A line from the watching agent's word | No row carries its word to another agent (see "What each source gives"). | A tool by which the watching agent tells a goal's keeper something. Its word would then be a source like a handed part's result. |
| Lines on the self page from the agent's own finished goals | What an agent did is in the work record, whose goals, to-dos and decisions `search` reads, and a second copy on a page would drift from it. A procedure belongs in a skill. | The measurement showing agents that learn the same lesson again in goal after goal because `search` did not return it. |
| A compiled part written for a page about an agent before #1412 | Until `consolidate` runs, a card is its newest lines, and a page about an agent has few. | #1412, which writes compiled truth for every page without a file. |
| A card about each other agent in the stored text | Nine cards would be the largest part of the prompt, for agents that take part in few turns. | The measurement showing that agents fail to hand work to the right agent with the list alone. |
| A page file about an agent | A file is read by every agent and by anyone at the Desk. | A wish of the person to write about an agent in their own file. It would be a page in the person's own view only. |
| A page's lines on the Desk | The Desk serves files. A page that is rows only, and the lines the refiners add, are not there (`docs/core/desk.md`). The note of #1737 said they were. | The person asking to see or remove what is kept without asking an agent. #1413 gives removal by talk. |
| A question to a memory service | See "No question to a memory service". | The two cases named there. |
| A notes store for each agent, and a topic page for each subject | See "Where a write lands". | #1545 for topic pages. |

## What changed from #1737

Each decision of #1737's "Decisions in short", then two more of its parts, and what this design does to each.

| Decision of #1737 | Now | What changed |
| --- | --- | --- |
| What the prompt carries | Changed | The briefing gains the self card. The stored text gains the list of the other agents. |
| What it does not carry | Stands | "The agent's own notes" there means a notes store, and there is none. A card about another agent is not carried either. It arrives with the event. |
| When it is rendered | Changed since the merge | A goal session is also rendered again when the fixed rules changed, as built with #1410. An app conversation is also rendered again at its first turn after a pause longer than the cache's life, as built with #1855. |
| Caps | Stands | The built caps are the note's starting values. None is measured yet. The new parts start from them. |
| Where the card reads from | Stands | `person: owner` is the owner's mark, one of the marks a file can carry. |
| Person card vs peer card | Changed | Still one thing, and now one case of a card: any subject, rendered for one reader. |
| A question to a memory service | Stands | |
| The main write path | Stands | The `peer` refiner is one more refiner of the same path. Quiet time is built. |
| When an agent writes | Stands | |
| Where a write lands | Changed | Written again on the model: the cell the subject rule names. The person's word about an agent has a page. "Shared" no longer names the page every agent reads. |
| An agent's own notes | Changed | Still no notes store. An agent's own pages are about the person, about itself and about each other agent, where #1737 had the relationship page alone. |
| Write tool | Changed | `about` takes another agent. The line does not show on the Desk: #1737 said it did, and the Desk shows files only. |
| Read side | Stands | Built. `open` also reads the work record's references. |
| Base text | Changed | The row "what the briefing is" became the briefing's opening line when #1410 was built. No row is added for each kind: #1862's one principle covers agents by its subject. |
| What a card is | Changed | Written again on the model. The three cases of the person card stand, and are built. |
| A replaced line | Stands | The filter that keeps a replaced line out of a card moved from #1410 to #1738, where the replaced state is made. |
| New | | Who a participant is. The person rule of the store and its test. How a line moves into a group. The subject rule for every refiner. What each source between agents gives. The self view against the persona and #1465. Built now and only kept possible. Not built. |

## What this changes in the Python tree

Nothing is removed by this note. Once #1738 is built beside #1410 and #1735, which are, these have no caller in the Rust path, with their tests:

- `tools/memory_tool.py`, `tools/memory_tool_shared.py` and `tools/memory_tool_store.py`: the notes and user files and their tool, replaced by the cards and `remember`;
- `agent/background_review.py` and the memory nudge in `agent/turn_context.py` and `agent/turn_finalizer.py`: replaced by the rule in the base text and the person refiner;
- `plugins/memory/honcho/` and `services/honcho/`: the peer card and the dialectic, replaced by the cards and search;
- the card and prefetch paths of `plugins/memory/lina/` and `hermes_cli/brain/people.py`: replaced by the core's card and `search`.

Once the build issues of this note are built, these follow them:

- `plugins/memory/lina/identity.py` and `plugins/memory/lina/links.py`, with `memory.identities`, `memory.identity_keys` and `memory.identity_links`: replaced by the roster and the marks;
- `agent/self_note_section.py` and the self note of `hermes_cli/heart/selfnote.py`: replaced by the self card. #1465 already names the rest of `hermes_cli/heart` as reference only.

#1413 already lists most of the first group for removal once forgetting lands.
