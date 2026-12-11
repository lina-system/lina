# Upgrading from `v0.0.1-alpha.1`: the domain names

The release after `v0.0.1-alpha.1` gives the store, the node program, the token header and some routes the
names of [ARCHITECTURE.md](../ARCHITECTURE.md) (store migrations `0204` to `0208`;
[services/store/renames.tsv](../services/store/renames.tsv) maps every store name). The server and its nodes change
together: nothing answers an old name. Follow the upgrade steps in [docs/install.md](install.md#upgrade), and do these
once with them:

1. **Stop the nodes, then the server.** Wait until no run is running, stop the service of each node (the program
   there is still `lina-runner`), then stop `lina-server`.
2. **Back up the store** (step 2 of [docs/install.md](install.md#upgrade)) and copy each node's `~/.lina-runner/state.json` aside.
3. **Compare every table's row count before and after.** `data report before-<version>.json` (step 2) holds each
   table's row count and a digest of its rows. After `migrate`, `data report after-<version>.json --before
   before-<version>.json` (step 4) compares each table with the one it became. Expect `verdict: changed` with no
   `changed:` line: every `missing table:` line is a table that migrations `0204` and `0205` drop on purpose
   (`ctx.*` and the tables no code read; the two migration files list them), `missing columns: memory.pages
   (root_id)` is the one column `0205` drops, `public.settings` is listed as
   `rewritten by a migration` with its row count as before (the key `devices.workers` is now `devices.nodes`), and
   `public.schema_migrations` gains one row per new migration. A `changed:` line, or a missing table that those two
   migrations do not name, means stop and restore.
4. **Check a live chat.** Start `lina-server`, open the web app, see that earlier conversations are there, send a
   message and get the answer, and do the same through each connected channel. A client of your own must send the
   token as `X-Lina-Token` (`X-Hermes-Session-Token` now gets `401`) and call `/api/lina/goals/items`,
   `/api/lina/settings` and `/api/lina/nodes` where it called `/api/lina/work/items`, `/api/lina/work/settings`
   and `/api/lina/devices`.
5. **Upgrade each node.** Install `lina-node` and change the service to run `lina-node run`: with the folder it
   named before, or with none, and then `lina-node` moves `~/.lina-runner` to `~/.lina-node` on its first start.
   The node is back when `GET /api/lina/nodes` shows it seen again.
