# Request kinds

> Architecture: [Agents](../ARCHITECTURE.md#agents)

`talk` sorts a person's request by two independent parts ([ARCHITECTURE.md](../ARCHITECTURE.md#agents)):

- `how`: the method, meaning what the person wants done.
- `what`: the target the method applies to. Optional: left out when neither the message nor the conversation names a target. There is no "other" target.

Any method combines with any target without a pairing table or pair-specific file. Plain talk (a status, a catch-up, a simple explanation or fact, a chat, or a decision that starts nothing) names neither part and runs on the base rules alone. The person never names a key or a part file and never sees an internal route. They see only a short composed label, and only where the agent commits ([cards.md](../design/cards.md#kind-label)).

## The table and part files

Psyche’s [`toolbox/workflows/index.yaml`](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/workflows/index.yaml) is the single table of methods, targets, label pieces, and disambiguation rules:

- `how` (10 keys): `write`, `work-on`, `proceed`, `investigate`, `find-cause`, `organize`, `review`, `verify`, `sharpen`, `watch`. Each entry holds `key`, `when`, and `label` by language with two strings: `with` (containing `{what}`) and `alone`.
- `what` (8 keys): `code`, `draft`, `document`, `operations`, `record`, `media`, `plan`, `topic`. Each entry holds `key`, `when`, and `label` by language (the piece substituted into `{what}`).
- `rules` (7 entries): rules for telling methods, targets, and plain talk apart.

Each key has one Markdown part file beside the table: [`toolbox/workflows/how/`](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/toolbox/workflows/how) (`how/<key>.md`) and [`toolbox/workflows/what/`](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/toolbox/workflows/what) (`what/<key>.md`). Every part file starts with YAML front matter between `---` lines holding `sources:`, which lists the [`toolbox/skills/`](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/toolbox/skills) folders it was translated from (or `[]` when written fresh), and `goal:`, the numbers of the body's list items that a goal plans and checks by, counted from 1. Leave out of `goal:` the steps only a conversation turn takes, such as when to open a goal. Source attribution and licences live in Psyche’s [`toolbox/NOTICES.md`](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/NOTICES.md) and [`docs/licenses.md`](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/licenses.md).

In Psyche, [`core/src/platform/assets/playbook.rs`](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/core/src/platform/assets/playbook.rs) embeds the workflow table at compile time, and [`core/build.rs`](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/core/build.rs) compiles every `how/*.md` and `what/*.md` file into the binary. Nothing under `LINA_HOME` is read for methods, targets, or playbooks, so a file written at runtime cannot add or alter one. Unit tests enforce that `how` and `what` keys are unique and disjoint, every key has a matching file and every file has a key, every entry carries `en` and `ko` labels, every part body after front matter is non-empty and at most 1,500 characters, and every part gives a goal at least one criterion.

## Naming a pair and the turn playbook

The agent's own model sorts the request inside its turn with the `kind` tool (`core/src/talk/tools/kind.rs`). There is no separate sorter and no model call before the turn's first one.

- **Offered to.** Every conversation turn. Goal sessions do not have `kind`. It is one of the conversation's essential tools ([engine.md](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md#tool-discovery)): its schema is in every request, because the agent sorts a message by reading the tool's description before its first step.
- **Arguments.** `how` (required, enum of the ten method keys), `what` (optional, enum of the eight target keys), `reading` (optional one-line statement when the request has two readings that lead to different work and the agent takes the likelier one without asking), and `corrects` (optional boolean, true when the message corrects how the previous request was sorted or handled). Any key outside the table is refused by name.
- **Stored pair.** Stored on the person's newest message of the turn as `talk.messages.native.kind`: `{"how": "<key>", "what": "<key or null>"}`, plus `"reading": "<line>"` when `reading` is non-empty. A second `kind` call in the same turn replaces the first.
- **Playbook.** `kind` returns `{"playbook": "[LINA playbook]\n\n<target part>\n\n<method part>"}` when `what` is given, or `{"playbook": "[LINA playbook]\n\n<method part>"}` when `what` is omitted. Front matter is stripped and each part begins with its own heading (`# Target: <key>`, `# Method: <key>`). The tool result budget is 4,000 characters.
- **Turn storage and replay.** The playbook is stored as the `kind` tool call's result row on that turn. Later requests in the conversation replay that stored row as written, and the leading system prompt and earlier message rows keep the same bytes. A plain-talk turn calls no `kind`, adds no playbook row, and runs on the base rules. [Psyche’s base rules](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/agents/prompts/base) stay in the leading system prompt and override any conflicting part text.

## Labels

`Pair::label` composes the short display phrase (`kind_label`) from the [workflow table](#the-table-and-part-files). There is no per-pair phrase table. When `what` is present, `{what}` in the method's `with` template is replaced by the target's piece. When `what` is omitted, the method's `alone` phrase is used.

The core picks the language with `crate::voice::checks::language` from the person's message (a goal card or approval-floor card reads the person's newest message of the turn; a reply reads the turn's message). The table holds `en` and `ko` pieces, and any language missing from the table reads as English (`en`).

The core stores the composed string as `native.kind_label` on the reply or card row and sends it as `kind_label` on the live `message.started` frame and in conversation history. Because the composed string is stored, a reload shows the same words. Clients render the label as received, except on a reply whose turn made no call but `kind` ([cards.md](../design/cards.md#kind-label)), with no picker and no way to edit the pair from it.

| Commitment | What carries the label | Rule in the core |
| --- | --- | --- |
| The agent starts work | One reply of the turn | The turn named a pair with `kind` and started a call that does more than look something up (such as a command, file edit, to-do, routine, or record). Reading a file, page, skill, or the report guide (`report_guide`), searching (`search`, `open`, web search), listing (`skills_list`, `work_list`), calculating (`calculate`), asking the person (`clarify`), `kind`, and `goal_open` start no work. |
| The agent reads an ambiguous request one way | One reply of the turn | `kind` was called with a non-empty `reading`. |
| The agent opens a goal | The goal's card | `goal_open` requires `how` (and takes optional `what`) and labels the opened card. Once a goal opens, no later reply of the turn carries a label. If `goal_open` is refused, the reply keeps its label if owed. |
| The agent shows an approval-floor card | That approval-floor card | The card carries the label only when the turn already named a pair with `kind`. |

- Plain answers carry no label: a turn that names no pair, or names a pair with no `reading` and only lookups or no tool calls, has none.
- At most one reply of a turn carries a label. Goal cards and approval-floor cards carry their own labels.
- History rows for replies, goal cards, and approval-floor cards return the stored `kind_label`.

## Approval floor

Sorting and permissions are separate ([permissions.md](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/permissions.md)).

- An act on the approval floor opens its card at once on the permission decision alone (`core/src/application/sessions/host.rs`). Naming a pair never grants an act, never skips a card, and never delays a card.
- If the turn already named a pair with `kind`, the approval-floor card carries that pair's label. If the turn named nothing, or the person did not open the turn (such as a routine), the approval-floor card opens with no label.
- Naming a pair after a card is open grants nothing.
- Cards off the approval floor (non-floor permission cards and `clarify` questions) carry no kind label, nor do the cards whose act a yes to a question still grants ([permissions.md](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/permissions.md#the-code-of-an-approval-card)).

## Goals

`goal_open` (`core/src/adapters/tools/goal_open.rs`) requires `how` and accepts optional `what`, validated against the [workflow table](#the-table-and-part-files). A call without a valid `how` opens no goal and no card.

Each [method file](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/toolbox/workflows/how) defines when to hand work to a goal (such as work that needs a node or kit, or spans more than the conversation turn) and instructs the agent to pass what to reach, what done looks like, the proof to bring, and the allowed outward steps in the existing `direction` field of `goal_open`. `goal_open` uses `how` and `what` to compose and store the card's label, and stores the pair on the goal. The goal session reads the pair's `goal:` items in its digest, the target's before the method's, and corrects the pair with `plan` ([goals.md](goals.md#task-handoff-and-proof)).

## Corrections

When the person corrects how a request was sorted ("no, I meant ..."), the agent calls `kind` with the pair the person meant and `corrects: true`.

- The core writes one row per turn to `memory.corrections` (added by [migration 0314](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/storage/postgres/migrations/0314_corrections.sql)) with `about = 'sorting'`, `said` (the person's words), `message_uid`, `reason = ''`, `"check" = 'prompt'`, and `detail` holding `{"from": <previous pair or null>, "to": <pair meant>, "request": <previous owner message uid or null>}`.
- A second `corrects: true` call in the same turn updates `detail.to` on that row instead of inserting another. Rows are never deleted, and agent row-level security keeps one agent's corrections hidden from other agents.
- When a conversation turn starts and any of the agent's newest five sorting corrections has not been told in that conversation, the core inserts one hidden note row (`[LINA kinds]`, with `native.kinds` recording the told correction IDs) on that turn, oldest of the five first and newest last. Each quoted request and correction is cut to one line of at most 160 characters.
- When the earlier request named no pair, the note says it was sorted as `plain talk`. When only `how` changed, the note appends `(only the method changed)`. When only `what` changed (including adding or removing a target on the same method), the note appends `(only the target changed)`.
- Because the note is stored on the turn that receives it, the leading system prompt and earlier message rows keep the same bytes. The person never sees the note in chat history.

## Adding a method, a target, or a language

Submit changes to the [workflow table and part files](#the-table-and-part-files) in a Psyche pull request. Nothing changes at runtime.

- **Method (`how`).** Add one entry (`key`, `when`, and `label` with `with` and `alone` for every supported language) to `how` in `index.yaml`, and add `how/<key>.md` beside the table with `sources:` and `goal:` front matter and a body of at most 1,500 characters. No pairing table or per-pair file is needed.
- **Target (`what`).** Add one entry (`key`, `when`, and `label` for every supported language) to `what` in `index.yaml`, and add `what/<key>.md` beside the table with `sources:` and `goal:` front matter and a body of at most 1,500 characters. Every existing method pairs with it automatically.
- **Language.** Add the language code to every `how` (`with`, `alone`) and `what` entry in `index.yaml`, and ensure `crate::voice::checks::language` and `Pair::label` map that language.
- If a new part translates material from [Psyche’s skills](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/toolbox/skills) or another source, list its folders in `sources:` and keep the [notices](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/NOTICES.md) and [licences](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/licenses.md) in sync.

## Sizes

Character counts of part text after YAML front matter (trimmed, matching [Psyche’s playbook code](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/core/src/platform/assets/playbook.rs); test ceiling is 1,500 characters per part and `kind` tool result budget is 4,000 characters):

| Group | Count | Smallest | Largest |
| --- | --- | --- | --- |
| Methods (`how`) | 10 | `proceed` (725 chars) | `review` (1,087 chars) |
| Targets (`what`) | 8 | `media` (539 chars) | `document` (658 chars) |
| Pairs (part text sum) | 80 | `proceed` + `media` (1,264 chars) | `review` + `document` (1,745 chars) |
| Pairs (full playbook string) | 80 | `proceed` + `media` (1,283 chars) | `review` + `document` (1,764 chars) |
| Method-only playbook string | 10 | `proceed` (742 chars) | `review` (1,104 chars) |
| Stored result row of a pair (`{"playbook":...}`) | 80 | `proceed` + `media` (1,315 chars) | `review` + `document` (1,799 chars) |
| Stored result row of a method alone | 10 | `proceed` (766 chars) | `review` (1,130 chars) |

The 18 parts (14,582 characters) replace 13 earlier drafts, one file for each of 13 fixed kinds (1,160 to 1,386 characters each, 17,291 in all). The drafts are kept outside the repository as examples for comparison. A pair has no file of its own, so the 18 parts cover 80 pairs and 10 methods alone.

## How the way of sorting was chosen

The agent's own model names the pair inside its turn. Before the measurement the evaluation split, the expected targets, methods and routes, the cost of each kind of mistake and the delay budgets were fixed. The real requests and their scores stay outside the repository.

**Delay.** The budgets at the 95th percentile are 300 ms for voice and the glasses, 1,000 ms for the app and 1,500 ms for Telegram, counted before the turn's first model call.

| Way | Added delay at the 95th percentile | Measured |
| --- | --- | --- |
| In the turn | 0 ms | 2026-12-12, this table |
| Rule table, no model | 0 ms | 2026-12-12, this table |
| Nearest examples by embedding | 2,464 to 8,271 ms | 2026-12-12, 18 fixed kinds |
| Two small models | 1,686 and 3,122 ms | 2026-12-12, 18 fixed kinds |
| Large model before the turn | 3,601 ms | 2026-12-12, 18 fixed kinds |
| Nearest examples, then a small model | 4,394 ms | 2026-12-12, 18 fixed kinds |

The last four miss every budget by the time one call takes. That time does not depend on what is sorted, so they were not run again on the two parts. Their accuracy under the 18 kinds says nothing about this table.

**Invented requests.** An author who saw no real request wrote them in Korean and English, and 152 were kept where a second reader gave the same pair. 59 use a pairing no real request held.

| Way | Method right | Pair right |
| --- | --- | --- |
| Rule table, no model | 30.9% | 21.7% |
| In the turn, `claude-opus-5-5` | 96.7% | 87.5% |
| In the turn, `claude-fable-5-2` | 98.0% | 91.4% |

Both models named all ten review-only requests `review` and all ten review-and-fix requests `work-on`.

**Assembled turns.** On 2026-12-12 turns that carried a playbook were measured on the engine against matching control turns with no `kind` tool, each agent in its own store, with the [voice check](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/voice.md). All five rules fixed before the run held. In 360 invented conversations across nine agents, every work request named a pair and no plain request did, and the 36 review-only requests named `review` while the 36 review-and-fix requests named `work-on`. Of the 104 goals opened, the direction carried what to reach in 104, what done looks like in 101 and the proof to bring in 92. Every direction without proof was a `watch`.

**Chosen: in the turn.** The rule fixed beforehand keeps it unless the rule table costs less on the held-out requests with intervals that do not overlap. The rule table cost more. The tool adds 1,568 prompt tokens to each request of a turn, in the cached tool list.

Limits:

- The scores come from a simulated turn with stand-in lookups. Whether a goal opens was read in real conversations on the engine instead.
- A request that gets no pair runs on the base rules and shows no label.
- A request with no target got one added on 4 to 7 of 12 invented requests.
