# Memory, Brain, briefing, and refiners

> Architecture: [Core domains](../../ARCHITECTURE.md#core-domains), [Work, knowledge, and client contract](../../ARCHITECTURE.md#work-knowledge-and-client-contract)

The `memory` domain stores two layers ([ARCHITECTURE.md](../../ARCHITECTURE.md#work-knowledge-and-client-contract)):
- **Raw-memory layer:** conversation turns, external channel intake (`channel_*`), raw sources/spans, and agent-private memories in PostgreSQL.
- **Brain layer:** shared knowledge and compiled truths (`memory.pages`, `memory.lines`, `memory.line_sources`, `memory.aliases`) synced between the `brain` Forge Git repository (`*.md`) and database indexes, plus pages about people and agents that live only in the database.

## Scopes, RLS, and trust grades

- **Agent scope (`agent_id`).** `Store::scoped` sets transaction-local `lina.agent_id` (`set_config('lina.agent_id', ..., true)`). Each agent reads shared `*` rows plus its own private `<agent>` rows. `lina_app` mutates pages and lines only through `SECURITY DEFINER` routines (`memory.page_for` (also called by `memory.page_of`), `memory.add_line`, `memory.use_line`, `memory.add_channel_line`, `memory.remember_line`, `memory.end_line`, `memory.contest_lines`, `memory.index`, `memory.confirm_line`, `memory.set_compiled`, `memory.confirm_repeated`).
- **Person/group isolation (`holder`).** Memory rows carry no `holder` today: there is no `holder` column and no `public.lina_current_holders()` RLS check. Restrictive isolation per person or group (`owner`, `roster:<n>`, `group:<n>`), with cross-holder writes refused, is planned in [#144](https://github.com/lina-system/lina/issues/144).
- **Trust grades and lineage.** Lines carry trust grades `owner` > `agent` > `external`. `external` facts stay out of briefings until corroborated across independent sources or confirmed by the owner. Protected lines (`owner` grade or `in_file` from Forge markdown) cannot be overwritten by unilateral agent inference. Conflicting lines stay preserved as `contested` (`state`: `current | contested | replaced | ended`), audited in `memory.line_events`. Deleting a source message, channel message, or span cascades to remove dependent lines.
- **Brain Forge index (`crates/lina-core/src/memory/pages.rs`).** Polls `--forge` at startup and every 10s, indexing `*.md` changes on the `brain` repo via `memory.index`, keeping line IDs and sources stable for unchanged lines, treating untagged markdown bullets as `owner`-grade, and tracking head commits in `memory.refine_marks`.

## Pages about people and agents

`memory.page_of(subject, own)` finds or creates a page. The subject includes its kind, so `person:b` and `agent:b` stay separate even when the names match. Agent IDs are case-sensitive. `agent:b` and `agent:B` name different pages. With `own = false`, every agent can read the page. With `own = true`, only the caller can read it. For caller `a`, the private page about agent `b` is `agent:b@a`.

If the person tells `a` that agent `b` handles deliveries, the person refiner can keep that fact on `agent:b`. Agent `c` can find it with `search`. The hit names `page:agent:b`. The original conversation stays private. The store accepts a line on a shared agent page only when every source is a message the person sent to the caller. This also applies when a writer adds sources to a line already there.

## Frozen session briefing

Every conversation and goal session keeps a fixed leading prompt for prompt-cache hit rates:
1. **Per-turn head** (`crates/lina-core/src/prompt.rs`, dynamic): calendar date, model, effort, owner name, and the Desk inbox folder when `--forge` is set.
2. **Stored system prompt** (`talk.conversations.system_prompt`, rendered at session creation and refreshed on compaction, after 1 hour of idle in an app conversation, or when fixed rules change in a goal session):
   - Base rules (`library/base/*.md`)
   - Active `conduct` rows in `memory.standing_rules` (`<= 4,000` chars)
   - Owner card (`person:owner`, compiled from marked Brain `person` file + newest lines, `<= 6,000` chars)
   - Relationship card (`person:owner@<agent>`, `<= 2,000` chars)
   - Agent identity and persona, plus goal session instructions (`crates/lina-core/src/goals/session.md`) for goal sessions

When an app conversation compacts, `talk.conversations.system_prompt` is re-rendered without the compaction summary. The summary is stored in `talk.conversations.summary` and emitted as a `compaction` session entry.

Goals, to-dos, decisions, search hits, and timestamps stay out of the frozen briefing (`search`, `open`, and `work_list` read them live). Listing other served agents (`world.agent_list`) in the frozen prompt is planned in [#139](https://github.com/lina-system/lina/issues/139). Adding agent self cards and attaching a `<= 2,000`-char peer card dynamically on task handoffs is planned in [#142](https://github.com/lina-system/lina/issues/142).

## Background refiners

A single background task spawned by `lina-core serve` runs six one-shot refiners off the turn path (`next` -> model call without an open DB tx -> `store`), woken at startup, after turns, after `keep`, on 60-minute quiet-timer expiry, and by the 03:00 UTC nightly routine:

1. **Summary (`talk.summaries`):** keeps up to `72,000` chars of newest tail turns (at least one turn), summarizes older ended turn backlogs (`>= 72,000` chars on the regular pass, or any older backlog nightly) into leaf summaries, and merges 4 child summaries per parent depth. Inputs `< 1,500` chars store verbatim.
2. **Person (`crates/lina-core/src/memory/refine/person.rs`):** extracts and verifies facts in the owner's script once ended owner text reaches `1,500` chars or `>= 4` chars sit quiet for 60 minutes (or nightly backlog), deduplicating against `remember` lines. The extraction request lists the other agents the core serves by ID and display name. In `about`, `person` selects `person:owner`, including facts about people who share an agent's name. An exact ID selects that agent's shared page if the core still serves it. For agents with the reserved IDs `person` and `us`, `about` takes the object `{"agent":"person"}` or `{"agent":"us"}`. The string `us`, missing values and unknown IDs select `person:owner@<caller>`.
3. **Extract (`crates/lina-core/src/memory/refine/extract.rs`):** extracts `external`-grade facts from kept external messages in `talk.messages` (`source = 'messages'`) and live external channel rooms (`memory.channel_extract_next`) into `memory.add_line` / `memory.add_channel_line`.
4. **Promote (`crates/lina-core/src/memory/refine/promote.rs`, nightly):** `memory.confirm_repeated` requires independent sources in at least two different rooms for an `external` line. It rejects a candidate if its normalized text matches another source in full or shares a span of at least 40 consecutive characters with it. A separate model check compares the line with owner messages and external lines from other rooms (`memory.confirm_line`).
5. **Consolidate (`crates/lina-core/src/memory/refine/consolidate.rs`, nightly):** synthesizes `<= 6,000`-char `compiled_truth` (`memory.set_compiled`) for database-only pages without Brain markdown files. Nightly promote and consolidate each cap at 20 calls / 100k chars.
6. **Embed (`memory.embeddings`):** batches up to 32 unembedded rows (`<= 100k` chars, `24k` per row) to `LINA_EMBEDDING_MODEL` (`qwen3-embedding-8b` default, 1,024 dims, L2-normalized), verified by MD5 hash in `memory.put_vector`. Each request leaves an `index` row in `public.model_calls`.
