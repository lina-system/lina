# Paper drafts

[Design notes](../README.md) · [Later drafts](v01-future-ux.md) · [Screens and gaps](screens-and-gap.md)

LINA's early screen drafts live in three local Paper files. These pages record what the files held on 2026-12-28, so nobody has to open Paper to learn what was drawn. They hold no exported images or Paper links.

**A draft settles nothing.** The [canonical prototype](../prototype/README.md) decides how a screen looks, the [design guide](../../../DESIGN.md) and [UX laws](../ux-laws.md) decide what it must keep, and the [design cards](../../../.design-map/map.json) own acceptance criteria and open questions. The `paper-*` files in `.design-map/evidence/` record which drafts each card uses. Where a draft disagrees with them, they win. Names, dates and amounts in the drafts are invented.

## The three files

| Paper file | What it holds | Where that lives in this repository |
| --- | --- | --- |
| `LINA · 데스크톱 조립 예시` | 127 drawn screens: 7 later drafts (V01), 7 phone screens (M01) and 113 desktop screens (D01 to D16). D16 holds two proposals and a grid board. | [Later drafts](v01-future-ux.md), [screens and gaps](screens-and-gap.md), the [prototype](../prototype/README.md) and `apps/web/src/screens/` |
| LINA component library | 526 components and 192 tokens on 18 pages, 00 to 17 | See [component pages](#component-pages) |
| Brand guide | Four boards: LINA, Lina OS, Psyche System and the Lina apps (Helper, Remote, Node). Symbols, wordmarks, app icons, proportions and 8 color tokens. | [Colors](../../../DESIGN.md), `apps/web/src/brand/` and the final logo work in [#2720](https://github.com/lina-system/lina/issues/2720). Psyche's own brand belongs to [Psyche](https://github.com/thisisjun786/psyche). |

## Component pages

The library sorts its pages into three tiers. Only the first two describe LINA.

| Tier | Pages | Repository counterpart |
| --- | --- | --- |
| Core | 01 basic controls, 02 navigation and window frame, 03 conversation and feed, 04 agents, 05 memory and knowledge, 06 state, connection and errors | `apps/web/src/ui/`, `apps/web/src/kit/`, [cards](../cards.md), [chat window](../chat.md). Memory and knowledge has no screen in the app. |
| Extended | 07 input, 08 choice and dates, 09 feedback and overlays, 10 lists, cards and figures, 11 documents, tables and artifacts, 12 schedule and work, 13 account and settings | `apps/web/src/ui/`, `apps/web/src/report/`, `apps/web/src/views/`, `apps/web/src/screens/settings/` |
| Reference | 14 charts, 15 media, 16 SaaS, billing and teams, 17 general chatbot and IDE | None. Kept in Paper as reference and outside LINA's screens. |

The library's 192 tokens are not a source. Change shared values in [tokens.json](../tokens.json) only.

## Use a draft

1. Find the screen in [screens and gaps](screens-and-gap.md) or [later drafts](v01-future-ux.md) and read its verdict.
2. Open the linked issue or card. If there is none, the idea has no owner yet: raise it there, not here.
3. Draw the agreed result in the [prototype](../prototype/README.md), then port it to the app.
