# Memory: subjects, views, briefing, and writes

Memory is keyed by **(subject, view)**: `subject` (`memory.pages.person`) is a participant mark (`owner`, `roster:<n>`, `agent:<id>`), `agent_id` scopes agent visibility (`*` shared or single agent), and `holder` scopes person/group visibility (`owner`, `roster:<n>`, `group:<n>`).

| Subject | Person's view | Agent's view |
| --- | --- | --- |
| The person | `person:<person>` | `person:<person>@<agent>` |
| External contact | `person:<other>` | none |
| An agent | `agent:<agent>` | `agent:<agent>@<agent>`, `agent:<other>@<agent>` |

## Who reads each cell

- **Agent rule (`lina_agent_rows`)**: rows belong to `<agent>` or `*` (`Store::scoped` sets `SET LOCAL lina.agent_id`).
- **Person rule (`public.lina_current_holders()`)**: restrictive policy on `holder` (`owner` fallback active until multi-person chat opens); `memory.search`, `memory.add_line`, `memory.person_page`, `memory.put_vector`, `memory.index`, and `talk.recover_turns` enforce both rules under owner rights.
- **Boundary**: private between people by default; line promotion into groups requires `brain.share_line` (not yet wired); writes inside `remember` and refiners inherit `holder` from the conversation and refuse cross-holder sources.

## The briefing

Every conversation and goal session renders:
1. Per-request **head**: calendar date, model, effort, person name (`prompt.rs`).
2. **Stored system prompt** (frozen at session creation, compaction, or cache pause; never re-rendered between warm turns):
   - Base text (`library/base/*.md`)
   - Briefing header + active `memory.standing_rules` (<= 4,000 chars)
   - Person card (`person:owner`, compiled from marked Desk `person` file + newest lines, <= 6,000 chars; duplicate marked files reported as data)
   - Relationship card (`person:owner@<agent>`, <= 2,000 chars)
   - Self card (`agent:<agent>`, planned `#1465`, <= 2,000 chars)
   - Agent identity + other agents list (`world.agent_list`) + persona + summary block (if compacted)
- Card-to-card handoffs (`plan`) attach a <= 2,000-char card of the handing/taking agent dynamically without invalidating the frozen prompt.
- Goals, todos, decisions, search hits, and timestamps stay out of the frozen briefing (`search` / `open` / `work_list` read them live).

## How facts are written

- **Background refiners (primary path)**: `person` refiner triggers at 1,500 owner chars or 60 quiet minutes (extract -> verify -> dedup against existing citations); `extract` stores external channel facts (`external` grade); `peer` refiner summarizes completed agent-to-agent tasks into `agent:<taker>@<hander>` (built specs in `refine.md`); nightly `consolidate` summarizes un-filed pages (`consolidate` skips pages with marked files).
- **Turn writes**: `remember(text, about?, replaces?, keeps?)` runs in owner turns only, pins source to the turn's latest user message, and refuses secrets or goal/routine writes.
- **Grades & invariants**: `owner`, `agent`, `external` (`external` stays out of cards until confirmed); no unverified agent note can mutate another agent's page, alter a persona, create standing rules, or cross `holder` boundaries.
