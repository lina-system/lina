# The events socket

`GET /api/lina/events` is the WebSocket of `ChangeMessage` in [`docs/api/board-client.yaml`](../api/board-client.yaml).
It takes the token in `X-Hermes-Session-Token`, or a one-time ticket as `?ticket=`. A browser cannot set a header
on a WebSocket, so it calls `POST /api/lina/events/ticket` with the token and gets `{ticket, expires_in}`. The
ticket is 32 random bytes. It works once and lasts 30 seconds, or the number of seconds
`lina-core serve --ticket-life <seconds>` names. A used, expired or unknown ticket, a missing credential, or
`?token=` is answered `401 unauthorized` before the upgrade.
The talk paths do not take `?ticket=` or `?token=`.
`--cors-origin <origin>` answers CORS for this socket and `POST /api/lina/events/ticket`
([`lina-core serve`](README.md#lina-core-serve)).

The cursor is the `seq` of the last event the socket was sent, in decimal. With no `since`, the first message is a
batch at the last `seq` with no events. With a `since` the core can read, it is the events after it, in order. Any
other `since`, such as a number above the last `seq` or a cursor kept from the Python server, gets one resync at the
last `seq`, and the stream goes on from there. After that a socket gets a batch whenever events were appended, at
most every 300 ms, and an empty batch at its cursor after 3 s with nothing to send.

The core appends one event to `memory.events` (migration `0037_core_events.sql`) in the transaction that ends a turn
as `complete` or `failed`, or as `interrupted` by a stop, and in the one that writes a pointing message
([point.md](point.md)): `{source: "talk", kind: "message", id: <agent>}`. A report adds
`{source: "reports", kind: "created", id: <the report>}`. Each function of the work record appends a `work` event
([work.md](work.md)), a notice's of kind `notice` ([notices.md](notices.md#events)), a pairing's of kind `pairing`
with the pairing's id ([pairing.md](pairing.md)).
A settings write appends `{source: "settings", kind: "revised" | "rolled_back", id: "r<rev>"}`
in the transaction of the new revision, and none when it changes nothing ([settings.md](settings.md)). The store
wakes every socket after each commit, so no write path can forget to; a wake with nothing new costs one indexed read.
The table has no `agent_id`, because the owner's app reads every agent's changes; `lina_app` can read and add rows but
not change or remove them.
