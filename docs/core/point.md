# Messages that point

Migration `0041_pointing_messages.sql` adds the unique index `messages_one_card` on `memory.messages` (lina#1364).

A message can point at one item of the work view or one report: `memory.messages.native` holds `ref` as `{kind:
item|report, id}`. A pointing message has no `turn_id`, so no model request includes it, and the history shows it
after the reply last stored when it was written. A card is an assistant row with empty content and a `ref` to an
item; `messages_one_card` allows one for each item in a conversation. A pointing message is written with
`source = 'core'` and uid `core:<agent>:<hex>`: `lina store gc` collects only rows of source `agent`, and an agent
rename moves only the `agent:`, `heart:` and `honcho:` uids, so neither touches it, and it has no state.db that would
keep it.

Two functions of `crates/lina-core/src/point.rs` write them. `card(conversation, item)` inserts the card once.
`report_save`, which the [`report` tool](tools.md#report) calls, writes in one transaction the `reports.report` row,
its `reports.report_version` row, the pointing message, one `reports` event of kind `created` and one `talk` event.
The report is read back as any other ([reports.md](reports.md)).
