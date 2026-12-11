# Install and upgrade

## Install

These steps install a release on one Linux machine (x86_64 or arm64) from the archives on the
[releases page](https://github.com/lina-system/lina/releases), with no checkout of this repository. You need Docker
(for the database), `git`, and a Magpie model gateway: its address and a key. LINA requires a Magpie gateway because it
uses Magpie's quota, usage, and account endpoints and `<provider>/<id>` model names, not an arbitrary OpenAI-compatible
gateway.

1. Download `lina-core-<version>-linux-<arch>.tar.gz`, `lina-app-<version>.tar.gz` and `SHA256SUMS` from the release,
   and check them:

   ```sh
   sha256sum -c --ignore-missing SHA256SUMS
   gh attestation verify lina-core-<version>-linux-<arch>.tar.gz --repo lina-system/lina   # optional
   ```

2. Unpack `lina-server` binaries. It holds `lina-core`, `lina-node`, `lina-telegram`, the agent engine
   `lina-engine`, the library skills (`skills/`), the database's first-start script (`store/initdb`) and the licence
   files (`licenses/`).

   ```sh
   rm -rf ~/lina-server/skills && mkdir -p ~/lina-server && tar -xzf lina-core-<version>-linux-<arch>.tar.gz -C ~/lina-server --strip-components=1
   cd ~/lina-server && ./lina-core --version
   ```

3. Start the database: Postgres 15 with pgvector (or use [services/store/compose.yaml](../services/store/compose.yaml) with `PGDATA` inside `lina-server-pgdata`). The first-start script creates the app's login role, the schemas, and row-level security once on an empty volume. Pick two passwords.

   ```sh
   docker run -d --name lina-server-db --restart unless-stopped -p 127.0.0.1:54320:5432 \
     -e POSTGRES_USER=lina -e POSTGRES_DB=lina -e POSTGRES_PASSWORD=<owner password> \
     -e LINA_APP_PASSWORD=<app password> \
     -v lina-server-pgdata:/var/lib/postgresql/data -v ~/lina-server/store/initdb:/docker-entrypoint-initdb.d:ro \
     pgvector/pgvector:0.8.7-pg15-bookworm
   ```

4. Create the tables, the first agent, and yourself. The model is a `<provider>/<id>` name your Magpie gateway lists.

   ```sh
   export LINA_STORE_OWNER_DSN=postgres://lina:<owner password>@127.0.0.1:54320/lina
   export LINA_STORE_DSN=postgres://lina_app:<app password>@127.0.0.1:54320/lina
   ./lina-core migrate
   ./lina-core agent set lina --model <provider>/<id> --display-name LINA --timezone <your time zone>
   ./lina-core person set --lina-agent lina --name <your name>
   ```

5. Make the Forge repositories: one bare Git repository per repo (`inbox` for Desk intake, `brain` for Brain knowledge). Keep the bare repositories outside `$LINA_HOME/forge`
   (which `lina-core serve` clears on startup as its clone scratch folder). On one machine, two empty repositories will
   do:

   ```sh
   mkdir -p ~/lina-server/repos && for r in inbox brain; do git init -q --bare ~/lina-server/repos/$r.git; done
   ```

6. Start `lina-server` (or install [docs/systemd/lina-server.service](systemd/lina-server.service)). Keep
   `LINA_STORE_DSN` and `LINA_STORE_OWNER_DSN` from step 4 in the environment; `lina-core serve` requires both.
   Setting `LINA_HOME=~/lina-server` lets `lina-core` read the unpacked `skills/` folder directly with no copy step.
   `LINA_APP_TOKEN` is the token the LINA web app and your requests carry; keep it secret. `MAGPIE_BASE_URL` and
   `MAGPIE_API_KEY` are the Magpie gateway's address and key (the key is required even when the gateway takes none).
   `LINA_EMBEDDING_MODEL` must be an embedding model the gateway answers: `lina-core` tries it once at start, and when
   the gateway refuses it memory search stays off and it says so.

   ```sh
   export LINA_HOME=~/lina-server LINA_APP_TOKEN=$(openssl rand -hex 24)
   export MAGPIE_BASE_URL=<gateway url>/v1 MAGPIE_API_KEY=<key> LINA_EMBEDDING_MODEL=<embedding model>
   ./lina-core serve --listen 127.0.0.1:8642 --engine ~/lina-server/lina-engine --forge "file://$HOME/lina-server/repos/{repo}.git"
   ```

7. Talk to LINA. The answer streams back as server-sent events, and `GET` on the same address returns the
   conversation:

   ```sh
   curl -N -H "X-Lina-Token: $LINA_APP_TOKEN" -H 'content-type: application/json' \
     -H 'x-lina-client: web' \
     -d '{"parts":[{"type":"text","text":"Hello"}]}' http://127.0.0.1:8642/api/lina/agents/lina/talk
   ```

8. Serve the **LINA web app**. `lina-core` serves only `/api/lina`, so a web server serves the web app under `/app/` and passes `/api/lina` to `lina-core`, on one origin. With [Caddy](https://caddyserver.com), for example:

   ```sh
   mkdir -p ~/lina-server/www && tar -xzf lina-app-<version>.tar.gz -C ~/lina-server/www --strip-components=1
   cat > ~/lina-server/Caddyfile <<EOF
   :8080 {
     handle /api/lina/* {
       reverse_proxy 127.0.0.1:8642
     }
     handle_path /app/* {
       root * $HOME/lina-server/www/app
       try_files {path} /index.html
       file_server
     }
   }
   EOF
   caddy run --config ~/lina-server/Caddyfile
   ```

   Open `http://<this machine>:8080/app/`; the LINA web app asks for `LINA_APP_TOKEN` once. Changes from the app (settings,
   answers, to-dos) are taken only from your own devices: start `lina-core` with `--owner-login` and `--owner-devices` on
   a Tailscale network ([docs/core/README.md](core/README.md#owner-client-gate)).

## Upgrade

Manual upgrade steps for `lina-server` ([docs/core/storage.md](core/storage.md),
[docs/core/engine.md](core/engine.md#cut-over-a-database), [docs/core/README.md](core/README.md)). A shipped
upgrade command with automated rollback is tracked in #554.

1. Confirm no worker run or conversation turn is in flight: check registered nodes with
   `GET /api/lina/nodes` (read-only; it lists nodes and active runs, not chat turns), check open goals with
   `GET /api/lina/goals/items`, and wait until any active conversation turn settles. Then stop `lina-server` so no row
   is written during backup and migration.
2. Back up the database and Forge repositories with `LINA_STORE_OWNER_DSN` set, passing the instance's current `--forge`
   URL, and record a pre-upgrade data report (use a fresh filename each time; `data report` refuses to overwrite an
   existing file):

   ```sh
   ./lina-core storage backup <backup folder> --forge "file://$HOME/lina-server/repos/{repo}.git"
   ./lina-core data report before-<version>.json
   ```

   If an earlier `dev` install kept its bare repositories in `~/lina-server/forge` with `LINA_HOME=~/lina-server/home`,
   pass `--forge "file://$HOME/lina-server/forge/{repo}.git"` for the backup above first. Copy the current release
   binaries (`lina-core`, `lina-node`, `lina-telegram`, `lina-engine`), `skills/`, and `www/` aside before unpacking
   so you can switch back. Then move the bare repositories from `~/lina-server/forge/` to `~/lina-server/repos/`, move
   persistent state (`profiles/`, `mcp.json`, `mcp-tokens/`, `person/`, `artifacts/`, `desk/`) from
   `~/lina-server/home/` into `~/lina-server/`, and update `LINA_HOME=~/lina-server` and
   `--forge "file://$HOME/lina-server/repos/{repo}.git"` in your service unit or environment before restarting
   (`lina-core serve` clears `$LINA_HOME/forge` on startup).
3. Clear `~/lina-server/skills`, unpack the new `lina-core` archive into `~/lina-server` and the new `lina-app` archive
   into `~/lina-server/www`, apply pending migrations, and backfill session lines for any conversation that has none
   yet (`data lines` skips conversations that already have session lines; see
   [Cut over a database](core/engine.md#cut-over-a-database)):

   ```sh
   rm -rf ~/lina-server/skills && tar -xzf lina-core-<version>-linux-<arch>.tar.gz -C ~/lina-server --strip-components=1
   rm -rf ~/lina-server/www && mkdir -p ~/lina-server/www && tar -xzf lina-app-<version>.tar.gz -C ~/lina-server/www --strip-components=1
   ./lina-core migrate
   ./lina-core data lines
   ```

4. Compare the database before and after migration and check storage consistency:

   ```sh
   ./lina-core data report after-<version>.json --before before-<version>.json
   ./lina-core data read-back --engine ~/lina-server/lina-engine
   ./lina-core storage check --forge "file://$HOME/lina-server/repos/{repo}.git"
   ```

   `data report --before` exits `0` only on `only additions` (a reviewed drop migration such as `0204` lists its dropped
   tables under `missing`; verify any mismatch against `services/store/migrations/`). If a check fails unexpectedly, or
   if the new release does not serve as expected, follow [The way back](core/engine.md#the-way-back): stop
   `lina-core`, drop the database, restore `<backup folder>/<UTC date>/db.dump` with
   `pg_restore --create --dbname postgres <backup>` as the owner role (never pass `--no-owner`), run
   `./lina-core storage check --forge "file://$HOME/lina-server/repos/{repo}.git"`, put back the previous release
   binaries, `skills/`, and `www/`, and start the previous build. A dump taken before store migration `0204` names a
   database role that the migration drops: run `CREATE ROLE honcho NOLOGIN` in the database server before restoring it
   ([docs/store.md](store.md)). Otherwise start `lina-server` and upgrade `lina-node` and `lina-engine` on each
   node.

### Upgrading from `v0.0.1-alpha.1`

The release after `v0.0.1-alpha.1` gives the store, the node program, the token header and some routes the names of
[ARCHITECTURE.md](../ARCHITECTURE.md), and nothing answers an old name: the server and its nodes are upgraded together.
[docs/upgrade-domain-names.md](upgrade-domain-names.md) lists what to do once with the steps above: stop the
nodes, back up the store, compare every table's row count before and after, check a live chat, then upgrade each node.

### Moving an older install (`~/lina` and `lina-db`)

Earlier installs (such as `v0.0.1-alpha.1`) used `~/lina` (with `LINA_HOME=~/lina/home` and `~/lina/forge`) and a
database container and volume named `lina-db` (or `lina-store-pgdata` in `services/store/compose.yaml`), whereas new
installs use `~/lina-server` and `lina-server-pgdata`. Switching container or volume names without moving data creates
an empty database. Choose one path:

- **Keep existing paths and volume.** Keep using `~/lina` and attach your existing volume with the same method that
  created it: with `docker run`, keep `-v lina-db:/var/lib/postgresql/data`; if you started the store with
  `services/store/compose.yaml`, set `LINA_STORE_VOLUME=lina-store-pgdata`. Do not point `services/store/compose.yaml`
  at a `lina-db` volume created by `docker run`, because `compose.yaml` sets `PGDATA=/var/lib/postgresql/data/pgdata`
  and will initialize an empty cluster in that subfolder.
- **Move to `~/lina-server` and `lina-server-pgdata`.** Stop the old server, run
  `./lina-core storage backup <backup folder> --forge "file://$HOME/lina/forge/{repo}.git"`, and start the new Postgres
  container on `lina-server-pgdata`. On the new cluster, create the roles an older dump names and the first-start
  script does not make: `lina_refiner` for a dump taken before store migration `0205`, and `honcho` for one taken
  before `0204` ([docs/store.md](store.md)). Then drop the empty `lina` database, and restore `db.dump` as the
  owner role (never `--no-owner`):

  ```sh
  psql "postgres://lina:<owner password>@127.0.0.1:54320/postgres" -c "CREATE ROLE lina_refiner NOLOGIN;" # dumps before migration 0205
  psql "postgres://lina:<owner password>@127.0.0.1:54320/postgres" -c "CREATE ROLE honcho NOLOGIN;" # dumps before migration 0204
  psql "postgres://lina:<owner password>@127.0.0.1:54320/postgres" -c "DROP DATABASE lina;"
  pg_restore --create --dbname "postgres://lina:<owner password>@127.0.0.1:54320/postgres" <backup folder>/<UTC date>/db.dump
  ```

  Move the bare Forge repositories from `~/lina/forge/` into `~/lina-server/repos/`, move persistent state
  (`profiles/`, `mcp.json`, `mcp-tokens/`, `person/`, `artifacts/`, `desk/`) from `~/lina/home/` into `~/lina-server/`,
  and run Upgrade steps 2 to 4 (`data report`, unpack into `~/lina-server`, `migrate`, `data lines`,
  `data report --before`, `data read-back`, and `storage check`).

The core's other flags and variables (large files, secrets, push, channels) are in
[docs/core/README.md](core/README.md).
