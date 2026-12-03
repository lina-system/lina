# `report`

`report` takes `title`, `summary` (one line of at most 280 characters), `body` (markdown) and `line`, what the person
must do with the report. It calls `report_save` ([point.md](../point.md)) in the turn's conversation as the turn's
agent, and sends the pointing message as one more `message.started` and `assistant.completed` of the turn's stream;
the model gets the report's id. A stop while it runs stores the `outcome_unknown` result for the call.

A goal's session has it too: it is how the session writes its finish report in its own words
([goal.md](../goal.md#what-the-person-sees)). A report written in a goal's conversation belongs to that goal, read in
the same transaction, so `GET /api/lina/reports?item=<goal>` lists it. A report in the person's conversation belongs
to no item.
