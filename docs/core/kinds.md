# Request kinds

> Architecture: [Core domains](../../ARCHITECTURE.md#core-domains)

`talk` sorts a person's request by two independent parts ([ARCHITECTURE.md](../../ARCHITECTURE.md#core-domains)):

- `how`: the method, meaning what the person wants done.
- `what`: the target the method applies to. Optional: left out when neither the message nor the conversation names a target. There is no "other" target.

Any method combines with any target without a pairing table or pair-specific file. Plain talk (a status, a catch-up, a simple explanation or fact, a chat, or a decision that starts nothing) names neither part and runs on the base rules alone. The person never names a key or a part file and never sees an internal route. They see only a short composed label, and only where the agent commits ([cards.md](../design/cards.md#kind-label)).

## The table and part files

[`library/workflows/index.yaml`](../../library/workflows/index.yaml) is the single table of methods, targets, label pieces, and disambiguation rules:

- `how` (10 keys): `write`, `work-on`, `proceed`, `investigate`, `find-cause`, `organize`, `review`, `verify`, `sharpen`, `watch`. Each entry holds `key`, `when`, and `label` by language with two strings: `with` (containing `{what}`) and `alone`.
- `what` (8 keys): `code`, `draft`, `document`, `operations`, `record`, `media`, `plan`, `topic`. Each entry holds `key`, `when`, and `label` by language (the piece substituted into `{what}`).
- `rules` (7 entries): rules for telling methods, targets, and plain talk apart.

Each key has one Markdown part file beside the table: [`library/workflows/how/`](../../library/workflows/how/) (`how/<key>.md`) and [`library/workflows/what/`](../../library/workflows/what/) (`what/<key>.md`). Every part file starts with YAML front matter between `---` lines holding `sources:`, which lists the `library/skills/` folders it was translated from (or `[]` when written fresh). Source attribution and licences live in [`library/NOTICES.md`](../../library/NOTICES.md) and [`docs/licenses.md`](../licenses.md).

`crates/lina-core/src/talk/kinds.rs` embeds `library/workflows/index.yaml` at compile time, and `crates/lina-core/build.rs` compiles every `how/*.md` and `what/*.md` file into the binary. Nothing under `LINA_HOME` is read for methods, targets, or playbooks, so a file written at runtime cannot add or alter one. Unit tests enforce that `how` and `what` keys are unique and disjoint, every key has a matching file and every file has a key, every entry carries `en` and `ko` labels, and every part body after front matter is non-empty and at most 1,500 characters.

## Naming a pair and the turn playbook

The agent's own model sorts the request inside its turn with the `kind` tool (`crates/lina-core/src/tools/kind.rs`). There is no separate sorter and no model call before the turn's first one.

- **Offered to.** Every conversation turn. Goal sessions do not have `kind`. It is one of the conversation's essential tools ([engine.md](engine.md#tool-discovery)): its schema is in every request, because the agent sorts a message by reading the tool's description before its first step.
- **Arguments.** `how` (required, enum of the ten method keys), `what` (optional, enum of the eight target keys), `reading` (optional one-line statement when the request has two readings that lead to different work and the agent takes the likelier one without asking), and `corrects` (optional boolean, true when the message corrects how the previous request was sorted or handled). Any key outside the table is refused by name.
- **Stored pair.** Stored on the person's newest message of the turn as `talk.messages.native.kind`: `{"how": "<key>", "what": "<key or null>"}`, plus `"reading": "<line>"` when `reading` is non-empty. A second `kind` call in the same turn replaces the first.
- **Playbook.** `kind` returns `{"playbook": "[LINA playbook]\n\n<target part>\n\n<method part>"}` when `what` is given, or `{"playbook": "[LINA playbook]\n\n<method part>"}` when `what` is omitted. Front matter is stripped and each part begins with its own heading (`# Target: <key>`, `# Method: <key>`). The tool result budget is 4,000 characters.
- **Turn storage and replay.** The playbook is stored as the `kind` tool call's result row on that turn. Later requests in the conversation replay that stored row as written, and the leading system prompt and earlier message rows keep the same bytes. A plain-talk turn calls no `kind`, adds no playbook row, and runs on the base rules. Base rules in `library/base/` stay in the leading system prompt and override any conflicting part text.

## Labels

`Pair::label` composes the short display phrase (`kind_label`) from `library/workflows/index.yaml`. There is no per-pair phrase table. When `what` is present, `{what}` in the method's `with` template is replaced by the target's piece. When `what` is omitted, the method's `alone` phrase is used.

The core picks the language with `crate::voice::checks::language` from the person's message (a goal card or approval-floor card reads the person's newest message of the turn; a reply reads the turn's message). The table holds `en` and `ko` pieces, and any language missing from the table reads as English (`en`).

The core stores the composed string as `native.kind_label` on the reply or card row and sends it as `kind_label` on the live `message.started` frame and in conversation history. Because the composed string is stored, a reload shows the same words. Clients render the label as received, with no picker and no way to edit the pair from it.

| Commitment | What carries the label | Rule in the core |
| --- | --- | --- |
| The agent starts work | One reply of the turn | The turn named a pair with `kind` and started a call that does more than look something up (such as a command, file edit, to-do, routine, or record). Reading a file, page, or skill, searching (`search`, `open`, web search), listing (`skills_list`, `work_list`), asking the person (`clarify`), `kind`, and `goal_open` start no work. |
| The agent reads an ambiguous request one way | One reply of the turn | `kind` was called with a non-empty `reading`. |
| The agent opens a goal | The goal's card | `goal_open` requires `how` (and takes optional `what`) and labels the opened card. Once a goal opens, no later reply of the turn carries a label. If `goal_open` is refused, the reply keeps its label if owed. |
| The agent shows an approval-floor card | That approval-floor card | The card carries the label only when the turn already named a pair with `kind`. |

- Plain answers carry no label: a turn that names no pair, or names a pair with no `reading` and only lookups or no tool calls, has none.
- At most one reply of a turn carries a label. Goal cards and approval-floor cards carry their own labels.
- History rows for replies, goal cards, and approval-floor cards return the stored `kind_label`.

## Approval floor

Sorting and permissions are separate ([permissions.md](permissions.md)).

- An act on the approval floor opens its card at once on the permission decision alone (`crates/lina-core/src/host.rs`). Naming a pair never grants an act, never skips a card, and never delays a card.
- If the turn already named a pair with `kind`, the approval-floor card carries that pair's label. If the turn named nothing, or the person did not open the turn (such as a routine), the approval-floor card opens with no label.
- Naming a pair after a card is open grants nothing.
- Cards off the approval floor (non-floor permission cards and `clarify` questions) carry no kind label.

## Goals

`goal_open` (`crates/lina-core/src/tools/goal_open.rs`) requires `how` and accepts optional `what`, validated against `library/workflows/index.yaml`. A call without a valid `how` opens no goal and no card.

Each method file under `library/workflows/how/` defines when to hand work to a goal (such as work that needs a node or kit, or spans more than the conversation turn) and instructs the agent to pass what to reach, what done looks like, the proof to bring, and the allowed outward steps in the existing `direction` field of `goal_open`. Goals keep their existing schema; `goal_open` uses `how` and `what` to compose and store the card's label.

## Corrections

When the person corrects how a request was sorted ("no, I meant ..."), the agent calls `kind` with the pair the person meant and `corrects: true`.

- The core writes one row per turn to `memory.corrections` (added by `services/store/migrations/0234_corrections.sql`) with `about = 'sorting'`, `said` (the person's words), `message_uid`, `reason = ''`, `"check" = 'prompt'`, and `detail` holding `{"from": <previous pair or null>, "to": <pair meant>, "request": <previous owner message uid or null>}`.
- A second `corrects: true` call in the same turn updates `detail.to` on that row instead of inserting another. Rows are never deleted, and agent row-level security keeps one agent's corrections hidden from other agents.
- When a conversation turn starts and any of the agent's newest five sorting corrections has not been told in that conversation, the core inserts one hidden note row (`[LINA kinds]`, with `native.kinds` recording the told correction IDs) on that turn, oldest of the five first and newest last. Each quoted request and correction is cut to one line of at most 160 characters.
- When the earlier request named no pair, the note says it was sorted as `plain talk`. When only `how` changed, the note appends `(only the method changed)`. When only `what` changed (including adding or removing a target on the same method), the note appends `(only the target changed)`.
- Because the note is stored on the turn that receives it, the leading system prompt and earlier message rows keep the same bytes. The person never sees the note in chat history.

## Adding a method, a target, or a language

Every change to the table or part files is a normal pull request; nothing changes at runtime.

- **Method (`how`).** Add one entry (`key`, `when`, and `label` with `with` and `alone` for every supported language) to `how` in `library/workflows/index.yaml`, and add `library/workflows/how/<key>.md` with `sources:` front matter and a body of at most 1,500 characters. No pairing table or per-pair file is needed.
- **Target (`what`).** Add one entry (`key`, `when`, and `label` for every supported language) to `what` in `library/workflows/index.yaml`, and add `library/workflows/what/<key>.md` with `sources:` front matter and a body of at most 1,500 characters. Every existing method pairs with it automatically.
- **Language.** Add the language code to every `how` (`with`, `alone`) and `what` entry in `library/workflows/index.yaml`, and ensure `crate::voice::checks::language` and `Pair::label` map that language.
- If a new part translates material from `library/skills/` or another source, list its folders in `sources:` and keep `library/NOTICES.md` and `docs/licenses.md` in sync.

## Sizes

Character counts of part text after YAML front matter (trimmed, matching `crates/lina-core/src/talk/kinds.rs`; test ceiling is 1,500 characters per part and `kind` tool result budget is 4,000 characters):

| Group | Count | Smallest | Largest |
| --- | --- | --- | --- |
| Methods (`how`) | 10 | `proceed` (725 chars) | `review` (1,087 chars) |
| Targets (`what`) | 8 | `media` (539 chars) | `document` (658 chars) |
| Pairs (part text sum) | 80 | `proceed` + `media` (1,264 chars) | `review` + `document` (1,745 chars) |
| Pairs (full playbook string) | 80 | `proceed` + `media` (1,283 chars) | `review` + `document` (1,764 chars) |
| Method-only playbook string | 10 | `proceed` (742 chars) | `review` (1,104 chars) |

## Measured

The agent's own model names the pair inside its turn. That way was compared with a table of words and patterns, the one alternative that adds no delay, on labelled real requests kept outside the repository and on an invented set.

- **Real requests.** Two labellers from different model vendors labelled every request on both parts on their own (method agreement 76.8%, Cohen's kappa 0.707; target 77.1%, 0.675; the pair 70.3%, 0.639), and a person-led pass settled the rows where they differed. The split into development and held-out rows was fixed before anything was built. The tool's text and the rule table were built from development rows only and frozen before the 235 held-out rows were scored.
- **Invented requests.** An author who saw no real request wrote requests for the pairings, including pairings no real request held, in Korean and English. A second reader labelled them without the author's answers, and the 152 requests where both gave the same pair were kept.
- **Selection cost.** Per request: plain talk named as work costs 1, a request with steps left unnamed costs 2, a wrong method costs 1, a right method with a wrong target costs 0.5, and a right pair costs 0.

Held-out real requests (235; 143 need steps, 92 are plain talk):

| Way | Selection cost (95% interval) | Requests with steps named | Plain talk named | Named method right | Named pair right | Wrong method named | Added delay before the first model call |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Rule table, no model | 0.721 (0.63 to 0.81) | 73% | 26% | 34.9% | 20.2% | 35.7% of requests | 0 |
| In the turn, `claude-opus-5-5`, two passes | 0.591 and 0.611 (0.49 to 0.72) | 62% and 59% | 7% and 3% | 75.8% and 78.2% | 58.9% and 63.2% | 9.8% and 8.1% | 0 |
| In the turn, `claude-fable-5-2`, one pass | 0.291 (0.23 to 0.36) | 92% | 15% | 76.6% | 62.1% | 14.5% | 0 |

Invented requests (152; 129 need steps, 23 are plain talk):

| Way | Selection cost (95% interval) | Requests with steps named | Method right | Pair right |
| --- | --- | --- | --- | --- |
| Rule table, no model | 1.197 (1.06 to 1.33) | 46% | 30.9% | 21.7% |
| In the turn, `claude-opus-5-5` | 0.086 (0.05 to 0.13) | 99% | 96.7% | 87.5% |
| In the turn, `claude-fable-5-2` | 0.053 (0.03 to 0.08) | 100% | 98.0% | 91.4% |

- **Pairings no real request held.** Of 59 such invented requests, the pair is right on 52 and 53 and the method on 56 and 57. Of 38 with pairings real requests held, the pair is right on 34 and 37.
- **Review only against review and fix.** All ten review-only requests are named `review` and all ten review-and-fix requests are named `work-on`, with both models.
- **Budgets.** Nothing is called before the turn's first model call, so the delay budgets (95th percentile: voice 300 ms, glasses 300 ms, app 1,000 ms, Telegram 1,500 ms) hold by construction. The tool adds 1,568 prompt tokens to each request of a turn, in the cached tool list. `kind` is the only call of its step, which costs one more model round, on 0 to 5 of the 87 to 145 named turns.

**Chosen: in the turn.** The rule fixed before the run keeps the in-turn way unless the rule table's selection cost on the held-out rows is lower with intervals that do not overlap. It is higher. On the real requests the intervals of the rule table and `claude-opus-5-5` overlap, so selection cost alone does not separate the two there. The rule table names a wrong method on 36% of requests against 8% to 10%, and on the invented requests the two are far apart.

The sorters that call a model or an embedding before the turn were measured on 2026-12-12 against 18 fixed kinds, an earlier shape of this table, and were not run again: nearest examples by embedding (95th percentile 2,464 to 8,271 ms), two small models (1,686 and 3,122 ms), a large model (3,601 ms) and a cascade (4,394 ms) each broke every channel budget by the time one call takes, which does not depend on what is sorted. Those figures are not results for the two-part table.

Limits of the result:

- The labels come from models and one person-led pass. Two labellers agree on the pair for 70% of real requests, so pair accuracy between 60% and 70% on real requests is inside the labels' own noise.
- The in-turn rows are a simulated turn with the real base text and tool list and stand-in lookups, not the engine. The simulation stops at the agent's first question, so it does not show whether a goal opens: of 20 requests expected to become a goal, 16 to 20 are named and at most one opens a goal before the turn asks.
- The real requests are one person's, mostly Korean, and most are fragments of a conversation the simulation does not hold. On the 183 held-out requests where both labellers gave the same method the selection cost is 0.42 to 0.47 (`claude-opus-5-5`) and 0.18 (`claude-fable-5-2`); on the other 52 it is 1.1 to 1.2 and 0.67.
- About four in ten real requests that need steps get no pair from `claude-opus-5-5` in the simulation, mostly review requests and bare go-aheads that end in a question, and one in twelve from `claude-fable-5-2`. Those turns run on the base rules, as before this change. `claude-fable-5-2` names a pair on 15% of plain talk, which shows no label and starts nothing.
- A request with no target gets one added on 4 to 7 of 12 invented requests. `sharpen` with a target other than `plan` is not checked: the second reader gave `plan` each time, since the table counts the request itself as a plan.
