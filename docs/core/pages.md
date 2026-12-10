# Memory pages

Wiki pages and lines in schema `memory` (`pages`, `lines`, `line_sources`, `aliases`): file-backed Desk pages (`brain` forge repo, always shared `*`) and database-only person pages (`agent_id` `'*'` shared or `<agent>` private).

## Private and shared pages

- Row security lets each agent read `*` pages/lines plus its own; `lina_app` reads `pages`, `lines`, and `line_sources` and mutates only through SECURITY DEFINER routines (`memory.page_for`, `memory.person_page`, `memory.add_line`, `memory.use_line`, `memory.add_channel_line`, `memory.remember_line`, `memory.write_line`, `memory.end_line`, `memory.contest_lines`, `memory.index`, `memory.confirm_line`, `memory.set_compiled`, `memory.confirm_repeated`).
- Deleting a source message/channel message/span cascades and deletes dependent lines. `grade` never exceeds `agent`; protected (`owner` or `in_file`) lines refuse mutation without owner sources (`owner_line`).

## Finding a page & line states (`0191`, `0197`)

- `memory.page_for(kind, name, codes, private, make)` resolves by exact scheme:value code -> folded title -> folded alias (refusing cross-code conflicts).
- Line `state`: `current | contested | replaced | ended` (`current`/`contested` are shown in cards, search, and consolidation; `open` shows all states; `replaced`/`ended` clear row-only `compiled_truth` and consolidate marks). `memory.write_line` returns `missing | closed | refused | repeated | similar (>= 0.8 terms) | added`. `memory.line_events` audits transitions.

## The index (`crates/lina-core/src/memory/pages.rs`)

Runs at start and every 10s against `--forge`: indexes `*.md` head changes (`memory.index`), syncs `marked_person` (`frontmatter.person`), keeps file-line IDs/sources stable for unchanged lines, treats non-tagged bullets as `owner`, and tracks head commit in `memory.refine_marks`.

## The person refiner

`crates/lina-core/src/memory/refine/person.rs` extracts & verifies facts (`person` / `us`, in the user message's script) when ended owner text reaches 1,500 chars or >= 4 chars sit quiet for 60 minutes (or any backlog in nightly batch), storing via `memory.add_line` with `('person', <conv>, <turn>)` marks.

## Tables (`0077`, `0136`, `0172`, `0195`, `0197`)

`memory.pages` (`codes`, `marked_person`, `roster_person`, `compiled_truth`), `memory.lines` (`state`, `use_state`, `in_file`, `confirmed_by`), `memory.line_sources` (`span_id`), `memory.line_channel_sources`, and `memory.aliases`.
