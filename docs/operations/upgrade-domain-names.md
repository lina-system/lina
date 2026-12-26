# Upgrading from `v0.0.1-alpha.1`: the domain names

The release after `v0.0.1-alpha.1` gives the store, the node program, the token header and some routes the
names of [ARCHITECTURE.md](../ARCHITECTURE.md) (store migrations `0204` to `0208`, `0212` and `0220`;
[storage/postgres/renames.tsv](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/storage/postgres/renames.tsv) maps every store name). The server and its nodes change
together: nothing answers an old name. Follow the upgrade steps in [docs/operations/install.md](install.md#upgrade), and do these
once with them:

1. **Stop the nodes, then the server.** Wait until no run is running, stop the service of each node (the program
   there is still `lina-runner`), then stop `lina-server`.
2. **Back up the store** (step 2 of [docs/operations/install.md](install.md#upgrade)) and copy each node's `~/.lina-runner/state.json` aside.
3. **Compare every table's row count before and after.** `data report before-<version>.json` (step 2) holds each
   table's row count and a digest of its rows. After `migrate`, `data report after-<version>.json --before
   before-<version>.json` (step 4) compares each table with the one it became. Expect `verdict: changed` with no
   `changed:` line: every `missing table:` line is a table that migrations `0204` and `0205` drop on purpose
   (`ctx.*` and the tables no code read; the two migration files list them), `missing columns: memory.pages
   (root_id)` is the one column `0205` drops, `public.settings` is listed as
   `rewritten by a migration` with its row count as before (the key `devices.workers` is now `devices.nodes`), so is
   `public.events` (`0212` gives the goals domain's events the source `goals` where they said `work`), and
   `public.schema_migrations` gains one row per new migration. A `changed:` line, or a missing table that those two
   migrations do not name, means stop and restore.
4. **Check a live chat.** Start `lina-server`, open the web app, see that earlier conversations are there, send a
   message and get the answer, and do the same through each connected channel. A client of your own must send the
   token as `X-Lina-Token` (`X-Hermes-Session-Token` now gets `401`) and call `/api/lina/goals/items`,
   `/api/lina/settings` and `/api/lina/nodes` where it called `/api/lina/work/items`, `/api/lina/work/settings`
   and `/api/lina/devices`. It reads `source: "goals"` where an event said `work`, reads a node's coding tools as
   `tools` where it read `runners`, and sends `{"tool": ...}` to `POST /api/lina/nodes/<name>/sign-in`, where `runner`
   now gets `400 renamed_field` (this release only). The errors
   `invalid_runner` and `unknown_runner` are `invalid_tool` and `unknown_tool`.
5. **See each agent's folder moved.** On its first start `lina-server` moves each `LINA_HOME/profiles/<agent>` to
   `LINA_HOME/agents/<agent>` and logs one line per agent. An `agents/<agent>` that already exists is never written
   over, and its `profiles/<agent>` stays where it was: compare the two and move what you need by hand. A skill
   written for this install that names `${HERMES_SKILL_DIR}` or `${HERMES_SESSION_ID}` names `${LINA_SKILL_DIR}` and
   `${LINA_SESSION_ID}` now.
6. **Upgrade each node.** Install `lina-node` and change the service to run `lina-node run`: with the folder it
   named before, or with none, and then `lina-node` moves `~/.lina-runner` to `~/.lina-node` on its first start.
   The node is back when `GET /api/lina/nodes` shows it seen again.
