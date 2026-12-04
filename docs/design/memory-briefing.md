# The briefing an agent carries, what it looks up, and how it writes

Design note for lina#1737, part of the Rust core (#422, stage 4 #1315). It settles three things for the core:

- what every agent carries in its prompt about the person;
- what the agent looks up with a tool instead;
- how the agent writes what the person asks it to remember.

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
| "Remember this" | A line on the person's shared page, which every agent searches and every agent's card shows. The `about: us` form writes the agent's relationship page. |
| An agent's own notes | None. Procedures go to skills, facts about the person go to pages, and what happened stays in the conversation record. |
| Write tool | `remember`: one sentence, sourced to the person's message of the running turn. It runs by itself with one line of notice. |
| Unasked writes | None from a turn. The person refiner and the nightly batch still extract, compile and merge off the turn path. |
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
- **Always-loaded size.** Two files: the person's profile and the agent's operating rules. The only bound is "small enough to load", with no number.
- **Rendering.** At session start. Re-rendering inside a session is not stated.
- **Read side.** Search over pages and observations. References point at files and read-only getters, not at search expressions.
- **What goes wrong** (my reading). With no number, the briefing grows unnoticed. It is derived from the pages but refreshed only when judged important, so it drifts from them. Append-only observations have no stated retention.

### Harness 4: peer cards and questions to a memory service

