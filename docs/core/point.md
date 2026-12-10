# Messages that point

`talk.messages.native.ref` (`{kind: item|report, id}`, unique index `messages_one_card` via `0041_pointing_messages.sql`) links an empty-content `source = 'core'` row (`uid = core:<agent>:<hex>`) to a work item or report, excluded from model requests. `native.asked_in` (`card_asked_in`) places question cards on the turn that asked ([questions.md](questions.md#the-card--answer)).

`crates/lina-core/src/talk/point.rs` writes them:
- `card(conversation, item)`: idempotent card insert for `goal_open` (turn conversation, [goal.md](goal.md#telling-the-end--what-the-person-sees)) and `todo_open` / goal to-dos (app conversation via `talk` event).
- `report_save`: atomically inserts `goals.reports`, `goals.report_versions`, pointing card (`message.started` carries `call_id`), and `reports`/`talk` events; called only by the [`report` tool](tools.md#report) ([reports.md](reports.md)).
