# The events socket

`GET /api/lina/events` is the WebSocket of `ChangeMessage` in [`docs/api/board-client.yaml`](../api/board-client.yaml).
It takes the token in `X-Hermes-Session-Token` or as `?token=`, because a browser cannot set a header on a
WebSocket; without it the request is answered `401 unauthorized` before the upgrade. The talk paths do not take
`?token=`.

The cursor is the `seq` of the last event the socket was sent, in decimal. With no `since`, the first message is a
batch at the last `seq` with no events. With a `since` the core can read, it is the events after it, in order. Any
other `since`, such as a number above the last `seq` or a cursor kept from the Python server, gets one resync at the
last `seq`, and the stream goes on from there. After that a socket gets a batch whenever events were appended, at
most every 300 ms, and an empty batch at its cursor after 3 s with nothing to send.

The core appends one event to `memory.events` (migration `0037_core_events.sql`) in the transaction that ends a turn
as `complete` or `failed`, or as `interrupted` by a stop: `{source: "talk", kind: "message", id: <agent>}`. It serves talk changes only. The table
has no `agent_id`, because the owner's app reads every agent's changes; `lina_app` can read and add rows but not
change or remove them.
