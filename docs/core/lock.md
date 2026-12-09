# One core for each store

`lina-core serve` holds session advisory lock `hashtextextended('lina.core', 0)` on a dedicated connection (`LOCK_WAIT = 5s` in `store.rs`; exits `another core holds this store` if busy or if the lock connection drops).

After acquiring the lock, `memory.recover_turns()` (`0036` / `0040` / `0064`, run with migrate-role privileges bypassing RLS) marks leftover `queued`/`running` turns `interrupted` and `staged` tool calls `unknown`, writing `outcome_unknown` tool rows only for mutating calls so later requests never re-run them.
