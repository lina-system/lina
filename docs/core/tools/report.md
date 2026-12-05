# `report`

`report` takes `title`, `summary` (one line of at most 280 characters), `body` (markdown) and `line`, what the person
must do with the report. It calls `report_save` ([point.md](../point.md)) in the turn's conversation as the turn's
agent, and sends the pointing message as one more `message.started` and `assistant.completed` of the turn's stream;
the model gets the report's id. A stop while it runs stores the `outcome_unknown` result for the call.

While the call's arguments are still arriving, the turn's stream sends `report.card`
([talk-client.yaml](../../api/talk-client.yaml)). `call_id` names the call. `title` and `line` are the text of those
fields so far, and empty until each has begun. The first frame goes out once the call's id and name are known, before
`tool.started`. A later frame with the same `call_id` replaces the title and the line. The body and the summary are
not on it, and nothing is stored for it. `report_save` still runs only when the call finishes. The pointing
`message.started` carries the same `call_id` and replaces the card. A call the core discards, and then asks again, sends `tool.failed` for that `call_id` before
`tool.started`, which drops the card. A duplicate `report` call that is not run, a call a hook blocks, a call the core answers without
running, and a call a steer keeps from starting, send `tool.failed` for that `call_id` too. A stream that ends first, or a
turn that fails or is stopped before `report` returns, stores no report.

A goal's session has it too: it is how the session writes its finish report in its own words
([goal.md](../goal.md#what-the-person-sees)). A report written in a goal's conversation belongs to that goal, read in
the same transaction, so `GET /api/lina/reports?item=<goal>` lists it. A report in the person's conversation belongs
to no item.
