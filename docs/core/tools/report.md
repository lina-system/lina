# `report`

`report` takes `title`, `summary` (one line of at most 280 characters), `body` (markdown) and `line`, what the person
must do with the report. It calls `report_save` ([point.md](../point.md)) in the turn's conversation as the turn's
agent, and sends the pointing message as one more `message.started` and `assistant.completed` of the turn's stream;
the model gets the report's id. A stop while it runs stores the `outcome_unknown` result for the call.

No turn sends `report.card` yet; [#257](https://github.com/lina-system/lina/issues/257) streams it on the engine. The frame, which the app draws while a call's
arguments arrive, is in [talk-client.yaml](../../api/talk-client.yaml). `report_save` runs only when the call finishes,
and the pointing `message.started` carries the call's `call_id`. A turn that fails or is stopped before `report` returns
stores no report.

A goal's session has it too: it is how the session writes its finish report in its own words
([goal.md](../goal.md#what-the-person-sees)). A report written in a goal's conversation belongs to that goal, read in
the same transaction, so `GET /api/lina/reports?item=<goal>` lists it. A report in the person's conversation belongs
to no item.
