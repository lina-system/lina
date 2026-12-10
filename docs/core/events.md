# The events socket

`GET /api/lina/events` streams `ChangeMessage` ([`docs/api/board-client.yaml`](../api/board-client.yaml)). Authenticate via `X-Hermes-Session-Token` or a one-time `?ticket=` (`POST /api/lina/events/ticket`, 32 random bytes, 30s default or `--ticket-life <seconds>`). Missing/invalid tickets or `?token=` return `401` before upgrade; `--cors-origin` sets CORS for the socket and ticket route ([`lina-core serve`](README.md#lina-core-serve)).

`since` tracks `seq`: omitted sends an empty resync at head; known `seq` replays newer events in order; unknown/stale `seq` resyncs at head. Batches flush at most every 300 ms, with empty keepalives every 3 s.

`memory.events` (`0037_core_events.sql`, store notify on commit) records `talk` (`message`), `reports` (`created`), `work` ([work.md](work.md), [notices.md](notices.md#events), [pairing.md](pairing.md)), and `settings` (`revised` | `rolled_back`).
