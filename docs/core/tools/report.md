# `report`

`report` takes `title`, `summary` (one line of at most 280 characters), `body` (markdown) and `line`, what the person
must do with the report. It calls `report_save` ([point.md](../point.md)) in the turn's conversation as the turn's
agent, and sends the pointing message as one more `message.started` and `assistant.completed` of the turn's stream;
the model gets the report's id. A stop while it runs stores the `outcome_unknown` result for the call.
