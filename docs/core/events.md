# Event stream (`events`)

> Architecture: [Shared contracts](../ARCHITECTURE.md#shared-contracts)

See also [Shared core platform](README.md#shared-core-platform). Committed state changes append to `public.events` under the transaction advisory lock `public.events` with monotonically increasing `seq` values (`core/src/platform/events.rs`), and stream to clients over the `/api/lina/events` WebSocket using the `ChangeMessage` contract in [platform.yaml](../../contracts/openapi/platform.yaml). A transaction that needs both this lock and a row of `talk.conversations` takes the lock first, then the row. One path does not yet: when a turn fails with a dispatched call that has no stored result, `talk.settle_turn_calls` can add a session line, which locks the row, before the turn's event takes this lock. Every forget takes `talk.forget_quoted_results`, the messages it names in ascending `message_id`, this lock, then [the memory graph's lock](../store.md) and the rest. Any other transaction that needs `talk.forget_quoted_results` takes it before this lock too. One kind of row stays inside the core: `('settings', 'ordered', path)` keeps the time of [an order from chat that changed nothing](goals.md#outgoing-notifications-and-pacing). Its `at` is the time of the order.

## Sync cursor and resync

- Each frame carries a cursor formatted as `<boot>.<seq>`, where `<boot>` is generated in memory on every `lina-core serve` start and is followed by the rights of the device: `-owner` for an owner device ([owner-client gate](README.md#owner-client-gate)), the number of its failed lookups if there were any, or `-unknown` while the lookup fails. Clients keep the cursor as it is and do not read it.
- A client connecting without a cursor receives an empty batch with the current cursor.
- A client whose cursor matches the current `<boot>` and trails by at most 500 events receives the missed `ChangeEvent` rows in `seq` order.
- A client with an unknown boot, malformed cursor, or gap above 500 events receives `{"cursor": "...", "resync": true}` and reloads its snapshots.
- A device that became an owner device, or stopped being one, gets the same `resync`, so what it may do with its cards (`todo.accepts`, `todo.reopen`) follows without a reload (lina#1770). A new connection compares its cursor. A connection that stays open is checked again every 15 seconds with one `tailscale whois`; with no owner devices set nothing is run.
- A device whose lookup failed gets the same `resync` at the first check that works, because what it read meanwhile kept its cards closed. Failures count per address until the core restarts. A failed check itself sends nothing. While a lookup hangs, the first frame and each check wait up to 5 seconds.

## Talk message changes and out-of-window references

- A person's message that starts a turn of its own gets `('talk', 'message', agent_id)` right after the transaction that stored it (`events::announce`), so another client shows it while the turn waits and runs. The turn's end appends the next one. The early event is best effort: it has a transaction of its own that no turn waits for, only one such transaction is open at a time, and when it fails or the core stops before it, the message shows with the turn's end.
- A message steered into a running turn and the message that carries a to-do's answer have no event of their own. They show with that turn's end.
- When an owner or agent conversation row changes in `talk.messages` (`content` edited, `forgotten_at` transitioned from `NULL` to non-`NULL`, or row deleted for `source IN ('agent', 'core')`), the `talk.messages_emit_event()` trigger appends `('talk', 'message', agent_id)` to `public.events` under the same advisory lock.
- Queued message edit holds, saves, and cancels (`talk/queued_edit.rs`) also append `('talk', 'message', agent_id)` in the committing transaction.
- Clients following `/api/lina/events` re-read their windowed `GET /api/lina/agents/{agent}/talk?limit=...` page on a `talk` event so edits and forgets/deletes to messages in `references` (defined in [talk.md](talk.md#turn-lifecycle-steering-compaction-and-crash-recovery)) stay in sync without per-message follow-up fetches.
