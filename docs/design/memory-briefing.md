# The briefing an agent carries, what it looks up, and how it writes

Design note for lina#1737, part of the Rust core (#422, stage 4 #1315). It settles three things for the core:

- what every agent carries in its prompt about the person;
- what the agent looks up with a tool instead;
- when and how the agent writes what is worth keeping, by its own judgement or when asked.

It rewrites the plan of #1410, #1411 and #1734, and it decides the tool of #1738.

Code is cited as `path:line` at `dev` 94d87f9cdb. "Read" means the claim comes from reading code or documentation. "Measured" means something ran. "Estimate" means arithmetic on a stated assumption.

## Decisions in short

| Question | Decision |
| --- | --- |
| What the prompt carries | The briefing: the person's fixed rules, the person card and the agent's relationship card. It follows the base text and the persona. |
| What it does not carry | To-dos, goals, decisions, search hits, the agent's own notes, the date and time. |
| When it is rendered | When a conversation or a goal session is created, and at each compression. Never between. |
| Caps | Fixed rules 4,000 characters. Person card 6,000. Relationship card 2,000. The two cards start at 8,000 together and come down only on measurement. |
| Where the card reads from | The person's page file marked `person: owner` is the compiled part. The newest lines from the refiners and `remember` follow it. With no file, the card is the lines alone. Two marked files are reported as data. A line the file already says is not shown. |
| Person card vs peer card | One thing. The person card is the successor of the peer card: the page's compiled truth and its newest lines. |
| A question to a memory service | Not built. The agent searches, opens and reasons on what it finds. |
| When an agent writes | By its own judgement, in the turn, when it hears or learns something lasting; "remember this" is the rare case of the same call. No nudge every so many turns. |
| The background path | The person refiner by size (built) and by quiet time (#1736), and the nightly batch (#1412), catch what the agent did not keep. The refiner is shown the lines already written from its batch and does not repeat them. |
| Where a write lands | A line on the person's shared page, which every agent searches and every agent's card shows. What holds for this agent only goes on its relationship page. |
| An agent's own notes | Its lines on its relationship page, including what it learned from its own work. No separate notes store. |
| Write tool | `remember(text, about?, replaces?, keeps?)`, sourced by the core to the person's newest message in the turn. It checks for a near-duplicate before it writes, and a line from a turn that read outside text is graded `external`. It runs by itself, with no line of notice to the person. |
| Read side | `search`, `open`, and the to-do and goal list of #1735. |
| Base text | Three rows: look it up first, what the briefing is, when to write. |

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
- **What goes wrong.** The upstream documentation says a claimed save without a tool call saves nothing. Open upstream reports include a full store failing without telling the user and a stale snapshot in long sessions. Addressing an entry by substring makes `patch` fail on a near-repeat. The review fork costs a full context read for a few lines.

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

## The briefing

### Its parts and their order

The system message of every conversation and goal session holds, in this order:

1. The base text: part 1 of `library/base/how-lina-works.md` and the other two base files (`crates/lina-core/src/prompt.rs:4`).
2. Who the agent is and its persona (`crates/lina-core/src/prompt.rs:14`).
3. **The fixed rules:** the person's standing sentences that this agent may read, in scope order (`docs/design/standing-rules.md`).
4. **The person card:** a card of the person's shared page, `person:<person>`.
5. **The relationship card:** a card of this agent's own page about the person, `person:<person>@<agent>`.

After a compression, the summary block follows the relationship card in the same message. The briefing is parts 3 to 5.

The order runs from what never changes to what changes most. Parts 1 and 2 are the same for every conversation of an agent. Part 3 changes when the person changes a rule. Parts 4 and 5 change whenever a refiner or `remember` adds a line. Since each part is frozen until the next render anyway, the order does not change how often the cache is written. It keeps a shared start for the tooling that reads prompts.

The briefing holds nothing else. Not taken:

- **To-dos, goals and decisions.** They change several times a day and are read with one call (#1735). In a frozen prompt they would be stale within the hour and would tell the agent something false.
- **The date and time.** The first line of each message that opens a turn already carries them, in the agent's time zone (`crates/lina-core/src/turn.rs:65-68`).
- **Search hits injected every turn**, as harness 4 does standalone and the Python tree's `prefetch` does. They grow the history every turn and pick for the agent what is relevant.
- **An index of pages.** Search finds pages, so a list of names in the prompt repeats it.

### What a card is

A card is a compiled part, then the newest lines that fit, shown oldest first.

**The person card reads from the person's page file.** Its compiled part is the page file in the brain repository that has type `person` and carries `person: owner` in its front matter. The compiled part is the file's text between the front matter and the timeline divider (`docs/core/brain.md`). The person reads and edits that file on the Desk, so the card has no second copy to drift from. The core does not write the file, and the nightly `consolidate` writes no compiled truth of its own for the person's shared page while such a file exists.

The lines follow the compiled part. They are the marked file's own timeline lines, which the person wrote (grade `owner`), and the lines the refiners and `remember` add to the person's shared page, `person:<person>`. A card shows lines of grade `owner` or `agent`, and `external` lines only once confirmed. A replaced line is not shown. Each line carries its date, and the card says that a dated line newer than the file wins over the file.

Three cases are decided:

| Case | The person card |
| --- | --- |
| No file is marked | The lines alone, up to the cap. |
| Two or more files are marked | No compiled part, refused as data. The card says that the files named are both marked, with their `page:` references, and shows the lines alone. The agent can tell the person. The core picks neither, since either pick could be the stale one. |
| A line the file already says | Not shown. A line is skipped when its text, after `memory.fold`, is contained in the folded compiled part. A line the person has since copied into the file leaves the card at the next render, and the file says it once. |

A compiled part longer than its share of the card (see Caps) is cut at a line boundary and ends with the file's `page:` reference, so the agent can open the rest. The relationship card has no file. Its compiled part is the compiled truth of `person:<person>@<agent>` that `consolidate` writes (#1412), then that page's lines.

This is the Python `card` (`hermes_cli/brain/people.py:113-127`) with four changes:

- It finds the file by `person: owner`, where the Python card finds it by `person_id` (`hermes_cli/brain/people.py:72`).
- Two marked files are reported to the agent as data, where the Python card uses none and only logs a warning.
- Unconfirmed external text stays out of the card altogether, where the Python card quotes it in a data block.
- Replaced lines and lines the file already says are skipped.

Today `brain.index` records nothing from a file's front matter that marks it (`services/store/migrations/0077_brain_lines.sql:170`), so the core cannot find the marked file yet. The mark cannot go in `brain.pages.person`: that column is unique per owner (`0077_brain_lines.sql:26`) and already names the shared page `person:<person>`, and two marked files must both be stored to be reported. The mark goes in a new column, `marked_person`, with no unique key. That is a build issue below, and #1410 depends on it.

**The person card is the successor of the peer card.** They are one thing, not two. The peer card held up to 40 prefixed facts written by a memory service. The person card is the person's page as the core compiled it, with its newest lines. Nothing else in the briefing repeats it: there is no peer card, no user representation and no "user file" beside it.

### Caps

| Part | Cap in characters | Reason |
| --- | --- | --- |
| Fixed rules | 4,000 | The cap of `docs/design/standing-rules.md` §5. Over it, the rules are never cut silently, and that design says what happens. |
| Person card | 6,000 | The same as `consolidate`'s cap on compiled truth (#1412). The compiled part takes at most 4,500 of it, and 1,500 are kept for the newest lines whenever there are any. The core never writes the marked file, so no pass folds new lines into it: without the kept room, a long file would hide every new line. |
| Relationship card | 2,000 | What is particular to this agent and the person is short. Its compiled part takes at most 1,200, and the rest is kept for lines. Room it leaves free does not go to the person card, so neither card's size depends on the other's. |

The two cards start at 8,000 characters together, as the issue asks. That is generous on purpose: harness 1's three stores hold 6,075 characters together, set with no measurement found, harness 4's checked card path allows 8,000, and a card cut too short loses the newest correction. The caps come down only where the voice check or the cost of the cached start says so, and never below the size whose recall is as good as 8,000's.

A card under its cap is not padded, so the cost below is the most the two cards cost.

### When it is rendered

The core renders the system message when it creates a conversation or a goal session, and at each compression. It stores it in `memory.conversations.system_prompt` (`services/store/migrations/0034_core_turns.sql`), as it does today (`crates/lina-core/src/turn.rs:496-501`, `crates/lina-core/src/compress.rs:33`). `request()` reads the stored text and computes nothing (`crates/lina-core/src/turn.rs:1234`).

- A new line on the person's page reaches a running conversation at its next compression, never between.
- A failed turn and a restart reuse the stored text.
- A goal session is never compressed (`docs/core/compress.md`), so its briefing is the one of the moment it was created.

Not taken: a render at every turn, or after each `remember`. Either would write the whole cached start again. What changed in the conversation is already in its history: the person said it, and the tool's result said it was kept.

### What it costs

A briefing frozen per conversation is written to the cache once and read on every later turn. The table gives its cost for three sizes of the two cards together. The cost is given in input-token equivalents, using the published multipliers of 1.25× for a cache write with the five-minute life, 2× with the one-hour life (#1727), and 0.1× for a cache read.

Tokens are an estimate at 2.75 characters a token, the figure the Python tree uses (`hermes_cli/config_defaults.py:1251-1255`). Korean text takes more tokens a character, so the measurement replaces this figure. For scale, the three base files are 25,782 characters, or about 9,400 tokens on the same estimate.

| Cards | Tokens | One read | One write, 5 min | One write, 1 h | 20 turns, no pause | 20 turns, 5 pauses |
| --- | --- | --- | --- | --- | --- | --- |
| 2,000 | 727 | 73 | 909 | 1,455 | 2,291 | 5,636 |
| 4,000 | 1,455 | 145 | 1,818 | 2,909 | 4,582 | 11,273 |
| 8,000 | 2,909 | 291 | 3,636 | 5,818 | 9,164 | 22,545 |

"No pause" is one write and 19 reads. "5 pauses" is five writes and 15 reads, for a person who comes back after the cache expired four times. At the largest size, the briefing adds about 290 token equivalents to each cached turn. The fixed rules at their cap add about 1,455 more tokens, or about 145 token equivalents on each cached turn.

The cost per turn is small at every size, so cost alone lowers the cap only when pauses dominate, and #1727 addresses that case for the whole prompt.

## What the agent looks up

Everything not in the briefing is read with a tool:

- **`search(query, limit?)`** over the agent's own messages and summaries, shared messages, and readable brain lines and pages (`crates/lina-core/src/tools/`). #1030 adds its vector leg and #1411 adds the work record.
- **`open(ref)`** reads a `msg:`, `sum:`, `line:` or `page:` reference.
- **The to-do and goal list** of #1735: the agent's open to-dos and unfinished goals in one call.

### No question to a memory service

The core does not build a service that answers "what is known about the person?" with its own reasoning. The agent searches, opens and reasons on what it finds.

This is a choice, for four reasons:

- The agent's own model already reasons. A second model's answer is an unsourced paraphrase that the agent cannot check, while a search hit carries a reference the agent can open and cite.
- It costs a second model call per question, and harness 4's first turn waits up to 5 s for it.
- It needs its own store of derived facts, which repeats the page's lines and compiled truth.
- Its failures are hidden in the service: a cut answer, a timeout the server does not stop, and pasted text taken as the person's fact.

Revisit this if the two real checks below fail because the facts were found but not put together. One case is an answer that needs lines from several pages, each found by search, that the agent did not combine. Revisit it also if the measured search and open rounds per question cost more than one such call would.

## How the agent writes

The person does not manage memory by command. They expect an agent to keep what is worth keeping by itself. So the agent's own judgement is the main caller of the write tool, and "remember this" from the person is the rare case of the same call.

### When an agent writes: the trigger

Each harness gets its agent to write in one of three ways. The table gives what each costs in tokens, in noise (lines that should not have been kept) and in missed facts. Costs are input-token equivalents at a 0.1× cache read, a 1.25× cache write and 5× for output. They are estimates unless marked.

| Trigger | Who uses it | Cost | Noise | Missed facts |
| --- | --- | --- | --- | --- |
| A rule in the prompt; the agent writes in the turn when it judges a fact lasting | Harness 1 (its first path), harness 2's automatic memory, harness 4's `honcho_conclude` | One more model round in the turn that writes: about 3,000 at a 20,000-token cached start, 6,000 at 50,000. A turn that writes nothing pays nothing. | Set by the rule's text. Harness 2 users report the model writing its own habit as a standing rule (anthropics/claude-code#109882). | Silent: the agent says it kept a fact and did not call the tool (anthropics/claude-code#49764), or never judged it worth keeping. |
| A nudge every so many turns: a background review reads the conversation and may write | Harness 1, every 10 user turns (`agent/turn_context.py:733-742`) | A code comment puts it at about 30,000 tokens per review (`agent/turn_finalizer.py:593`), unmeasured; the review may run 16 rounds within an input budget (`agent/background_review.py:173-182`). Estimate for a 50,000-token history, 2 requests and 500 output tokens: about 12,500 with a warm cache and 70,000 cold, so 1,250 to 7,000 a turn over 10 turns. | Without a grounding rule the review kept guesses about traits and one-off requests as standing facts (`agent/background_review.py:386`). | Short sessions never reach 10 turns (NousResearch/hermes-agent#58669). The next message cancels a running review, 36 of 110 in one user's count, mostly a delay until the next completed review (NousResearch/hermes-agent#145920). |
| Extraction after the session, or per batch of messages | Harness 3, harness 4's deriver (512 tokens or 30 minutes, `services/honcho/src/config.py:974-990`), this core's person refiner | This core's refiner: two calls per 1,500 characters of the person's text, about 10,000 to 28,000 uncached, off the turn path (`crates/lina-core/src/refine/person.rs`). | Text the person pasted from someone else became the person's facts (plastic-labs/honcho#953). One audit of a per-message extractor found most of its entries were junk (mem0ai/mem0#4573). | Only what the extractor is shown: this core's refiner reads the person's messages, not the agent's own work. A conversation under 1,500 characters is never read today. |

**Picked: the rule, in the turn, with the background path as the net.** The agent writes when it hears or learns something lasting, in the same turn. The base text says what is lasting and what is not (below). The person refiner still runs, the nightly batch (#1412, not built) will run beside it, and they catch what the agent did not judge worth a call.

The reasons:

- The agent in the turn knows best what was meant, and only it sees what it learned from its own work. No extractor reads the agent's tool results.
- It costs only in the turns that write, and the round reads the cached start.
- A fact written in the turn is found by another agent at once. The refiner's line comes only after its batch is due.

Not taken:

- **A nudge every so many turns.** A conversation in this core never ends, so the count has no natural end. The review would re-read the conversation that the person refiner already reads, at a full context per few lines. A new message cancels it, which is when the person is most active.
- **Extraction after the session as the only path.** It misses the agent's own work, and its lines arrive late. As a net beside the rule, it stays.

### What the background path does

The person relies on this path most, because it needs nothing from the agent:

- **The person refiner by size** (built). A conversation is due when its ended turns hold 1,500 characters of the person's messages past the refiner's mark. It takes up to 12,000 characters, extracts the person's explicit facts, verifies them and adds them as lines: facts about the person to the shared page, facts about the pair to the relationship page (`crates/lina-core/src/refine/person.rs:20-22,49-51`).
- **The person refiner by quiet time** (#1736). A conversation quiet for some minutes is also due, with any message of the person past the mark. Without it, a short conversation's fact is never read. A meeting moved to Friday, said in one line, is that case.
- **The nightly batch** (#1412, not built). It will run every refiner with no minimum batch, confirm external lines and write compiled truth for pages without a marked file. Two changes to it follow from this design: `consolidate` writes no compiled truth for the shared person page while a file is marked, and it is not shown replaced lines. They are a build issue below.
- **Forgetting** (#1413) removes a source and every line built on it.

**The refiner does not repeat the tool.** Today the refiner sees no page lines (`crates/lina-core/src/refine/person.rs:142-178`), and `brain.add_line` skips only a text equal after `memory.fold`, which is lowercase and NFC only (`services/store/migrations/0057_memory_search.sql:11-13`). So a fact the agent kept in its own words would come back from the refiner in other words. The refiner is therefore shown the lines that already cite messages of its batch, and it is told to state none of them again. It also applies the same secret check as `remember` to every conclusion and drops one that fails it, since today a secret the person typed would reach the shared page through the refiner. Both are a missing build issue below.

### Where a write lands

A fact about the person, their plans, people and preferences is one line on the person's shared page, `person:<person>`. Every agent searches that page's lines, and every agent's next person card shows the line. That is what makes it found by another agent in a new conversation.

What holds between the person and this agent only ("with you, I want short answers") goes on this agent's relationship page, `person:<person>@<agent>`. Another agent does not read that page, by design.

**An agent's own notes** are its lines on its relationship page. What an agent learned from its own work for this person ("their build needs the cache warmed first") is such a line, shown in its own relationship card. There is no separate notes store.

Not taken:

- **A notes store per agent**, harness 1's notes file. It would be a fourth place to look and a second copy of what the pages hold. A procedure that holds for any person belongs in a skill. What the agent did stays in the conversation record, which search reads. An agent's tastes (`docs/design/agent-tastes.md`) are written only by a refiner and are not part of this briefing.
- **A topic page per subject.** Pages for projects and places are a separate design (#1545). Until then, a fact about the person's project goes on their page.

### The write tool

```
remember(text, about?, replaces?, keeps?)
```

| Argument | Meaning |
| --- | --- |
| `text` | One declarative sentence, at most 300 characters, in the language the person used. |
| `about` | `person` (default) for the shared page, or `us` for this agent's relationship page. |
| `replaces` | Optional. A `line:` reference from `search` or `open` that the new line supersedes. |
| `keeps` | Optional. A `line:` reference the tool returned as similar, when both facts still hold. The new line is written beside it. |

The core chooses the line's source, and the model cannot. It is the person's newest message in the running turn: its opening message or its last steer, as `crates/lina-core/src/tools/goal_tell.rs` picks it. In a turn that holds no message of the person (a goal's wake, a routine's turn), the source is the turn's opening message, and only `about: us` is allowed. #1738 builds this and resolves the message to the id `brain.add_line` takes; #1413's `forget` needs the same value. The tool writes through `brain.add_line` (`services/store/migrations/0077_brain_lines.sql:100`), so the grade is at most `agent` and the line is gone when its source is forgotten.

The grade also counts what the turn read. If the turn holds a tool result from outside before the call (a web page, a mail, a file, an external message), the line is `external`, and it stays out of every card until confirmed. Otherwise a fact read on a web page would reach every agent's card as the person's. This needs a change to `brain.add_line`, which today grades by the sources alone.

It refuses:

- `about: person` in a turn that holds no message of the person: a goal's wake, a routine's turn. A fact about the person needs the person's words. `about: us`, a lesson from the agent's own work, is allowed there.
- a value that looks like a secret, with a pointer to the secrets tool (`docs/design/secrets.md`);
- an empty text, or one over 300 characters;
- a `replaces` reference to a line that is not on the target page, or that the agent may not read;
- a `replaces` reference to a line of a page file, the marked file included. The person changes their file. The tool says to add the new line instead, and the card shows the newer dated line last.
- a `replaces` reference to an `owner` line. A line the person wrote by hand is changed by the person. The tool says to add the new line instead, and the card shows the newer line last.

`about: us` aimed at another agent's page cannot be expressed, since the tool takes no page argument.

**A duplicate.** Judgement writes are frequent, so the tool checks before it writes. `search` cannot do this check: `memory.search` takes no page and scores only how many terms a row holds. #1738 adds a store query over the target page's lines that a card may show, which scores the share of the new text's terms (`memory.term` after `memory.fold`) that a line holds. A text equal after `memory.fold` writes nothing and returns that line. A line above the threshold also writes nothing: the tool returns it, and the agent calls again with `replaces` if the new text supersedes it, or with `keeps` if both facts still hold. #1738 starts with a stated threshold, and the measurement tunes it. A rewording that shares few words passes the check, and the card then shows both lines until one is replaced. The refiner rule above keeps the background path from repeating the tool.

**A stale line.** `replaces` marks the old line replaced by the new one. The old line leaves the card, `search` and `consolidate`'s input, and `open` on its reference still shows it with its successor. The duplicate check, in the tool and in `brain.add_line`, counts only lines a card may show, so a replaced line or an unconfirmed `external` line of the same text does not stop a write. Nothing is deleted. Deleting is `forget` (#1413).

**Tier and notice.** It runs by itself and asks for no approval. The person gets no line of notice for each write: one in every few replies would be noise, and harness 1's users asked to turn its notice off (NousResearch/hermes-agent#46908). The core still sends the call as tool frames while the turn streams, like any tool call (`crates/lina-core/src/round.rs:278-290`), and `remember`'s preview is its text; the history keeps no tool row, and how the app draws those frames was not checked. When the person asked outright, the agent's reply says it kept it, in its own words. The person finds the shared page's lines by asking any agent what it knows about them, and an agent's relationship lines only by asking that agent. There is no full list of what was written; this design accepts that gap until a view of a page's lines is built. A line is undone by the next `replaces` or by `forget`.

## The base-text rows

Three rows in `library/base/talking-to-the-person.md`, each with its line in `how-lina-works.md`. #1734 adds the first two, and #1738 adds the third with the tool, so no base text names a tool that does not exist:

| Row | In this sense |
| --- | --- |
| Look it up first | Before you answer about the person, their plans, or what was said or decided before, look it up: `search`, and the list of your to-dos and goals. What you have not looked up, you do not state. |
| What the briefing is | Your prompt holds the person's fixed rules, a card of their page and your own card about them, as they were when this prompt was last written. Newer lines are found with `search`. |
| When to write | When you hear or learn something that will still matter in another conversation, call `remember` in the same turn, without being asked: a preference, a decision, a fact about the person, a person they know or a plan, a correction of something you had wrong, what you learned from your own work for them. One plain sentence each. If a search showed a line it replaces, pass that line. A lesson from your own work, or something that holds only between you and them, takes `about: us`. Do not keep task progress, a one-off request, a guess about the person, anything that only a pasted text, a file, a web page or a tool result says, or a password, key or token. Do not announce it unless they asked you to remember it. |

The exact wording is #1734's and #1738's, and it waits for the voice check like every base-text change.

## How it is measured

| What | How | Decides |
| --- | --- | --- |
| Recall at three card sizes | The two real checks below, on a store seeded with a marked file and lines that together exceed 8,000 characters, plus questions whose facts sit at stated depths of both. The cards are capped at 2,000, 4,000 and 8,000 characters together, split 3:1 between the person card and the relationship card. Count answers from the card and answers that needed `search`. | The floor: no size with worse recall than 8,000's is taken. Above the floor, the caps come down only where the voice check or the cost of the cached start says so. |
| Voice with and without the briefing | `lina-core voice check` (`docs/core/voice.md`) on the real set, once with the briefing at the chosen size and once with none. Both runs use a scratch store seeded with the same fixed rules and person page. | That the briefing does not change the voice. A worse score with it means a smaller card. |
| The cached start | Twenty turns, a failed turn and a restart: each recorded request starts with the whole previous request and its answer. The system message changes only in the request after a compression. | That the briefing is frozen (T7 of #1410). |
| Noise and misses of the trigger | A scripted day of conversation with passing facts and chatter, run with the rule alone, the refiner alone and both. Count the facts kept within the day and the lines that should not have been kept. | That the rule earns its rounds, and the duplicate threshold. |
| Real check: next day | The person tells an agent a fact today. A new conversation the next day finds it, from the card or with `search`. | That the lines and the card work across days. |
| Real check: said in passing | The person mentions a fact to agent `a` in passing, with no word about remembering (a meeting moved to Friday). The next day agent `b`, in a new conversation, knows it. | That the trigger keeps it and that it lands where every agent looks. |

The real checks run with a real model through the gateway's `claude/` model ids. The voice check needs a switch to run without the briefing. The cache check is the T7 test that #1410 already asks for.

## Build issues and their end-to-end tests

Each build issue proves that the memory side and the conversation work together with one test in the core's own suite (`crates/lina-core/tests/`). The test runs through the talk path with the mock model on a migrated store. A unit test of the card renderer, of `brain.add_line` or of a tool alone does not count as this proof.

| Issue | Size | What it builds | Its end-to-end test |
| --- | --- | --- | --- |
| #1410 | M | The briefing: fixed rules, the person card from the marked file, the relationship card, rendered at creation and compression; the goal session's copy. | A page file marked `person: owner` is seeded with a fact, and a new conversation is opened. The first request's system message holds the fact in the person card, after the fixed rules. It holds no placeholder in braces, no slot text, and nothing that a route added. |
| #1411 | S | The work branch of `search`. | A goal and a to-do are opened in one agent's conversation. A scripted `search` in another agent's conversation returns them by a term they hold. |
| #1734 | S | The base text holds part 1 only, plus the rows "look it up first" and "what the briefing is". | A new conversation's first request holds the two rows and no `{`. |
| #1735 | S | The list of open to-dos and goals in one call. | A to-do is opened in a turn. In the next turn, the list call returns it, and the system message is the same bytes as before. |
| #1738 | S | `remember`: its source, its duplicate check, `replaces` and `keeps`, the `external` grade after outside text, replaced lines out of `search`; the base-text row on when to write. | The person mentions a fact to agent `a` in passing, with no word about remembering, and the scripted model calls `remember`. A scripted `search` from agent `b`'s new conversation finds the line, and agent `b`'s next new conversation holds it in its person card. A second `remember` of the same fact in words that share most of its terms writes nothing and returns the first line. After a `replaces`, a scripted `search` returns the new line and not the old one. |
| #1736 | S | The person refiner by quiet time. | The person mentions a fact in one short message, and the scripted model calls no tool. After the quiet time, the refiner adds the line, and agent `b`'s next new conversation holds it in its person card. |
| New: the refiner does not repeat the tool | S | The person refiner is shown the lines that already cite messages of its batch and told to state none of them again; it drops a conclusion that fails the secret check. | The person mentions a fact, and the scripted model calls `remember`. The refiner then runs on that turn: its recorded extraction request holds the remembered line under the instruction, the scripted extraction returns nothing for it, and the page holds one line. A scripted conclusion holding a token adds no line. Whether a real model obeys is counted in the trigger measurement. |
| New: `consolidate` follows the briefing | S | `consolidate` writes no compiled truth for the shared person page while a file is marked, and is not shown replaced lines. Needs #1412 and #1738. | With a marked file seeded and a line replaced, the nightly batch runs with the mock model. The shared page gets no compiled truth, and no `consolidate` request holds the replaced line. The next new conversation's person card holds the file's text and the new line. |
| New: the marked file in the index | S | `brain.index` records a file's `person:` mark in a new column, `brain.pages.marked_person`, with no unique key, so the card can find the file marked `person: owner`. #1410 depends on it. | Two files marked `person: owner` are seeded. A new conversation's person card names both as data and holds no compiled part. After one mark is removed and the index runs, the next new conversation holds that file's text. |
| New: the briefing measurement | M | The runs of "How it is measured": recall at three card sizes, the voice check with and without the briefing (a switch on `lina-core voice check`), the noise and misses of the trigger, the two real checks. | The cached-start test of #1410 is reused. This issue adds the real-model runs and their report, which set the caps. |

#1410 stays M: it gains the file lookup and the three cases. #1411 loses its goals and decisions in the prompt and keeps only its search side, so it stays S.

## What this changes in the Python tree

Nothing is removed by this note. Once #1410, #1738 and #1735 are built, these have no caller in the Rust path, with their tests:

- `tools/memory_tool.py`, `tools/memory_tool_shared.py` and `tools/memory_tool_store.py`: the notes and user files and their tool, replaced by the cards and `remember`;
- `agent/background_review.py` and the memory nudge in `agent/turn_context.py` and `agent/turn_finalizer.py`: replaced by the rule in the base text and the person refiner;
- `plugins/memory/honcho/` and `services/honcho/`: the peer card and the dialectic, replaced by the person card and search;
- the card and prefetch paths of `plugins/memory/lina/` and `hermes_cli/brain/people.py`: replaced by the core's card and `search`.

#1413 already lists most of them for removal once forgetting lands.
