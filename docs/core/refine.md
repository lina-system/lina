# Refine

Background refinement runs off the turn path on a single task spawned by `lina-core serve`, woken at start, after turns, after `keep`, on quiet-timer expiry (4..1,500 chars quiet for 60m), and by the 03:00 UTC `nightly` routine. Each refiner runs statelessly via `next` (`Store::scoped`) -> model call (no open DB tx) -> `store` (`Store::scoped`).

## The six refiners

- **Summary refiner** (`talk.summaries`): leaves summarize >= 72,000-char ended turn backlogs (preserving >= 1 newest tail turn); nodes merge 4 child summaries at depth `d` into `d+1`. Inputs `< 1,500` chars store verbatim; model failures fall back to 1,500+1,500 char head/tail truncation.
- **Person refiner** ([pages.md#the-person-refiner](pages.md#the-person-refiner)): extracts and verifies explicit facts (`person` / `us`) into `memory.lines` in the person's message script, filtering secrets and avoiding duplicates of `remember` (`Already kept:`).
- **The extract refiner** (`crates/lina-core/src/memory/refine/extract.rs`): reads `talk.messages` (`source = 'messages'`) above mark `('extract', '*', id)` then live channel messages via `memory.channel_extract_next`, asking for `{"who","when","what","source_id"}` (no > 40-char verbatim copy, <= 3 tries, 24k context fallback), and inserts `external` lines via `memory.add_line` / `memory.add_channel_line`.
- **The promote refiner** (`crates/lina-core/src/memory/refine/promote.rs`, nightly): confirms `external` lines using `memory.confirm_repeated` (independent room sources) plus model confirmation against up to 10 owner messages / 30 lines.
- **The consolidate refiner** (`crates/lina-core/src/memory/refine/consolidate.rs`, nightly): synthesizes `<= 6,000`-char `compiled_truth` (`memory.set_compiled`) for row-only pages with shown non-replaced `current`/`contested` lines (pages with Desk files keep file truth). Clears empty pages without a model call. Nightly promote & consolidate each cap at 20 calls / 100k chars using digest marks in `memory.refine_marks`.
- **The embed refiner** (`memory.embeddings`): batches up to 32 unembedded rows (<= 100k chars, 24k per row) to `LINA_EMBEDDING_MODEL` (`qwen3-embedding-8b` default, 1,024 dims, L2-normalized), verified by md5 hash on `memory.put_vector` and validated with a startup probe.

## Tables (`0068_memory_summaries.sql`, `0166_refine_passed.sql`)

`talk.summaries` (agent RLS, non-overlapping exclusion constraint, trigger-propagated minimum message grade, cascade delete on message delete), `memory.refine_marks` (cursor/digest marks), and `memory.refine_passed` (skipped over-limit/unreadable items).
