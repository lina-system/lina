# LINA design guide

Read this before you change anything a person sees. It says how LINA looks and where each rule lives. How LINA behaves is in the [UX laws](docs/design/ux-laws.md).

Values live in [tokens.json](docs/design/tokens.json). This file names tokens and never copies their values. If the two disagree, tokens.json is right and this file has a defect.

## Where to look

| You need | Read |
| --- | --- |
| A colour, size, space or duration | [tokens.json](docs/design/tokens.json), then `npm run tokens` in `apps/` |
| What no screen may break | [UX laws](docs/design/ux-laws.md) |
| What one screen does | Its file in the [feature map](apps/.agents/skills/verify-lina-app/features/README.md) |
| Cards, questions and approvals | [cards.md](docs/design/cards.md) |
| Messages and the composer | [chat.md](docs/design/chat.md) |
| The reference screens | [Prototype](docs/design/prototype/README.md) |
| How to make and prove a change | [Screen design skill](apps/.agents/skills/design-lina-ui/SKILL.md) |

## Character

LINA is a quiet place to work with several agents. Text comes first and faces stay small. A screen is calm because one colour marks what the person can do and everything else stays muted.

- The same thing uses the same part, value and word on every screen.
- A part follows the width of its place. A pane is never removed to make room for a part.
- Screens show data, names and real errors. No helper sentences, slogans, decorative badges or emoji.

## Brand

The `brand` group in tokens.json holds the colours of the brand guide. A screen names a role from the next section and never a brand colour.

| Brand colour | Where it goes |
| --- | --- |
| Ink | The symbol's body, the wordmark and `--label` |
| Wing | The wings of the logo, the same on every ground. Never in the interface |
| Cobalt | `--accent` and `--accent-fill` in light |
| Night | The dark page, `--bg` |
| Paper, Mist | `--bg` and `--sidebar` in light |
| Muted, Line | `--label-2` and `--separator` in light |

- Keep a quarter of the symbol's height clear on every side of the logo.
- At a height of 36 px or less use the small form of the LINA symbol. Never draw it under 18 px.
- Never stretch, recolour or tilt the logo, or close the gap between body and wings. The name is not written in Korean.

## Colour

Surfaces, lines and text carry the brand's slight blue and stay quiet enough that the accent is the only strong colour in a region. The accent is one cobalt.

| Meaning | Tokens |
| --- | --- |
| Page, side surfaces, raised card | `--bg`, `--bg-2`, `--raised` |
| Text, secondary text | `--label`, `--label-2` |
| The one main action | `--accent-fill` with `--on-accent` |
| Selection | `--flat-select` with `--flat-ink` |
| Link, progress under way, focus | `--accent`, `--accent-fill`, `--ring` |
| Finished | `--done` for a bare check; `--done-fill` with `--on-fill` behind one; `--done-soft` with `--done-text` for a label |
| Counts, defaults, icon boxes | `--fill` with `--label` or `--label-2` |
| Needs the person | `--warn-soft` with `--warn-text`; `--warning` for a bare word or icon |
| Failed or destructive | `--danger-soft` with `--red-text`; `--danger` for a bare word or icon; `--red-fill` with `--on-fill` for a button |
| Off or not set | `--off` |
| A kind of content, not a state | `--kind-purple` with `--kind-purple-soft`, `--kind-teal` |
| Agent faces | `--agent-0` to `--agent-5` |
| Decoration, field edge | `--separator`, `--field-line` |

- Accent never means done. Done is green, and a progress bar turns green only at the end.
- Colour never carries a meaning alone. Add a word, a shape or an icon.
- An agent keeps one colour everywhere, also when agents are added. It comes from the agent's id. Agents are rounded squares and people are circles.
- A new colour gets a light value, a dark value and a row in the contrast test in the same change.

## Type

| Role | Token |
| --- | --- |
| Time, count | `--t-meta` |
| Preview, sender, secondary | `--t-sub` |
| List title, menu, button | `--t-label` |
| Message, report, field | `--t-body` |
| Page heading | `--t-title` |
| Large heading on Desk, Feed or a report | `--t-display-sm` |
| First screen, empty screen | `--t-display-lg` |

The font is Pretendard, `--font-sans`. `--font-display` is Outfit, for Latin headlines and large figures. `--font-mono` is JetBrains Mono, for code, differences and logs. Weights are 400, 500 for list rows, 600 for emphasis and headings, and 700 for a pane's title. Numbers use tabular figures. Korean breaks between words, never inside one.

## Space, corners and depth

- Take spaces from 2, 4, 6, 8, 12, 16, 20, 24 and 32 px. Messages use 16 px between speakers, 8 px between related blocks and 4 px inside one answer.
- The gap inside a group is smaller than the gap between groups. Use space before a line, and a line before a box.
- Take corners from the `--r-*` tokens by role, never by size, because several roles share a step:
  - `--r-row`: list and tree rows, small labels
  - `--r-ctl`, `--r-block`: buttons, fields and segments; thumbnails and small blocks
  - `--r-box`, `--r-bubble`, `--r-item`, `--r-menu`, `--r-frame`: panels, tables and code; bubbles; item cards; menus; the window's frame
  - `--r-card`: cards in the chat and the composer
  - `--r-pill`: chips, switches and a card's buttons
- Take row and control heights from `--row`, `--row-dense`, `--row-tall` and `--control`.
- One raised card style, `--card-shadow`. No card inside a card, blur, gradient, glow or coloured edge on one side.

## Layout

| Pane | Width |
| --- | --- |
| Icon menu | `--rail-width` |
| Goal list | `--list`; `--list-narrow` in a narrow window; `--list-beside` next to a side panel; `--list-folded` when folded |
| Side panel | `--side` |
| Conversation | At most 760 px, centred in what is left |

- At 900 CSS px or less there is one pane at a time and Back replaces the pane beside it. The same work can be finished there.
- The heads of all panes share one height and one bottom line.
- Lists scroll on their own. The row that opened the current detail stays selected.

## Words

- Use the [state words](apps/.agents/skills/verify-lina-app/features/README.md#screen-state-words), one per state.
- A button names its effect. "Send", not "OK".
- An error says what happened in the person's words and offers one action. Codes stay behind details.
- Never show a model name, a raw command or an internal identifier in ordinary screens.

## Motion

Motion shows a cause: a press, an arrival or a change of state. Use `--motion-duration` for a change and `--motion-enter-duration` for an arrival. It never delays input, and it stops when the person asks for reduced motion.

## Access

- Text contrast is at least 4.5:1. Icons, field edges and focus are at least 3:1, in light and dark.
- A touch target is at least `--hit`. A pointer target is at least 24 by 24 px.
- Every action works from the keyboard with visible focus that nothing covers. Escape closes the top layer.
- Status that changes without focus is announced to screen readers.

## Do and do not

| Do | Do not |
| --- | --- |
| Extend an existing part | Draw a second version of it |
| Name a token | Write a hex value or a font in a screen |
| Fill one button in a region | Fill Approve, or two buttons side by side |
| Put the reason beside a recommendation | Explain a control with a sentence under it |
| Show an unread value as unknown | Show it as zero |

## What holds this guide

`npm run check:design` fails when the stylesheet drifts from tokens.json or when a screen writes a colour or font outside the listed exceptions. `npm test` also fails on low contrast and on a corner outside the tokens. The [UI QA](apps/.agents/skills/verify-lina-app/SKILL.md) run drives the screens. Spacing steps, one filled button per region and the wording rules have no check yet and are judged by eye.

When a check starts to enforce a rule, shorten the rule here. Keep this file under 200 lines.
