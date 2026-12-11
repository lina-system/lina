# Memory, Brain, briefing, and refiners

The `memory` domain stores two layers ([ARCHITECTURE.md](../../ARCHITECTURE.md#work-knowledge-and-client-contract)):
- **Raw-memory layer:** conversation turns, external channel intake (`channel_*`), raw sources/spans, and agent-private memories in PostgreSQL.
- **Brain layer:** shared knowledge and compiled truths (`memory.pages`, `memory.lines`, `memory.line_sources`, `memory.aliases`) synced between the `brain` Forge Git repository (`*.md`) and database indexes, plus database-only person/relationship pages.

## Scopes, RLS, and trust grades

- **Agent scope (`agent_id`).** `Store::scoped` sets `SET LOCAL lina.agent_id`. Each agent reads shared `*` rows plus its own private `<agent>` rows. `lina_app` mutates pages and lines only through `SECURITY DEFINER` routines (`memory.page_for`, `memory.person_page`, `memory.add_line`, `memory.use_line`, `memory.add_channel_line`, `memory.remember_line`, `memory.write_line`, `memory.end_line`, `memory.contest_lines`, `memory.index`, `memory.confirm_line`, `memory.set_compiled`, `memory.confirm_repeated`).
- **Person/group isolation (`holder`).** Restrictive RLS (`public.lina_current_holders()`) isolates memories per person or group (`owner`, `roster:<n>`, `group:<n>`). Writes inherit `holder` from the conversation and refuse cross-holder sources.
- **Trust grades and lineage.** Lines carry trust grades `owner` > `agent` > `external`. `external` facts stay out of briefings until corroborated across independent sources or confirmed by the owner. Protected lines (`owner` grade or `in_file` from Forge markdown) cannot be overwritten by unilateral agent inference. Conflicting lines stay preserved as `contested` (`state`: `current | contested | replaced | ended`), audited in `memory.line_events`. Deleting a source message, channel message, or span cascades to remove dependent lines.
- **Brain Forge index (`crates/lina-core/src/memory/pages.rs`).** Polls `--forge` at startup and every 10s, indexing `*.md` changes on the `brain` repo via `memory.index`, keeping line IDs and sources stable for unchanged lines, treating untagged markdown bullets as `owner`-grade, and tracking head commits in `memory.refine_marks`.

## Frozen session briefing

Every conversation and goal session keeps a fixed leading prompt for prompt-cache hit rates:
1. **Per-turn head** (`prompt.rs`, dynamic): calendar date, model, effort, owner name.
2. **Stored system prompt** (frozen at session creation or compaction):
   - Base rules (`library/base/*.md`)
   - Active `memory.standing_rules` (`<= 4,000` chars)
   - Owner card (`person:owner`, compiled from marked Brain `person` file + newest lines, `<= 6,000` chars)
   - Relationship card (`person:owner@<agent>`, `<= 2,000` chars)
   - Agent identity, other agents (`world.agent_list`), persona, and compaction summary if compacted

Goals, to-dos, decisions, search hits, and timestamps stay out of the frozen briefing (`search`, `open`, and `work_list` read them live). Task handoffs attach a `<= 2,000`-char peer card dynamically without invalidating the frozen prompt.

## Background refiners

A single background task spawned by `lina-core serve` runs six one-shot refiners off the turn path (`next` -> model call without an open DB tx -> `store`), woken at startup, after turns, after `keep`, on 60-minute quiet-timer expiry, and by the 03:00 UTC nightly routine:

1. **Summary (`talk.summaries`):** summarizes `>= 72,000`-char ended turn backlogs into leaf summaries (keeping the newest tail turn) and merges 4 child summaries per parent depth. Inputs `< 1,500` chars store verbatim.
2. **Person (`crates/lina-core/src/memory/refine/person.rs`):** extracts and verifies explicit owner/relationship facts in the owner's script once ended owner text reaches `1,500` chars or `>= 4` chars sit quiet for 60 minutes (or nightly backlog), deduplicating against `remember` lines.
3. **Extract (`crates/lina-core/src/memory/refine/extract.rs`):** extracts `external`-grade facts from `talk.messages` and live external channel rooms (`memory.channel_extract_next`) into `memory.add_line` / `memory.add_channel_line`.
4. **Promote (`crates/lina-core/src/memory/refine/promote.rs`, nightly):** promotes corroborated `external` lines via `memory.confirm_repeated` and model verification against owner messages/lines.
5. **Consolidate (`crates/lina-core/src/memory/refine/consolidate.rs`, nightly):** synthesizes `<= 6,000`-char `compiled_truth` (`memory.set_compiled`) for database-only pages without Brain markdown files. Nightly promote and consolidate each cap at 20 calls / 100k chars.
6. **Embed (`memory.embeddings`):** batches up to 32 unembedded rows (`<= 100k` chars, `24k` per row) to `LINA_EMBEDDING_MODEL` (`qwen3-embedding-8b` default, 1,024 dims, L2-normalized), verified by MD5 hash in `memory.put_vector`.
