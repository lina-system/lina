# Messages that point

Migration `0041_pointing_messages.sql` adds the unique index `messages_one_card` on `memory.messages` (lina#1364).

A message can point at one item of the work view or one report: `memory.messages.native` holds `ref` as `{kind:
item|report, id}`. A pointing message has no `turn_id`, so no model request includes it, and the history shows it
after the reply last stored when it was written; the card of a call that asked the person names the turn that asked
in `native.asked_in` (`card_asked_in`) and is shown in that turn's place ([questions.md](questions.md#the-card)). A
card is an assistant row with empty content and a `ref` to an
item; `messages_one_card` allows one for each item in a conversation. A pointing message is written with
`source = 'core'` and uid `core:<agent>:<hex>`: `lina store gc` collects only rows of source `agent`, and an agent
rename moves only the `agent:`, `heart:` and `honcho:` uids, so neither touches it, and it has no state.db that would
keep it.

Two functions of `crates/lina-core/src/point.rs` write them. `card(conversation, item)` inserts the card once.
`report_save` writes in one transaction the `reports.report` row, its `reports.report_version` row, the pointing
message, one `reports` event of kind `created` and one `talk` event. The report is read back as any other
([reports.md](reports.md)).

Three callers write a card, each in the transaction of its change: the `goal_open` tool, the goal's one card in the
turn's conversation ([goal.md](goal.md#what-the-person-sees)); the `todo_open` tool and the goal driver's to-dos, the
to-do's card in the agent's app conversation. No task gets a card, and nothing else writes one. Only the
[`report` tool](tools/report.md) calls `report_save`: the core writes no report of its own. A tool's pointing message
in the turn's own conversation streams once its commit is done, as one more `message.started` with `ref` and its
`assistant.completed` with no delta. The `message.started` of a report also carries `call_id` beside `message`, the
id of the `report` call. No turn sends the `report.card` frames that preview a report by that id yet ([#257](https://github.com/lina-system/lina/issues/257)). A to-do card that `todo_open`
writes from a goal's turn lands in the app conversation, not the turn's, and arrives there by its `talk` event.
