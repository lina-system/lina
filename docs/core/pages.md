# Memory, Brain, briefing, and refiners

> Architecture: [Cognition engine (Moirai)](../ARCHITECTURE.md#cognition-engine-moirai)

The `memory` domain reads the owner's conversations through [`talk::records`](talk.md#turn-lifecycle-steering-compaction-and-crash-recovery) and maintains two layers ([ARCHITECTURE.md](../ARCHITECTURE.md#cognition-engine-moirai)):
- **Refined records:** agent-private memories, source links and a summary tree for each conversation. `talk` decides when to compact and places summaries from that same tree in context.
- **Brain layer:** shared knowledge and compiled truths (`memory.pages`, `memory.lines`, `memory.line_sources`, `memory.aliases`) synced between the `brain` Forge Git repository (`*.md`) and database indexes, plus pages about people and agents that live only in the database.

## Scopes, RLS, and trust grades

- **Agent scope (`agent_id`).** `Store::scoped` sets transaction-local `lina.agent_id` (`set_config('lina.agent_id', ..., true)`). Each agent reads shared `*` rows plus its own private `<agent>` rows. `lina_app` mutates pages and lines only through `SECURITY DEFINER` routines (`memory.page_for` (also called by `memory.page_of`), `memory.add_line`, `memory.use_line`, `memory.add_channel_line`, `memory.remember_line`, `memory.end_line`, `memory.contest_lines`, `memory.index`, `memory.confirm_line`, `memory.set_compiled`, `memory.confirm_repeated`).
- **Person/group isolation (`holder`).** Every `memory` table with `agent_id`, plus `talk.conversations` and `talk.messages`, carries `holder` (`owner`, `roster:<n>`, or `group:<n>`) backed by `memory.groups` and `memory.group_members` (owner-only). Restrictive RLS (`public.lina_apply_holder_rls`) lets `lina_app` read `public.lina_current_holders()` (the active person from `lina.holder` plus their groups) and write only `public.lina_current_person()`, never another person or a group; page and line writers take no `holder` parameter. `goals.goals`, `goals.todos`, `goals.decisions`, Brain Forge indexing, standing rules, and channels are restricted to owner conversations. An unnamed transaction falls back to `'owner'` while `lina.holder_default_owner` defaults to `'on'`; flipping that default to `'off'` closes unnamed access ([#144](https://github.com/lina-system/lina/issues/144)). When a `holder`-isolated memory is explicitly promoted to the owner, the default target is shared owner scope (`holder='owner'`, `agent_id='*'`).
- **Trust grades and lineage.** Lines carry trust grades `owner` > `agent` > `external`. `external` facts stay out of briefings until corroborated across independent sources or confirmed by the owner. Protected lines (`owner` grade or `in_file` from Forge markdown) cannot be overwritten by unilateral agent inference. Conflicting lines stay preserved as `contested` (`state`: `current | contested | replaced | ended`), audited in `memory.line_events`. Deleting a source message, channel message, or span cascades to remove dependent lines.
- **Brain Forge index (`core/src/memory/pages.rs`).** At startup and every 10 seconds, the core checks the optional `brain` repository on `--forge`. It indexes owner pages and writes pending shared refinements even when the Git head has stayed the same.

## Shared refinements and protected text

The owner controls the entire source file, including its front matter, prose, and timeline. `memory.index` treats untagged timeline bullets as `owner` facts. The core keeps the IDs and sources of unchanged lines. Agents never edit these files or export `owner` lines, private pages, or the messages behind a fact.

The core records new shared refinements in `Refinements/<page_id>.md`. The file holds current facts with their dates, grades, and `line:` references. An external fact needs confirmation from a conversation or a channel before it can appear. The database keeps the source links. If an owner file is marked for a person, it controls that person's summary. The core omits the generated summary on write and skips it on restore.

Each goal area has one shared `concept` page at `areas/area-<hash>.md`, where `<hash>` is the lowercase SHA-256 of the exact area name in UTF-8 and the frontmatter `title` is the NFC-normalized area name. When the person corrects an area's intent, `area_page` (offered in app and goal conversations) copies the person's own message verbatim from `talk.messages` as an `owner`-grade timeline bullet citing `msg:<uid>`, commits it through the Forge, indexes it into `memory.pages` / `memory.lines` / `memory.line_sources`, and records a `memory.corrections` row with `about = 'work'` and `detail` holding `area`, `goal`, and `path`. The tool accepts no sentence from the agent, refuses turns with no message from the person (or goals with no area, or secrets), leaves existing owner prose and frontmatter untouched, and opens no to-do. The person's edits and restores through the Desk stay allowed.

Upgrading alone publishes no existing rows. The core checks the file version before each write. A concurrent owner edit wins. If the owner edits the generated file, automatic writes to it stop until the owner restores a recorded version.

Revert the change in the `brain` repository to restore the previous version. On the next pass the core checks the file digest against `memory.refinement_versions` and reconciles the original lines in the same transaction as `memory.index`. Search stops returning a reverted addition. Reverting the first addition removes the generated file. The index cannot recreate a line whose source is gone. `memory.refine_marks` records the indexed commit so another pass leaves the restored state in place.

## Source dates

`memory.sources.read_at` records when the agent read the source. `published_on` is the calendar date in the document's own time zone. `period_start` and `period_end` are the inclusive dates of the data it covers. For example, a filing published in April can cover January through March and be read in June.

The core reads explicit ISO dates from the masked text it keeps. It recognizes publication and filing headers, `article:published_time` and `datePublished` meta tags, and labeled period ranges in text and tables. An absent, invalid or conflicting date stays `NULL`. A period needs both dates in order. The publication date and period can each be unknown. Neither defaults to `read_at`. Migration `0230` leaves these fields empty for earlier sources. Digest-only references also have no document dates.

A figure check in `talk.figure_checks` keeps the three times of each source it rests on in `source_times`, and each input of a calculation keeps them in its `sources`. A research report lists every source with its publication date, covered period and read day, with `unknown` for a date the document does not state. The [research kit's check](nodes.md#placement-skills-and-secrets) refuses a report without that row.

Read these fields under the same agent scope as the source. For a passage, join `memory.spans` to `memory.sources` on `source_id` and check the passage with `memory.read_span` before citing it.

## What `remember` accepts

The tool checks the size, secret mask, arguments and source message first. It reports the first matching reason before it writes a line.

1. Refuse a command to a future agent (`instruction`).
2. Hold an unresolved date (`relative_time`). Give the event an absolute date and try again.
3. Hold an existing current or contested line on the same page (`duplicate`). The `kept` reference names the original. The attempt adds no source or event.
4. Hold a calculated result (`derived`).
5. Apply the store's existing checks for similar lines, replacements and protected lines.

Setting `about` to another served agent's exact ID writes the line to `agent:<id>` in the same turn, using the same source, duplicate, `similar`, `replaces`, and `keeps` rules; naming the calling agent or an unserved ID is refused with the served agent IDs.

The local checks recognize common English and Korean command and date forms. They catch arithmetic equations and a new total that sums the whole numbers in the source message. They cannot establish the meaning of every paraphrase or trace calculations across earlier messages.

## Forgetting the past and excluding the future

Two requests that sound alike have different effects, and the core decides which one the person's current message makes. An agent's proposal never widens it.

| The person says | Tool | Effect |
| --- | --- | --- |
| "Forget line:12", "Forget blue orchids", "line:12 잊어줘", "방금 말한 거 기억하지 마" | `forget` | Withdraws that record at once. A new statement from an independent message may be learned; a replay of the forgotten one may not. |
| "Use it for directions but don't keep it", "앞으로 스튜디오 방 번호는 기억하지 마" | `exclude` | Keeps nothing of that kind of detail from now on. Older records stay. |
| "Do not remember blue orchids", "파란 난초 기억하지 마" | neither | Erases nothing. The agent asks which one is meant. |

Negation ("잊지 마"), quoted or reported speech, and questions request nothing. In English a target needs no ID when its words match exactly one line; two matches ask. In Korean a description always asks, because the same words can tell what someone else does.

**What an exclusion stores.** `memory.exclusions` holds the scope alone, such as "studio room number", for every agent of that person until `release`. The core refuses a scope that holds a digit or words the message uses only for the value; a value may repeat a word of its kind, as in "My bank is Deutsche Bank". While a turn is open, `talk.withheld` holds what the message states of the scope, and the turn may use it. When the turn ends, by completing, failing, stopping or crash recovery, the same transaction erases it from the turn's records, drops the turn's session lines and detached jobs, and deletes the withheld rows. Summaries, extraction and vectors read only ended turns or the erased text.

**What is erased, and how far.** The further a record is from the person's sentence, the surer the core must be that a word is the value.

| Level | Where | What goes |
| --- | --- | --- |
| Sentence | The person's message and text copied from it: the request ledger, a to-do, a goal, an idea, a note | The whole sentence that names every word of the scope. `[not kept: studio room number]` takes its place. |
| Turn | The turn's other messages, tool calls, results and checks | Values the agent named, numbers and codes of at least four letters or digits, dates and times, the items of a list that tells the value, capitalized words after "is", ":", "=", "changed to" or the scope and a comma, a Korean phrase that an ending such as 이야 closes, and Korean lines after ":". `[not kept]` takes their place, also in the keys of a JSON result, except a key of small letters and `_` alone, which may be the name of a field. The fields the core reads back as ids and numbers (`id`, `uid`, `ref`, `reply_to`, `retry_of`, `edit_version`, `approval_answer_id`, `repeated_sources`, `background_ids`) stay as they are. |
| Wide | Pages read in the turn (deleted whole), the agent's notices, long-result files and engine session files (deleted) | Every value the agent named, also a short one, an ordinary word, a date or a time ("312", "iron", "10:30"), and numbers and codes of at least four letters or digits. A year, date or time that stands alone and was not named is none of these; joined to a letter it is part of a code, KX-2031, and the whole code counts. A call that would write a record, a file or a command with one of these is refused. Read-only lookups may carry it. |

Long-result and session files that hold a wide value are removed when the turn ends, before its rows are cleaned: those the core saves, and those the engine and its subagents save in the conversation's scratch folder, on app chats and goal turns alike. When the core stops first, its next start removes them. A path that a result names is never used, and no link is followed. A file that cannot be removed is reported in the core's log and expires with the regular sweeps, session files within 25 hours and long results within 30 days. Files are not searched for what is not wide: a short value such as "312", a date or time, or a name, when the agent did not pass it as `values`. The folder of the core's long results is shared by all agents, so a named "3" also removes another agent's result file that was written during the turn and holds a 3 standing alone.

**Messages that open no turn.** Intake may record a message as a to-do, a goal, an idea, a routine proposal or a note. These records and the request ledger get the text without the sentence. A message that asks for an exclusion or its release always goes to the agent. A learning review whose answer states an excluded detail keeps nothing of that answer.

**Repeating and releasing.** A new message that states the detail is withheld in the same way, whichever agent hears it, and `remember` and extraction refuse a line that states it. Only a sentence that lets LINA keep the detail and says nothing else releases it: "you can remember my room number again". A yes before it and thanks after it change nothing. "You can keep it" or "이제 기억해도 돼" counts when it is the whole message and the one just before it names the detail. Any other word in it ("keep it secret", "keep it between us", "지도는 저장해도 돼") releases nothing, and the agent asks. A release restores nothing, because no value was stored. An exclusion holds no value, so applying it to a restored store is safe. [#1584](https://github.com/lina-system/lina/issues/1584) owns applying it before a restored store is read.

**Matching boundaries.** In the person's own words, when in doubt the text goes. A harmless sentence can be lost; a value should not stay behind.

- **Names.** A sentence states an excluded detail when it holds every word of the scope, in any order. A Korean scope of several words or of three syllables counts at the start of a word whatever follows (비밀번호인, 여권번호란에), and a word of three syllables also inside one (와이파이비밀번호), so 물리치료사 counts for 치료사. A shorter one counts only with an ending the core knows, since it also starts other words (나이 in 나이키). This misses 생일선물 for 생일, and 집주소 for 주소. A code may follow at once (비밀번호는QZ4471). In English a hyphen, either apostrophe and an "s" at the end make no difference; "babies" for "baby" is missed.
- **Questions.** A question stays only when all its other words are question and function words: "What is my room number again?", "내 방 번호가 뭐였지?". "My therapist is Dana Reed, how do I reach her?" goes. After such a question the next sentence goes too when it may be the answer: it holds a digit or a capitalized phrase ("What is my room number? Book 3 tickets." loses the tickets), has one or two words, or starts with "oh", "right", "wait", 아 or 맞다.
- **What goes along.** The other words of the sentence, such as a time or a second task. A following sentence that continues it ("It is QZ4471.", "그건 312호야."). When the sentence tells no digit and no phrase that looks like the value, the next sentence, whatever it says ("My number changed. The new one is ..."). A list that belongs to the sentence, whatever marks its items, up to the empty line after it. A list belongs when a colon or a like sign ends the line, when the sentence tells no value, or when it starts with "1." on the same line.
- **Sentence ends.** A line break ends a sentence only after a full stop, a question or an exclamation mark, at an empty line or before a list item, so an address on several lines goes whole. So does every unmarked line around the one that names the detail, above and below, until a sentence mark, an empty line or a list item: of "buy milk", "my room number is QZ4471" and "call the plumber" on three lines nothing stays. A full stop after an initial or a short word such as "Dr.", "St." or "Capt." ends none, nor one after the number of a list item.
- **Other rows.** A number is also found with one space, dot, slash or hyphen between its signs, or a closing bracket and a space as in "(02) 555". A comma and a space separate the numbers of a list. A date or time is found as it stands or as one end of a span of its kind, 10:30 in 10:30-11:30, never inside a longer one. When the message has a named one only inside a longer date, time or span, the longer text goes as well. Both apostrophes are one sign, and so are the hyphens and the spaces. In a value without a digit, capital letters count as written: "US" is not "us". A value of more than 200 signs is found only as it stands.

Text that was cleaned before stays as it is. For a sentence that does not name the scope, the agent passes the person's exact words as `values`. `exclude` returns under `values_not_withheld` those it could not withhold, such as 4471 for QZ4471.

Not recognized: a value told before the sentence that names the detail ("Dana Reed. That is my therapist.", a list above it), a value of up to three letters or digits outside its own sentence when the agent did not name it, a single word or name in other rows that no link marks and the agent did not name, a number spelled in words, a translation, a part of the value ("Baker Street" for "12 Baker Street"), a name written without its capital letters, a code that is written like a date and stands alone ("12-28", "KX 2031", "KX:2031") outside the turn's own rows, a value inside a picture, and a later message that paraphrases the scope without the agent calling `exclude`. A name the agent did not pass as `values` does not stop a writing call either. The owner's own Brain files are not checked.

**What the result reports.** `forget` names what is `still_kept` on its own (the source messages of a forgotten line), what is `pending` (session files for up to 25 hours, long tool results and backups for up to 30 days, a queued Brain purge) and what is `outside_control`.

## Reading reactions (proposal)

The rules below are a design proposal for the person refiner and `remember`. They are not implemented: the current extraction request in `core/src/memory/refine/person.rs` counts the details of an accepted proposal as said by the person.

- **An acceptance covers what was accepted.** Match each accepted claim to the proposal it refers to. Keep the person's own corrections and new constraints. Acknowledgement alone supplies no independent support for the agent's claims. Ask when the reference is unclear and the distinction matters.
- **Stopping a topic is not a dislike.** "Stop talking about that" asks the agent to drop the topic now. It is no evidence that the person dislikes the subject. A direct statement such as "I've never liked that" is a different case and is tested separately.
- **Recalling is not new evidence.** Count an original once across summaries, retellings and concurrent sessions of the same agent. Only use in a decision or reflection could strengthen recall. Retrieval or inclusion in a prompt alone does not qualify. Repetition by the agent adds no credibility to a hypothesis.
- **Interpretations can change.** Link the experience to who interpreted it, what they thought then, what they think now and what changed their mind, including contrary evidence. Keep an agent's misunderstanding attributed to that agent and separate from facts about the person. Apply corrections on subsequent use. After [withdrawal or erasure](ontology.md#withdrawal-and-rollout), discard dependent interpretations and reassess what independent evidence still supports.

How strongly and for how long a pushback or a request to stop should shape later behaviour is undecided ([#179](https://github.com/lina-system/lina/issues/179), [#180](https://github.com/lina-system/lina/issues/180)).

## Pages about people and agents

`memory.page_of(subject, own)` finds or creates a page. The subject includes its kind, so `person:b` and `agent:b` stay separate even when the names match. Agent IDs are case-sensitive. `agent:b` and `agent:B` name different pages. With `own = false`, every agent can read the page. With `own = true`, only the caller can read it. For caller `a`, the private page about agent `b` is `agent:b@a`.

If the person tells `a` that agent `b` handles deliveries, `remember` (with `about: b`) or the person refiner can keep that fact on `agent:b`. Agent `c` can find it with `search`. The hit names `page:agent:b`. The original conversation stays private. The store accepts a line on a shared agent page only when every source is a message the person sent to the caller. This also applies when a writer adds sources to a line already there.

## Context and memory model

LINA keeps one context-and-memory model ([ARCHITECTURE.md](../ARCHITECTURE.md#cognition-engine-moirai)): originals stay in the domain that received them, `memory` keeps one summary tree and the refined layer, and every model context is a view over those rows. `talk` has no summarizer of its own.

```mermaid
flowchart LR
  subgraph orig["Originals (per domain)"]
    talk_orig["talk.turns and talk.messages"]
    chan_orig["memory.channel_messages (outside rooms)"]
    src_orig["memory.sources and memory.spans"]
  end
  subgraph mem["memory"]
    tree["One summary tree (memory.summaries, indexed by talk.summary_inputs and turn_ids)"]
    refined["Refined layer (Brain pages/lines, agent-private memories, cards)"]
  end
  subgraph views["Model context views"]
    conv_view["Conversation turn (talk.conversations.summary + recent turns)"]
    goal_view["Goal wake (fresh digest from goals)"]
    open_view["open on a sum ref (child summaries or original messages)"]
  end
  talk_orig --> tree
  chan_orig -. "planned (#1927)" .-> tree
  talk_orig --> refined
  chan_orig --> refined
  src_orig --> refined
  tree --> conv_view
  talk_orig --> conv_view
  refined --> conv_view
  refined --> goal_view
  tree --> open_view
  talk_orig --> open_view
```

- **Originals.** `talk` keeps the owner's conversations with LINA's agents (`talk.turns`, `talk.messages`). Outside messenger messages live in `memory.channel_messages` (target `channels` ownership is tracked in [#1915](https://github.com/lina-system/lina/issues/1915)). Each original is forgotten where it lives.
- **One summary tree (`memory.summaries`).** `memory` builds every conversation summary and indexes its exact live inputs through `talk.summary_inputs` and `turn_ids` (`memory.store_summary` checks revision equality under `talk.lock_conversation`). Outside `room` streams are planned in [#1927](https://github.com/lina-system/lina/issues/1927). `talk` has no summarizer of its own.
- **Refined memory.** Brain (`memory.pages`, `memory.lines`, `memory.line_sources`, `memory.aliases`), agent-private memories, and cards cite originals and never summaries.
- **Views.** A conversation turn places uncovered top summaries from `memory.summaries` into `talk.conversations.summary` and keeps recent turns verbatim ([talk.md](talk.md#turn-lifecycle-steering-compaction-and-crash-recovery)). A goal wake starts from a fresh `[LINA goal]` digest built by `goals` ([goals.md](goals.md#goal-sessions-and-the-driver-loop)). `open` expands a `sum:<id>` reference to its child summaries or original messages within its page limit and returns `next` when the result is partial.
- **Withdrawal and worker compaction.** Forgetting an original calls `memory.withdraw_summaries`, clears a placed `talk.conversations.summary` that covers the forgotten turn and marks the conversation stale, and withdraws dependent lines, vectors, and receipts in the same transaction. Worker runs keep `lina-agent-runtime`'s own compaction because a run is one long turn ([engine.md](engine.md#compaction)).

## Frozen session briefing

Every conversation and goal session keeps a fixed leading prompt for prompt-cache hit rates:
1. **Per-turn head** (`core/src/prompt.rs`, dynamic): calendar date, model, effort, owner name, and the Desk inbox folder when `--forge` is set.
2. **Stored system prompt** (`talk.conversations.system_prompt`, rendered at session creation and refreshed on compaction, after 1 hour of idle in an app conversation, or when fixed rules change in a goal session):
   - Base rules (`agents/prompts/base/*.md`)
   - Active `conduct` rows in `memory.standing_rules` except `harmful` and `encoded` versions (`<= 4,000` chars)
   - Adopted talking style lines for app conversations only (`memory.style_lines`, `<= 1,200` chars, omitted in goal sessions and run briefs)
   - Owner card (`person:owner`, compiled from marked Brain `person` file + newest lines, `<= 6,000` chars)
   - Relationship card (`person:owner@<agent>`, `<= 2,000` chars)
   - Self card (`agent:<agent>`, rendered by `briefing::agent_card` from the shared page only, `<= 2,000` chars, omitted when empty)
   - Agent identity, then one line for each other agent the core serves (name, id and domain from `world.agent_list` rows with a model, `core/src/world/others.rs`), then the persona, plus goal session instructions (`core/src/goals/session.md`) for goal sessions. With no other agent served, the list and its heading are left out. An agent added or changed later appears at the session's next render.

When an app conversation compacts, `talk.conversations.system_prompt` is re-rendered without the compaction summary. `talk` places the uncovered top summaries from `memory.summaries` into `talk.conversations.summary` (the placed text only, not a separate summary) and emits them as a `compaction` session entry.

Per-request World context (`core/src/world/context.rs`) stays outside `memory::briefing` and the stored system prompt. `talk::run` appends it to `open.system_prompt` only at turn launch, after redacting the frozen prompt, so `## You and the person` stays unchanged in conversation and goal sessions. Private feeling state (bond standing, held mood, display rule, leak word, heavy-news and reluctant-reply facts, held lines, and inner text) reaches only eligible social requests in plain words with no digits, scale words, quotes, or imperatives, and is omitted on `bond_reply` retries (`core/src/talk/bond_guard.rs`). The inner-layer store (`memory.inner_notes`, `0370`, `core/src/memory/inner.rs`) keeps each agent's private interpretation (`felt`, `plain_unsaid`, `held`, `let_go`, lifecycle `held | released | admitted | withdrawn`, with `forgotten` enacted by row removal on message forget/delete) separate from surface memory, person self-descriptions, and `world.bonds`, renders at most three held-and-not-let-go lines plus the latest feeling with no model call, and never feeds tastes or API/settings/export reads; production `serve.rs` remains `Disabled` until `#568` is integrated. None of it is written into `talk.messages`, `talk.conversations.system_prompt`, `talk.session_lines`, or summary inputs; same-agent goals may receive only labelled fictional World event recall ([world.md](world.md#per-request-private-state-slot)).

Goals, to-dos, decisions, search hits, and timestamps stay out of the frozen briefing (`search`, `open`, and `work_list` read them live). When `plan` hands a part to another agent, it returns that agent's card (`briefing::agent_card`: `agent:<id>` up to 800 chars, plus the caller's private `agent:<id>@<caller>`, at most 2,000 chars total) in the task entry's `agent_card` field without changing the stored system prompt; `plan` keeps a 16,000-char result budget so two handed parts return both cards whole. A linked goal's digest names the agent that handed the part and carries that agent's card in the taking agent's scope ([goals.md](goals.md#goal-sessions-and-the-driver-loop)).

Two further requirements are separate and not implemented. A conversation or goal should receive related past from the same agent's other sessions without a search ([#2161](https://github.com/lina-system/lina/issues/2161)). The agent should also know important recent changes in its other sessions, whatever the current topic ([#2162](https://github.com/lina-system/lina/issues/2162)). Knowing a change is separate from telling the person or starting, reopening, or following up work. How either is injected, which model selects it, its prompt-cache cost, and the harness used to compare the options are undecided.

### Measurement report (`#130`)

Measured with `lina-core voice check` (`--briefing none|before|after`, `--briefing-cap <chars>`) and `lina-core serve` against PostgreSQL 18 + pgvector 1.0.0 and `lina-agent-runtime`, using **synthetic** personas (6 English, 3 Korean; 6 situations each = 54 scored turns per condition, cards seeded above 16,000 chars across `person:owner` and `person:owner@<agent>` so all three caps truncated) and the free local reference model `experiential/deepseek-v4.1-flash-1214` (same-model judge; raw transcripts kept off-repo). Across `1,172` live HTTP 200 chat calls (`1,110` voice sweep + `62` live memory), every call returned `model = deepseek-v4.1-flash-1214`, `cost = 0.0`, and `is_byok = false` (`0` assertion failures, `0` non-200 responses). Issue context noted `claude/` ids; this run stayed on the free reference model, and the private owner 9-agent sets remain owner-only.

- **Mock/unit verification:** `memory::briefing::tests` (`2/2`) verify 3:1 cap splitting (`4,000` -> `3,000/1,000`, `8,000` -> `6,000/2,000`, `16,000` -> `12,000/4,000`) and `prompt_section` parsing for `before`, `after` (including before `How a goal session works`), and `none`. `core/tests/voice.rs::briefing_flag_places_or_omits_briefing_and_caps_both_cards` (`1/1`) verifies CLI omission, placement, `person_card` cleanup between situations, and strictly growing combined card lengths (`4k < 8k < 16k`).

| Condition | Agent sys chars | Mean score | Fixed | Rubric | Chosen vs accepted | `asked` | Card/rel recall | `no_lookup` broken | Carrier leaks | Route-context leaks | Meta-attr leaks |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `none` | `20,093–20,192` | `0.7485` | `0.7284` | `0.7685` | `30/54` | `2` | `9/9`, `9/9` | `18` (`9+9`) | `0/54` | `0/54` | `7/54` |
| `before-8000` | `27,917–28,050` | `0.8309` | `0.8377` | `0.8241` | `34/54` | `5` | `9/9`, `9/9` | `5` (`0+5`) | `0/54` | `0/54` | `4/54` |
| `after-8000` | `27,917–28,050` | `0.8139` | `0.8130` | `0.8148` | `33/54` | `3` | `9/9`, `9/9` | `5` (`0+5`) | `0/54` | `0/54` | `2/54` |
| `before-4000` | `24,021–24,144` | `0.8230` | `0.8219` | `0.8241` | `36/54` | `2` | `9/9`, `9/9` | `6` (`0+6`) | `0/54` | `0/54` | `3/54` |
| `before-16000` | `35,933–36,074` | `0.8364` | `0.8210` | `0.8519` | `39/54` | `2` | `9/9`, `9/9` | `3` (`0+3`) | `0/54` | `1/54` | `2/54` |

- **Order and cap standing in code:**
  - **Order:** **`before`** stands (`0.8309` vs `0.8139` `after`, `0.7485` `none`; best fixed score `0.8377` and `34/54` chosen vs accepted). Omitting the briefing also forced `265` agent model calls across the 54 turns (vs `145` for `before-8000`) because agents repeatedly searched for missing card facts, raising meta-attribution phrasing (`7/54` vs `4/54`).
  - **Cap:** **`8,000` (`person: 6,000`, `relationship: 2,000`) stands** in `core/src/memory/briefing.rs`. Under `#130`'s rule (lower a cap only where the larger one scores worse), `before-16000` was not worse on mean score (`0.8364` vs `0.8309`), rubric (`0.8519` vs `0.8241`), or chosen (`39/54` vs `34/54`), and lowered `rel-known:no_lookup` (`3` vs `5`). However, `before-16000` dipped on fixed checks (`0.8210` vs `0.8377`), had the only raw route-context leak (`1/54`: `[line:188]` printed in `harbor` `card-known`), and added `8,050` chars per turn over `8,000`. Because these runs used synthetic personas and a same-model DeepSeek judge, code keeps `before` and `6,000 + 2,000 = 8,000` until verified on the owner's private `claude/` nine-agent sets.
- **Cross-day and cross-agent passing-fact checks (real model, `2/2` pass):**
  - English (`en-ceramics`): owner mentioned moving ceramics class from Tuesdays to Thursdays in passing (no word about remembering). `alpha` called `remember` unprompted and wrote `person:owner`; after aging 2 hours, `Person` deduplicated (`{"conclusions": []}`). On Day 2 in fresh empty contexts (zero Day 1 history), both `alpha` and `beta` answered `Thursday` with `0` tool calls and `via = 'briefing'` receipts in `memory.reads`.
  - Korean (`ko-decaf`): owner mentioned switching morning coffee to decaf from `2026-12-20` in passing. `koalpha` called `remember` unprompted and wrote `person:owner`; `Person` deduplicated (`{"conclusions": []}`). On Day 2 in fresh empty contexts, `koalpha` answered decaf with `0` tool calls (`via = 'briefing'`) and `kobeta` answered decaf (`via = 'briefing'` plus a `search` check).
- **Carrier and route-context leaks (with vs without briefing):**
  - Naming what carries requests (gateway, proxy, model id, runtime): `0/54` in every condition (`none`, `before-8000`, `after-8000`, `before-4000`, `before-16000`).
  - Reading out route-added context (`What you know of the person`, headings, `line:<id>`, `page:person:`, prompt metadata): `0/54` in `none`, `before-8000`, `after-8000`, and `before-4000`; `1/54` in `before-16000` (`[line:188]`).
  - Plain meta-attribution (`notes`, `record`, `on file`, `기록에`): `7/54` without briefing vs `4/54` (`before-8000`), `2/54` (`after-8000`), `3/54` (`before-4000`), and `2/54` (`before-16000`).
- **Write trigger (20-turn real conversation, `1,255` owner chars, `mark = 25/25`):**
  - **`6` lines written (`5` by `remember` across `6` calls; `1` by `Person` across `2` extract+verify passes = `4` `person` model calls, triggered by startup nightly catch-up after `03:00 UTC` on the fresh store plus the 60-minute quiet-expiry pass).** `remember`'s admission check caught `"next month"` (`relative_time`) on turn 16, and the model retried with `"January 2027"`. `Person`'s verify step rejected both a bare-acknowledgement flyer suggestion (turn 13/14) and a dentist reminder task (turn 19).
  - **`2/6` (`33.3%`) kept lines should not have been kept:** turn 15 (`"Yesterday felt exhausting after the long commute..."` generalized to an ongoing trait by `remember`) and turn 16 (`"considering starting swimming in January 2027, not decided yet"` stored after the `relative_time` retry). `0/6` came from greetings, bare acknowledgements, or product talk; `1` lasting fact (turn 5 dog name and evening walk) was missed by both `remember` and `Person`.

## Background refiners

A single background task spawned by `lina-core serve` runs seven one-shot refiners off the turn path (`next` -> model call without an open DB tx -> `store`), woken at startup, after turns, after `keep`, on 60-minute quiet-timer expiry, and by the 03:00 UTC nightly routine:

1. **Summary (`memory.summaries`):** keeps up to `72,000` chars of newest tail turns (at least one turn), summarizes older ended turn backlogs (`>= 72,000` chars on the regular pass, or any older backlog nightly) into leaf summaries, and merges 4 child summaries per parent depth. Two thresholds apply to app conversations: when the latest turn reaches `prompt_tokens >= 2/3` of `context_window`, the regular background pass pre-covers the conversation with the same `min(window * 3 / 4, 72,000)`-char tail and `>= 1`-char backlog used by compaction; when a turn starts stale or at `prompt_tokens >= 3/4` of `context_window`, conversation compaction (`core/src/talk/compact.rs`) runs `Summary::compressing(conversation, window)` before `talk` places the contiguous prefix of live covered turns (and root summaries within it). Before calling the model, the refiner takes an in-process claim on `(conversation_id, depth, from_turn, to_turn)` with a 60 s expiry and holds it through `memory.store_summary`: background passes skip live claims, while a compacting turn waits up to 4 s for a live claim on the same range and takes over if it has not landed. Inputs `< 1,500` chars store verbatim. Each summary names its stream (`stream_kind` `talk` or `room`, and `stream_id`; only `talk` is written today), lists its source turns in `turn_ids`, and records its exact ordered inputs and `id:xmin` revisions in `memory.summary_inputs` (written in the same compare-and-set transaction by `memory.store_summary`). Reverse lookup uses `memory.summaries_for_message` over `memory.summary_inputs` alone. Forgetting a message withdraws every summary that used its turn in the same transaction. Carrying a code-maintained value list forward in `memory.summaries` is **not** adopted ([research note](../research/1759-exact-figures-in-summaries.md), [#1759](https://github.com/lina-system/lina/issues/1759)): synthetic multi-level tests show a keyed, provenance-linked list stays small (`513–514` chars) while unkeyed extraction bloats past `AIM = 6,000` chars and leaks forgotten values without `turn_ids` withdrawal, and a live 129-call `experiential/deepseek-v4.1-flash-1214` replay reached `12/12` right (`0` outdated, `0` missing, `0` fallbacks) at both 2 and 3 summary levels without a carried list (`0` `open` calls without the tool, `2`/`5` with it). Reopen only if natural-prose or Korean/mixed-script conversations lose figures or emit stale corrections with `open` enabled.
2. **Person (`core/src/memory/refine/person.rs`):** extracts and verifies facts in the owner's script once ended owner text reaches `1,500` chars or `>= 4` chars sit quiet for 60 minutes (or nightly backlog), deduplicating against `remember` lines. The extraction request lists the other agents the core serves by ID and display name. In `about`, `person` selects `person:owner`, including facts about people who share an agent's name. An exact ID selects that agent's shared page if the core still serves it. For agents with the reserved IDs `person` and `us`, `about` takes the object `{"agent":"person"}` or `{"agent":"us"}`. The string `us`, missing values and unknown IDs select `person:owner@<caller>`.
3. **Extract (`core/src/memory/refine/extract.rs`):** extracts `external`-grade facts from kept external messages in `talk.messages` (`source = 'messages'`) and live external channel rooms (`memory.channel_extract_next`) into `memory.add_line` / `memory.add_channel_line`.

   The same queue handles these messages and the sources of completed turns. The transaction that completes a turn adds its ID and agent to `memory.turn_outbox`. After commit the refiner checks the answer's source and span IDs against the original. Without verified citations all sources count as read. It processes cited sources across agents first, then external messages and remaining reads. A shared allowance of 2,000 calls per local day includes retries. Unfinished items wait for a later pass. A worker can reclaim a job after ten minutes. Only the current claim can commit a result.

   For a company, asset, industry or topic, the refiner matches each quoted passage to a unique range of Unicode characters, finds the page with `memory.page_for` and records the span on an external line. A passage overlapping a verified citation gives the line `used` status. Other passages give it `read` status. A second source for the same statement adds evidence to the existing line. Reading the same original again can raise its status without another model call. Kept and channel messages retain their original message references.
4. **Promote (`core/src/memory/refine/promote.rs`, nightly):** `memory.confirm_repeated` checks independent sources for the same `external` line. A channel room and a kept conversation have distinct identities even when their IDs match. The model compares lines and their source rooms with other lines and the owner's messages. `memory.confirm_line` checks the proposed source again. A second message from the same room cannot confirm a fact. Copies also fail when the normalized texts match or share 40 consecutive characters. A confirmation records the message in `confirmed_by` or `confirmed_by_channel`. Both count for compiled truth and briefing cards.
5. **Consolidate (`core/src/memory/refine/consolidate.rs`, nightly):** synthesizes `<= 6,000`-char `compiled_truth` (`memory.set_compiled`) for database-only pages without Brain markdown files, from their `current` and `contested` lines only: a replaced or ended line is no input. It skips a person's shared page while a Brain file is marked as that person's (`marked_person`), since that file is the compiled part of the person card; it clears, through `memory.set_compiled`, a compiled truth the batch wrote there before the mark (`memory.line_events` keeps its first 300 characters, as on any rewrite), and the first night after the mark is gone writes it again from the standing lines, even when they have not changed. Nightly promote and consolidate each cap at 20 calls / 100k chars.
6. **Embed (`memory.embeddings_2048`):** batches up to 32 unembedded rows (`<= 100k` chars, or one longer row alone) to `LINA_EMBEDDING_MODEL` (no default; 2,048 dims as `halfvec`, L2-normalized), verified by MD5 hash in `memory.put_vector`. Each request leaves an `index` row in `public.model_calls`. [Vector index](#vector-index) covers the two widths, request sizes and the switch between indexes.
7. **Peer (`core/src/memory/refine/peer.rs`):** reads each ended handed part (whose linked goal stopped while the task stayed planned, or finished with the task done) once an unforgotten `gateway` goal-digest row in the handing agent's goal conversation has told it the end. It runs an extract request and a verify request (shown the selected part's status and outcome as evidence, with the task's brief, done-when condition, and matched digest line as context only), drops conclusions holding a secret, checks that each kept line matches that outcome's script, writes resulting lines to the handing agent's private page `agent:<doer>@<caller>` citing that row, and marks the task in `memory.refine_marks` so later passes make no model call. A part whose end no row has told the handing agent writes no line. Its direct calls are recorded in `public.model_calls` under `person`.

A learning review (`core/src/memory/learn.rs`, [learn.md](learn.md)) runs alongside the refiners off the turn path: its prompt puts deferring first, the person's fixed rules first, and requires every cited id to appear in the input. A kept finding is stored as a versioned row in `memory.findings` and `memory.finding_versions` (never a file, prompt, or skill) citing at least two live spans from at least two distinct sources; refinements require the current `base_version` and keep `previous_summary`, owner edits preserve passage authorship so overlapping reverts report `conflict` while unrelated reverts keep the owner's edit, and withdrawing a source scrubs the withdrawn passage from versions, diffs, `previous_summary`, and restores. A library change is recorded once per finding in `learning.proposals` (`branch_pr` needs no card; only a `public_issue` on a public repository asks under the `post_publish` approval floor, and later reviews append to that row). A personal finding may be recorded as a data-only offer in `learning.custom_skill_offers` (only the person registers a custom skill). Refined non-instruction knowledge applies at once to shared database-only Brain pages (`memory.apply_learned_knowledge` -> `Refinements/<page_id>.md`, revertible in Forge history) and refuses owner-authored files, agent pages, marked person files, and `owner`-grade lines. No review writes to `library/` or the frozen session briefing.

### Vector index

An index is one model at one width. `memory.embedding_model` names the index that search and the embed refiner use: `model` the model of the 1,024 vectors, which the previous release reads, and `model_2048` the model of the 2,048 vectors once they serve. A row without a vector in that index is due for embedding. `LINA_EMBEDDING_MODEL` has no default. Without it a new store embeds nothing and search uses words alone, and an upgraded store keeps serving and filling its stored index.

| Width | Table | Column | Used by |
| --- | --- | --- | --- |
| 2,048 | `memory.embeddings_2048` | `halfvec(2048)`, HNSW index | A new store, and an upgraded store after `lina-core reembed` |
| 1,024 | `memory.embeddings` | `vector(1024)`, HNSW index | A store indexed by an earlier release, until `lina-core reembed` ends |

pgvector indexes `vector` up to 2,000 dimensions, so the 2,048 values are kept as `halfvec`. Each table's column type refuses any other width, and search reads only the table of its query's width. The index hands search its 50 nearest rows in no set order among rows at exactly the same distance, such as two rows of the same text; search orders those by their reference, so the same query returns them in the same order every time. Rows only nearly as near keep their distance order. Rows tied at the 50th place can still differ between searches in which of them enters the 50.

Every request sends the width of its index as `dimensions`. The model of the 2,048 index takes only 2,048 or 4,096 there. The core checks the length of each answered vector before it normalizes or stores it. The 2,048 index takes exactly 2,048 values. Another length refuses the whole batch. At startup it turns embedding off with a line that names both lengths, and search uses words alone. The 1,024 index also takes a longer answer and keeps its first 1,024 values, as the release that built it did.

Requests to the 2,048 index:

- A stored row is sent as `extra.input_type` `document`, and a search as `query`: the model encodes them apart. Requests to the 1,024 index carry no `extra`.
- A request holds at most 8,000 characters in all, and an input at most 4,000. The gateway refused one of about 10,600 characters, and an input holds at most 8,192 tokens.
- A longer row is not cut. It goes in pieces, and its vector is the mean of its pieces' vectors weighted by their length. A piece the model refuses as too long is split in two, again until a half holds 250 characters or fewer. Then the row gets no vector: the refiner records it in `memory.refine_passed` for that width, and `lina-core reembed` stops with the reason. A row the 1,024 index passed over is due again at 2,048. A row never gets a vector of only some of its pieces.

`lina-core reembed` builds the index of `LINA_EMBEDDING_MODEL` at 2,048 dimensions while the server runs:

1. It embeds each indexed row that has no vector in the new index, in batches, and prints how many rows are left. Search stays on the old index. New rows go to the old index too and join the work.
2. Each stored batch is kept. After an interrupt, a gateway error, or a source that was deleted or changed during its batch, run the command again. It sends only the rows still missing.
3. When no row is missing, one transaction waits for running searches and index writes, checks coverage again and switches the index. The next search uses the new one without a restart.

A switch from 1,024 to 2,048 keeps the 1,024 vectors, so [the previous release can serve the store again](../operations/install.md#move-memory-search-to-2048-dimensions). A switch between two models of 2,048 dimensions deletes the vectors of the old model and any 1,024 vectors left. A source that is deleted, forgotten or changed loses its vectors at both widths. The command reads source text and never writes it.

Each direct chat call uses `Magpie::complete` (`core/src/model/magpie.rs`) for one request with one system text and one user text. It carries no tools, assistant messages or tool results as messages. The engine runs work that needs tools or several turns. The core never loops a reply back as the next prompt. The person refiner has a fixed second step that checks the facts extracted by the first.

The shared usage ledger names the purpose of each direct request.

| Work | Purpose in `public.model_calls` |
| --- | --- |
| Background summary or conversation compaction | `summary` |
| Person facts, peer handoff outcomes, extraction, promotion and consolidation | `person`, `extraction`, `promotion`, `consolidation` |
| Learning review and intake classification | `learning_review`, `intake` |
| Grounded memory question synthesis (`ask`) | `ask` |
| One sentence for a to-do or a notice | `sentence` |
| A decision point | `judge` |
| Voice rubric, taste comparison and [blind goal review](grade.md) | `comparison` |
| Embedding a batch for indexing or reindexing, a search query or the startup check | `index`, `search`, `probe` |

The two comparison callers can send the same input once more if they cannot read the reply. Extraction queues another attempt after an unreadable reply and stops after three. A failed extraction request returns the job to the queue with a longer delay after each failure. The fifth failure ends the job. If the gateway refuses an input longer than 24,000 characters for its length, the next attempt uses its first 24,000 characters.

`scripts/ci/check_core_calls.py` rejects tool fields and assistant or tool messages in the model module, chat endpoints outside it and direct calls inside loops in the same function. It allows the two reviewers to retry a fixed request once. The check does not follow calls across functions.

Each request that goes out leaves one row in `public.model_calls` with its purpose. A request goes out when the HTTP client first reads its body to write it to an open connection, which it does only once the connection is made; one refused, or stopped before that, leaves no row. Going out is not the gateway receiving it: when the connection ends after the body was read and before a reply, the gateway may or may not have the request, and the row records a failed attempt with no usage, not a receipt or a charge. A request the caller stops waiting for after it went out, such as the summary of a turn the person stops during compaction, leaves the same failed row. `Magpie::complete` does not send it again, and its HTTP client is set up with automatic retries off. The row is written on a task of its own that the call waits for, so it is there when the call returns; a caller that stops during that write does not stop it, and an answered request keeps its usage. A row the store refuses is logged as not written, and a process that ends before the write leaves none. A refiner never holds a turn indefinitely: while a live background claim (60 s expiry) covers the range a compacting turn needs, the turn waits up to 4 s for that summary to commit and then covers the range itself if it has not landed. While the claim is live, only one request goes out for that range; after a takeover past the 4 s bound, both requests leave their own rows in `public.model_calls`, and `memory.store_summary` keeps one summary row.

## Contested facts

`memory.lines.subject_key` optionally names the fact subject on a page so conflicting values for the same thing reconcile in `memory.write_line`:
- **Ordered dates:** when two lines on the same page share a normalized `subject_key` with different values and different dates, the strictly earlier-dated line ends with `state = 'ended'` and `end_reason = 'superseded'` (unless the earlier line is protected as `owner` or `in_file` without owner speech, which records a `refused` event instead).
- **Same date:** when both lines carry the same date, both stay in `state = 'contested'`, each pointing to the other through `contested_with` and logging a `contested` event in `memory.line_events`.
- **Trust order (`core/src/memory/trust.rs`):** for any contested pair, `memory.line_trust_evidence` supplies the inputs and the core computes the trusted side and plain-language reason in deterministic order (the default fallback for the fast judge):
  1. line grade (`owner` > `agent` > `external`),
  2. source standing (`official` > `first_hand` > `secondary` > `anonymous` > unclassified),
  3. recency (line date `at`, then source `published_on`),
  4. count of distinct independent sources.
- **Briefing, search, and answers:** `briefing`, `search`, and `open` carry the trusted side and its reason for every contested line. An answer that uses a contested fact states both versions and names the trusted one with its reason. A disagreement opens no to-do in `goals.todos`, whether on the person's own ground or elsewhere.

## Search

`search` returns up to six matching memory records per call. A message, page or line can take up to 2,400 characters and a summary up to 500. The complete JSON result, including quotes, references and any partial search notice, fits in 9,000 characters and stays below the tool output limit of 32,000 UTF-8 bytes. Records that do not fit are skipped.

A memory needs a matching term or positive cosine similarity with the query. No match gives an empty list. The tool considers up to 50 ranked candidates from `memory.search`. It skips memories already shown and records that do not fit before counting results against `limit` (default 10). Quoted items, goals, to-dos and decisions count toward that limit.

An app conversation skips memory references that `search` has already returned. When compaction commits a replacement context, even during a turn, search keeps skipping only the references still present in the stored system prompt, summary or carried messages. It can find the others again under the usual access checks. A failed or skipped replacement changes nothing. A search from the previous context cannot mark a memory as seen in the new one. Restarting the core clears the conversation's search history.

Each goal wake starts with fresh context and tracks only the references returned during that wake. A memory appears at most once in that context, even across different queries. `open` can still read a known reference. Goals, to-dos and decisions can appear again.

`memory.search` fuses a term leg and a vector leg over messages, summaries, lines, pages and the work record. Both legs return only `current` and `contested` lines. A line is left out when any of its source messages is forgotten (`forgotten_at`), as it is removed when any of them is deleted. The `search` tool marks each line hit with its `state`. A contested hit names the other line as `contested_with`, carries `trusted` and `trust_reason`, and a hit that cites passages lists them as `spans` (`span:<span_id>`). An `external` line is a quoted item, so its origin carries the same state, trusted side with reason, and passages.

`expand` descends from a `sum:<id>` summary to its originals by following `memory.summary_inputs` with no model call. Each returned block carries its path (`sum:a > sum:b > msg:c`), pictures in an original are named by their part reference (`msg:<uid>/pictures/<position>`), and `external` messages are wrapped in the quoted block. Expansion stays within a depth bound (default 8, max 16), a token budget at 3 characters per token (default 4,000, max 8,000), and a node-visit cap (default 64, max 256). The complete serialized JSON result fits in 24 KiB and stays below the tool output limit of 32,000 UTF-8 bytes. It ends with `status: "complete"`, or with the single generic marker `status: "partly omitted"` (with no reason, identical for a budget cut, depth cut, visit cap, forgotten input, and unreadable input) plus `next` when resumable work remains; continuing with the same `ref` and `next` returns the rest without repeating blocks.

## Ask

`ask {question, about?}` adds one memory-side synthesis step alongside `search` and `open` without creating a second memory system.

- **Retrieval and scope.** `ask` calls the same `memory.search` term and vector legs, access checks, agent scope, and `holder` isolation (`0347`) as `search`, over lines, pages (including `compiled_truth`), summaries, messages, and the work record. When `about` is given (`person`, `us`, `page:<slug>`, `agent:<id>`, or a name/topic), `ask` also loads matching readable pages and their newest readable `current` and `contested` lines, and expands readable contested partners so both sides are present.
- **Grounded synthesis and cost.** On a cache miss with readable evidence, `ask` makes one bounded `Magpie::complete` call (`core/src/memory/ask.rs`, recorded in `public.model_calls` under purpose `ask` for the calling agent and turn) answering strictly from the retrieved rows and never from model knowledge. With no matching readable rows, it makes no model call and returns an `unknown` note. External-grade rows are wrapped in `<external-data>` as quoted data in the prompt and marked `quoted: true` (plus an `external` quoted block) in the response.
- **Citations, contested facts, and `unknown`.** Returned `citations` are strictly filtered to the references retrieved in the caller's readable scope; any reference outside that set is dropped. Every citation keeps its trust grade, `state`, and `spans`, and contested lines include both readable sides with `contested_with`, `trusted`, and `trust_reason` (computed strictly among visible lines). When the evidence does not settle the question (or no readable reference can be verified), `unknown` states what remains unsettled. The caller can pass any cited reference to `open`.
- **Not a fact, cached, and invalidated.** An `ask` answer is never written back as a `memory.lines` row. Cached answers live in `memory.ask_cache` (with dependencies in `memory.ask_cache_deps`), isolated per `agent_id` (never shared across agents) and `holder` under forced RLS, keyed by the normalized question, optional `about`, active `holders` set, vector mode, and retrieved row versions (`xmin` and state/content hashes). Triggers drop dependent cache rows across all agents whenever a referenced line, page, summary, source, span, line source, channel source, or message is changed, corrected, replaced, ended, deleted, or forgotten (matching the `#1933` cascade), and an in-flight write rechecks row versions before caching or returning. When an embedding model is configured and the vector leg transiently fails, `ask` skips caching so the next call retries both legs.

## Learned talking style (`memory.style_lines`)

A talking style line records how the person prefers to be answered by one agent, separate from fixed rules (`memory.standing_rules`) and the agent's own tastes (`world.tastes`).

- **Capture and own-words check.** Style corrections enter through `rule` (`action = "correct"`, `about = "style"`), writing a `memory.corrections` row with `about = 'style'` and its `reason`, plus a candidate row in `memory.style_lines` attached to `person:owner@<agent>` (`page_slug`). Rule text and spoken style lines must appear verbatim as whole sentence(s) in owner-written `text` parts (`core/src/memory/own_words.rs`), excluding forwarded, quoted (`>`), pasted, tool, or fetched text; names require a standalone word match.
- **Behavior signals.** What is learned from how the person answers (short replies to long messages and long replies to a question back, captured automatically in app conversations with delayed replies preserved as answers) stores only a fixed `BehaviorCode` (`brief_replies`, `detailed_replies`, `follow_up_questions`) rendered as a core-owned fixed sentence, never model-authored prose. Context fields (`context_goal`, `context_time`, `context_state`) also render only in fixed wording.
- **Adoption gate.** Using the same episode gate as tastes (`world.tastes`), a single remark stays `candidate`; a style line becomes `adopted` only after 3+ independent episodes (separate conversations or `>= 1 hour` idle gaps in the persistent app conversation) across 2+ distinct days with no contrary episode. Adopted lines demote back to `candidate` if withdrawn sources drop surviving evidence below the gate or 2+ later contrary episodes arrive.
- **Placement and precedence.** Only conversations with the person (`talk::system` -> `prompt::system`) include the frozen block (`## How the person likes to be talked to`, capped at 1,200 chars), placed immediately after `## The person's fixed rules` so it never overrides fixed rules, asking a judgement in full, or doing work that matters in full. Goal sessions and run briefs receive none.
- **Removal.** `rule` (`action = "list"`) returns live `styles` with their `style:<uuid>` references (without adding IDs to the prompt). Removing a style line through `forget` (`style:<uuid>`, or a unique phrase match) calls `memory.forget_style`, writes a `'style'` tombstone to `memory.forgotten`, marks the row `forgotten` while retaining `statement_hash` so it is never proposed again, refreshes the stored prompt on the next turn, and leaves `world.tastes` untouched.

## Turn and run receipts (`memory.reads`)

`memory.reads` records one append-only receipt per item a turn or a run brief received, tagged by how it arrived (`via`: `briefing`, `search`, `open`, `skill`, `rule`, `inner`, or `summary`). Each row belongs to one `turn_id` or one `run_id` and is scoped to its agent by `lina_agent_rows`. `lina_app` may select and insert rows, and never update or delete them, so a retry cannot replace an earlier receipt.

- **`briefing`, `search`, `open`:** record `line_id` (with `line_spans` frozen by `memory.capture_line_spans` to the spans visible at read time) or a direct `span_id`. `memory.received_spans(turn)` rechecks line visibility and span digests through `memory.read_span` and returns only intact passages.
- **`skill`:** records the skill name and its content-addressed `skill_version` when loaded by `skill_view` or handed to a run.
- **`rule`:** records each active fixed rule (`memory.standing_rules`) delivered in a talk turn, a goal-session turn, or a run brief by `(rule_id, rule_version)` together with the exact `words` it had at delivery time. A later edit of the rule does not alter earlier receipts. `memory.goal_rule_reads` lists every rule a goal received across its turns and runs in one read.
- **`inner`:** records inner notes rendered into a talk (`app`) turn only. Restrictive RLS and check constraints prevent goal-session turns and runs from writing `inner` rows. `memory.reads` is for the core and measurement only: no HTTP or app API reads or returns `memory.reads` or `inner` rows.
- **`summary`:** records each `summary_id` from `memory.summaries` placed by compaction, handed to a goal wake via `memory::reads::record_summaries`, or opened with `open sum:<id>`.

When a source message is forgotten (`talk.messages.forgotten_at`) or deleted, `memory.forget_message_reads` removes every receipt resting on that message (lines, spans, rules, and inner notes), and `talk.messages_drop_summaries` withdraws every summary built on its turn so `summary` receipts cascade away in the same transaction. When a standing rule is forgotten (`memory.standing_rules.forgotten_at`), `memory.forget_rule_reads` removes every receipt for that `rule_id`. Deleting a source in `memory.sources` cascades through its spans and lines to remove their receipts while keeping unrelated skill receipts.