Honcho. Read in its public documentation (https://honcho.dev/docs/v3/documentation/features/advanced/peer-card, https://honcho.dev/docs/v3/documentation/features/chat) and in this repository's copy (`plugins/memory/honcho/`, `services/honcho/`).

- **Write tool.** `honcho_profile(card)` replaces the whole card. `honcho_conclude` adds or deletes one conclusion (`plugins/memory/honcho/tool_schemas.py:15-32`, `:113-140`). The server's card writer takes at most 40 entries of at most 200 characters, each with a kind prefix, and truncates past 40 (`services/honcho/src/utils/agent_tools.py:1469-1580`). The public card route skips those checks (`services/honcho/src/routers/peers.py:629-661`).
- **Duplicates and stale lines.** Conclusions are deduplicated exactly and by embedding distance (`services/honcho/src/crud/document.py:1627-1643`). A background "dream" is told to delete outdated observations and rewrite the card.
- **When the agent writes.** A prompt rule says to save facts about the user with `honcho_conclude`. Every turn is also sent to the service, where a deriver extracts atomic facts and a dream later rewrites the card.
- **Always-loaded size.** The card is 40 × 200 characters at most. The context block per turn is uncapped by default (`plugins/memory/honcho/client.py:317`).
- **Rendering.** Standalone, the context and a dialectic answer are fetched every turn and kept out of the system prompt. In this fork the card sits in the frozen system prompt instead (`plugins/memory/lina/__init__.py:52`), and a brain-page card replaces it when one exists (`plugins/memory/lina/__init__.py:383-395`).
- **Read side.** `honcho_search` over raw messages and `honcho_reasoning`, the dialectic: a second model answers a question about the peer with reasoning. The first turn waits up to 3 s plus 2 s for it, and the HTTP timeout is 30 s.
- **What goes wrong.** A tool-written card can pass 40 entries or lack prefixes, and a later dream drops those entries silently (`services/honcho/src/dreamer/specialists.py:231`). Text the user pastes from someone else is derived as the user's fact (plastic-labs/honcho#953). A tight context budget cuts the dialectic answer first (plastic-labs/honcho#1572). A client timeout does not stop the server's call.

### What the four have in common

All four carry a small frozen part and keep the rest behind a tool. The parts that fail are the same across them:

- A cap with no number grows. A cap enforced by truncation drops the newest line, which is often the correction.
- A write addressed by substring or by whole-card replacement loses entries.
- A writer that reads the whole conversation again costs a full context per few lines.
- Text from someone else becomes the person's fact unless its origin is kept.

What works is the same too. The frozen part is rendered at session start and compression only. Every write is one small sourced statement. A slower pass merges and drops later.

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

The lines follow the compiled part. They are the lines the refiners and `remember` add to the person's shared page, `person:<person>`. A card shows lines of grade `owner` or `agent`, and `external` lines only once confirmed. A line replaced by `remember` is not shown.

Three cases are decided:

| Case | The person card |
| --- | --- |
| No file is marked | The lines alone, up to the cap. |
| Two or more files are marked | No compiled part, refused as data. The card says that the files named are both marked, with their `page:` references, and shows the lines alone. The agent can tell the person. The core picks neither, since either pick could be the stale one. |
| A line the file already says | Not shown. A line is skipped when its text, after `memory.fold`, is contained in the folded compiled part. A line the person has since copied into the file leaves the card at the next render, and the file says it once. |

A compiled part longer than the card's cap is cut at a line boundary and ends with the file's `page:` reference, so the agent can open the rest. The relationship card has no file. Its compiled part is the compiled truth of `person:<person>@<agent>` that `consolidate` writes (#1412), then that page's lines.

This is the Python `card` (`hermes_cli/brain/people.py:113-127`) with four changes:

- It finds the file by `person: owner`, where the Python card finds it by `person_id` (`hermes_cli/brain/people.py:72`).
- Two marked files are reported as data, where the Python card silently uses none.
- Unconfirmed external text stays out of the card altogether, where the Python card quotes it in a data block.
- Replaced lines and lines the file already says are skipped.

Today `brain.index` stores a file page without its `person` (`services/store/migrations/0077_brain_lines.sql:170`), so the core cannot find the marked file yet. That gap is a build issue below.

**The person card is the successor of the peer card.** They are one thing, not two. The peer card held up to 40 prefixed facts written by a memory service. The person card is the person's page as the core compiled it, with its newest lines. Nothing else in the briefing repeats it: there is no peer card, no user representation and no "user file" beside it.

### Caps

| Part | Cap in characters | Reason |
| --- | --- | --- |
| Fixed rules | 4,000 | The cap of `docs/design/standing-rules.md` §5. Over it, the rules are never cut silently, and that design says what happens. |
| Person card | 6,000 | The same as `consolidate`'s cap on compiled truth (#1412), so a page file of that length fits whole. A file that long leaves no room for lines, and the person who wrote that much has already folded the lines in. |
| Relationship card | 2,000 | What is particular to this agent and the person is short. Room it leaves free does not go to the person card, so neither card's size depends on the other's. |

The two cards start at 8,000 characters together, as the issue asks. That is generous on purpose: the harnesses above chose 1,375 to 6,075 characters with no measurement, and a card cut too short loses the newest correction. The caps come down only where the measurement below says so.

A card under its cap is not padded, so the cost below is the most a briefing costs.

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

"No pause" is one write and 19 reads. "5 pauses" is five writes and 15 reads, for a person who comes back after the cache expired four times. At the largest size, the briefing adds about 290 token equivalents to each cached turn. The fixed rules at their cap add up to another 1,455 tokens on the same terms.

The cost per turn is small at every size, so the cap is set by the voice check and by recall, not by cost. The cost is the deciding factor only when the pauses dominate, and #1727 addresses that case for the whole prompt.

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

### Where "remember this" lands

On the person's shared page, `person:<person>`, as one line. Every agent searches that page's lines, and every agent's next person card shows the line. That is what makes it found by another agent in a new conversation.

The person can also say that something holds between them and this agent only ("with you, I want short answers"). The line then goes on this agent's relationship page, `person:<person>@<agent>`. Another agent does not read that page, by design.

Not taken:

- **A topic page per subject.** Pages for projects and places are a separate design (#1545). Until then, a fact about the person's project is still a fact the person asked to keep, and it goes on their page.
- **An agent's own notes**, the notes store of harness 1. The agent's procedures belong in skills and its facts about the person on pages. What it did stays in the conversation record, which search reads. A separate notes store would be a fourth place to look and a second copy of the same facts. An agent's tastes (`docs/design/agent-tastes.md`) are written only by a refiner and are not part of this briefing.

### The write tool

```
remember(text, about?, replaces?)
```

| Argument | Meaning |
| --- | --- |
| `text` | One declarative sentence, at most 300 characters. |
| `about` | `person` (default) for the shared page, or `us` for this agent's relationship page. |
| `replaces` | Optional. A `line:` reference from `search` or `open` that the new line supersedes. |

The core passes the uid of the person's message of the running turn as the line's source, and the model cannot choose it, as `forget` does in #1413. The tool writes through `brain.add_line` (`services/store/migrations/0077_brain_lines.sql:100`), so the line's grade is `agent` and its source is the person's own words.

It refuses:

- a turn the person did not start: a goal's turn, a routine's turn or a refiner. There is no person's message to cite.
- a value that looks like a secret, with a pointer to the secrets tool (`docs/design/secrets.md`);
- an empty text, or one over 300 characters;
- `about: us` aimed at another agent's page. The tool takes no page argument, so the case cannot be expressed.
- a `replaces` reference to a line that is not on the target page, or that the agent may not read;
- a `replaces` reference to an `owner` line. A line the person wrote by hand is changed in the page itself. The tool says to add the new line instead, and `consolidate` keeps the newer one.

**A duplicate.** A text equal to an existing line of the page after `memory.fold` writes nothing, and the tool returns that line's reference. `brain.add_line` already skips such a text. A near-duplicate is avoided by the base-text row below, which says to search first and pass `replaces`. What still gets through is merged by the nightly `consolidate` (#1412).

**A stale line.** `replaces` marks the old line replaced by the new one. The old line leaves both the card and `consolidate`'s input, and `open` still shows it with its successor. Nothing is deleted. Deleting is `forget` (#1413).

**Tier.** It runs by itself, with one line of notice to the person: "Remembered: <text>". It asks for no approval. It writes only what the person asked for in this turn, cites their message, and is undone by the next `remember` or by `forget`.

### Writes nobody asked for

An agent writes nothing to memory that the person did not ask it to keep. There is no nudge every so many turns and no review after the conversation. Harness 1's review costs a full context read per few lines. Harness 3's extraction and harness 4's deriver are the same idea run as a service.

The core already has that idea, off the turn path:

- The **person refiner** extracts facts from the person's own text once 1,500 characters have gathered. It verifies them and adds them as lines: facts about the person to the shared page, facts about the pair to the relationship page (`docs/core/refine.md`, `crates/lina-core/src/refine/person.rs:51`).
- The **nightly batch** confirms external lines and writes compiled truth (#1412).
- **Forgetting** removes a source and everything built on it (#1413).

So a fact the person mentions in passing still reaches their page, later and verified. `remember` is the fast path for what they say outright.

## The base-text rows

Three rows in `library/base/talking-to-the-person.md`, each with its line in `how-lina-works.md` (#1734):

| Row | In this sense |
| --- | --- |
| Look it up first | Before you answer about the person, their plans, or what was said or decided before, look it up: `search`, and the list of your to-dos and goals. What you have not looked up, you do not state. |
| What the briefing is | Your prompt holds the person's fixed rules and a card of their page, as they were when this conversation started. Newer lines are found with `search`. |
| When to write | When the person asks you to remember something, call `remember` once with one plain sentence. If a search showed a line it replaces, pass that line. Keep nothing else: the refiners take the rest from the conversation. |

The exact wording is #1734's, and it waits for the voice check like every base-text change.

## How it is measured

| What | How | Decides |
| --- | --- | --- |
| Recall at three card sizes | The two real checks below, with the cards capped at 2,000, 4,000 and 8,000 characters together. | The caps. The smallest size whose recall is no worse than 8,000's wins. |
| Voice with and without the briefing | `lina-core voice check` (`docs/core/voice.md`) on the real set, once with the briefing at the chosen size and once with none. | That the briefing does not change the voice. A worse score with it means a smaller card. |
| The cached start | Twenty turns, a failed turn and a restart: each recorded request starts with the whole previous request and its answer. The system message changes only in the request after a compression. | That the briefing is frozen (T7 of #1410). |
| Real check: next day | The person tells an agent a fact today. A new conversation the next day finds it, from the card or with `search`. | That `remember` and the card work across days. |
| Real check: another agent | The person tells agent `a` to remember a fact. Agent `b` finds it. | That "remember this" lands where every agent looks. |

The real checks run with a real model through the gateway's `claude/` model ids. The voice check needs a switch to run without the briefing. The cache check is the T7 test that #1410 already asks for.

## Build issues and their end-to-end tests

Each build issue proves that the memory side and the conversation work together with one test in the core's own suite (`crates/lina-core/tests/`). The test runs through the talk path with the mock model on a migrated store. A unit test of the card renderer, of `brain.add_line` or of a tool alone does not count as this proof.

| Issue | Size | What it builds | Its end-to-end test |
| --- | --- | --- | --- |
| #1410 | M | The briefing: fixed rules, the person card from the marked file, the relationship card, rendered at creation and compression; the goal session's copy. | A page file marked `person: owner` is seeded with a fact, and a new conversation is opened. The first request's system message holds the fact in the person card, after the fixed rules. It holds no placeholder in braces, no slot text, and nothing that a route added. |
| #1411 | S | The work branch of `search`. | A goal and a to-do are opened in one agent's conversation. A scripted `search` in another agent's conversation returns them by a term they hold. |
| #1734 | S | The base text holds part 1 only, plus the three rows. | A new conversation's first request holds the three rows and no `{`. |
| #1735 | S | The list of open to-dos and goals in one call. | A to-do is opened in a turn. In the next turn, the list call returns it, and the system message is the same bytes as before. |
| #1738 | S | `remember` and the `replaces` mark. | The person says to remember a fact to agent `a`, and the scripted model calls `remember`. A scripted `search` from agent `b`'s new conversation finds the line. Agent `b`'s next new conversation holds the fact in its person card. |
| New: the marked file in the index | S | `brain.index` records `person` from a file's front matter, so the card can find the file marked `person: owner`. | Two files marked `person: owner` are seeded. A new conversation's person card names both as data and holds no compiled part. After one mark is removed and the index runs, the next new conversation holds that file's text. |
| New: the briefing measurement | M | The runs of "How it is measured": recall at three card sizes, the voice check with and without the briefing (a switch on `lina-core voice check`), the two real checks. | The cached-start test of #1410 is reused. This issue adds the real-model runs and their report, which set the caps. |

#1410 stays M: it gains the file lookup and the three cases. #1411 loses its goals and decisions in the prompt and keeps only its search side, so it stays S.

## What this changes in the Python tree

Nothing is removed by this note. Once #1410, #1738 and #1735 are built, these have no caller in the Rust path, with their tests:

- `tools/memory_tool.py`, `tools/memory_tool_shared.py` and `tools/memory_tool_store.py`: the notes and user files and their tool, replaced by the cards and `remember`;
- `agent/background_review.py` and the memory nudge in `agent/turn_context.py` and `agent/turn_finalizer.py`: replaced by the refiners;
- `plugins/memory/honcho/` and `services/honcho/`: the peer card and the dialectic, replaced by the person card and search;
- the card and prefetch paths of `plugins/memory/lina/` and `hermes_cli/brain/people.py`: replaced by the core's card and `search`.

#1413 already lists most of them for removal once forgetting lands.
