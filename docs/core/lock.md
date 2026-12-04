# One core for each store

At start `lina-core serve` takes the session-level advisory lock `hashtextextended('lina.core', 0)` on a connection
of its own, outside the pool. It tries for up to five seconds (`LOCK_WAIT` in `store.rs`): a core killed a moment ago
holds the lock until the store notices its connection is gone, and a supervisor that restarts it at once meets that
moment. If another core still holds it after that, the core exits with `another core holds this store`; when that
connection ends, the core exits too. A core that holds the lock then ends the process group of each terminal call left staged that recorded one
(`0067_core_recover_groups.sql`), when the group leader's start time is still that process or that process is already
gone, and leaves a reused process id alone. It does this before `memory.recover_turns()` (migration
`0036_core_recovery.sql`, replaced in `0040_core_tool_calls.sql` and `0064_core_recover_outcome.sql`), which ends every
turn left `queued` or `running` as `interrupted` and sets every tool call left `staged` to `unknown`: those belong to a
core that died, and their replies died with it. Each of those calls that may have had an effect gets the tool row
with the `outcome_unknown` error that a stop writes, so every later request tells the model it may have run and it is
not run again; a call that only reads gets no row and leaves later requests. An interrupted turn keeps the owner's
message and every round it had finished, so the next request carries them. The function runs with the rights of the role that ran `migrate`,
which must bypass row-level security to see every agent's turns, as the store's superuser does.

Two Python paths leave these rows alone. `lina store gc` (`collect_unreferenced`) never collects a row that has a
turn, and a profile rename (`move_agent_rows`) moves the rows of the profile's transcript and leaves the rows of a
core turn with their agent row.
