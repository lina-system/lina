<p align="center">
  <img src="app/public/icons/icon-512.png" alt="LINA" width="84">
</p>

<h1 align="center">LINA</h1>

<p align="center">
  <b>Lifelong Intelligent Navigator &amp; Ally</b><br>
  Your world. One connected mind.
</p>

<p align="center">
  <a href="https://github.com/lina-system/lina/actions/workflows/ci.yml"><img src="https://github.com/lina-system/lina/actions/workflows/ci.yml/badge.svg?branch=dev" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-blue.svg" alt="License: AGPL-3.0"></a>
  <a href="https://github.com/lina-system/lina/issues/1"><img src="https://img.shields.io/badge/status-alpha-amber.svg" alt="Status: Alpha"></a>
</p>

<p align="center">
  <a href="MANIFESTO.md">Manifesto</a> ·
  <a href="MANIFESTO.ko.md">선언문 (한국어)</a> ·
  <a href="#architecture">Architecture</a> ·
  <a href="#install">Install</a> ·
  <a href="https://github.com/lina-system/lina/issues/1">Roadmap</a>
</p>

> [!WARNING]
> **Alpha: under active development.** LINA does not yet work reliably end to end for daily use. Expect breaking changes, unfinished flows, and rough edges while core milestones land on the [Roadmap (#1)](https://github.com/lina-system/lina/issues/1).

Personal agents that carry conversation, experience, and work through to verified outcomes. LINA is more than a single agent: inside it are agents with different names and voices that share one memory, turn conversations into goals, pick their own tools, and deliver proof rather than progress reports.

- **Many voices, one shared memory.** Distinct agents build their own relationship with you while sharing one history across conversations and devices, isolated where needed by database row-level security.
- **Legwork with proof.** Agents break goals into tasks, pick the tools and playbooks, coordinate workers across machines, and call nothing done until verified.
- **Approval only where it counts.** Routine steps run without nagging. Actions that affect the outside, cost money, or cannot be undone ask first. Silence is never taken for consent.
- **Outlives any device or model.** Decisions, files, and versions endure in the store and Git forge (`Desk`). Swap machines or upgrade the thinking model while keeping your memory intact.

## Architecture

LINA is organized into three parts: the **LINA web app** ([`app/`](app/)), **LINA server** (`lina-server`, one install holding the Rust core, engine, PostgreSQL store, and web app), and **LINA Worker** (`lina-worker`, an engine session running a kit on a work machine; currently driven via `lina-runner`).

| Path | What lives here |
| --- | --- |
| `crates/` | Rust core (`lina-core`), work-machine runner (`lina-runner`), Telegram bridge (`lina-telegram`), and mock gateway (`lina-mock-magpie`) |
| `engine/` | Agent execution engine, built on [oh-my-pi](https://github.com/can1357/oh-my-pi) |
| `app/` | Web, desktop, and mobile app, plus the smart-glasses lens |
| `helper/macos/` | Native macOS helper and screen/accessibility driver |
| `services/store/` | PostgreSQL + `pgvector` schema migrations and row-level security |
| `library/` | Base agent rules and work skills |
| `docs/` | [Core docs](docs/core/README.md), OpenAPI schemas (`docs/api/`), and [delivery rules](docs/delivery.md) |

## Install

These steps install a release on one Linux machine (x86_64 or arm64) from the archives on the
[releases page](https://github.com/lina-system/lina/releases), with no checkout of this repository. You need Docker
(for the database), `git`, and an OpenAI-compatible model gateway: its address and a key.

1. Download `lina-core-<version>-linux-<arch>.tar.gz`, `lina-app-<version>.tar.gz` and `SHA256SUMS` from the release,
   and check them:

   ```sh
   sha256sum -c --ignore-missing SHA256SUMS
   gh attestation verify lina-core-<version>-linux-<arch>.tar.gz --repo lina-system/lina   # optional
   ```

2. Unpack `lina-server` binaries. It holds `lina-core`, `lina-runner`, `lina-telegram`, the agent engine
   `lina-engine`, the library skills (`skills/`), the database's first-start script (`store/initdb`) and the licence
   files (`licenses/`).

   ```sh
   rm -rf ~/lina-server/skills && mkdir -p ~/lina-server && tar -xzf lina-core-<version>-linux-<arch>.tar.gz -C ~/lina-server --strip-components=1
   cd ~/lina-server && ./lina-core --version
   ```

3. Start the database: Postgres 15 with pgvector (or use [services/store/compose.yaml](services/store/compose.yaml) with `PGDATA` inside `lina-server-pgdata`). The first-start script creates the app's login role, the schemas, and row-level security once on an empty volume. Pick two passwords.

   ```sh
   docker run -d --name lina-server-db --restart unless-stopped -p 127.0.0.1:54320:5432 \
     -e POSTGRES_USER=lina -e POSTGRES_DB=lina -e POSTGRES_PASSWORD=<owner password> \
     -e LINA_APP_PASSWORD=<app password> \
     -v lina-server-pgdata:/var/lib/postgresql/data -v ~/lina-server/store/initdb:/docker-entrypoint-initdb.d:ro \
     pgvector/pgvector:0.8.7-pg15-bookworm
   ```

4. Create the tables, the first agent and yourself. The model is a name your gateway lists.

   ```sh
   export LINA_STORE_OWNER_DSN=postgres://lina:<owner password>@127.0.0.1:54320/lina
   export LINA_STORE_DSN=postgres://lina_app:<app password>@127.0.0.1:54320/lina
   ./lina-core migrate
   ./lina-core agent set lina --model <model> --display-name LINA --timezone <your time zone>
   ./lina-core person set --lina-agent lina --name <your name>
   ```

5. Make the file store: one Git repository per Desk folder. On one machine, two empty repositories will do.

   ```sh
   mkdir -p ~/lina-server/forge ~/lina-server/home && for r in inbox brain; do git init -q --bare ~/lina-server/forge/$r.git; done
   ```

   Put the library skills where `lina-server` reads them, `$LINA_HOME/skills`:

   ```sh
   rm -rf ~/lina-server/home/skills && cp -R ~/lina-server/skills ~/lina-server/home/skills
   ```

6. Start `lina-server` (or install [docs/systemd/lina-server.service](docs/systemd/lina-server.service)). `LINA_APP_TOKEN` is the token the LINA web app and your requests carry; keep it secret.
   `MAGPIE_BASE_URL` and `MAGPIE_API_KEY` are the gateway's address and key (the key is required even when the
   gateway takes none). `LINA_EMBEDDING_MODEL` must be an embedding model the gateway answers: `lina-core` tries it
   once at start, and when the gateway refuses it memory search stays off and it says so.

   ```sh
   export LINA_HOME=~/lina-server/home LINA_APP_TOKEN=$(openssl rand -hex 24)
   export MAGPIE_BASE_URL=<gateway url>/v1 MAGPIE_API_KEY=<key> LINA_EMBEDDING_MODEL=<embedding model>
   ./lina-core serve --listen 127.0.0.1:8642 --engine ~/lina-server/lina-engine --forge "file://$HOME/lina-server/forge/{repo}.git"
   ```

7. Talk to LINA. The answer streams back as server-sent events, and `GET` on the same address returns the
   conversation:

   ```sh
   curl -N -H "X-Hermes-Session-Token: $LINA_APP_TOKEN" -H 'content-type: application/json' \
     -d '{"message":"Hello"}' http://127.0.0.1:8642/api/lina/agents/lina/talk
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
   a Tailscale network ([docs/core/settings.md](docs/core/settings.md#who-writes)).

## Upgrade

Run a safe manual upgrade for `lina-server` ([docs/core/storage.md](docs/core/storage.md), [docs/core/README.md](docs/core/README.md)):

1. Confirm no chat turn or active run is in flight (`POST /devices` / status checks), then back up the database and Desk repos (`./lina-core storage backup`) and record pre-upgrade row counts (`memory.messages`, `memory.turns`, `work.goals`, `work.todos`, `brain.lines`).
2. Unpack the new `lina-core` and `lina-app` archives into a versioned release directory (keeping the previous release directory for rollback), replace `$LINA_HOME/skills` from the new `skills/` folder, and run `./lina-core migrate` (always idempotent).
3. Verify post-migration row counts and run `./lina-core storage check`; on any mismatch, restore the backup dump and switch back to the previous release directory. A dump taken before store migration `0204` names a database role that the migration drops: run `CREATE ROLE honcho NOLOGIN` in the database server before restoring it ([docs/store.md](docs/store.md)). Otherwise reload `lina-server.service` and upgrade `lina-runner` / `lina-engine` on LINA Worker machines.

Earlier installs using the legacy `lina-chat` folder, service, or database container keep their existing DB volume and applied migrations intact when switching unit paths to `lina-server`.

The core's other flags and variables (large files, secrets, push, channels) are in
[docs/core/README.md](docs/core/README.md).

## Repository

This repository continues the earlier `lina-system/lina` repository with the history of the code that carries over: the Rust core (`crates/`), the store migrations (`services/store/`), the app (`app/`), LINA Helper (`helper/`), the base texts and skills (`library/`) and the docs (`docs/`). The earlier Python tree stays in the earlier repository. `dev` is the default branch; `main` holds releases.

## License and contributions

LINA is licensed under AGPL-3.0 ([LICENSE](LICENSE)). Inherited sources (`Hermes Agent`, `paperthin`, `pstack`, `oh-my-pi`, `oh-my-hermes`), their pinned commits, licences, notice files, and the release archives that carry them are listed in [docs/licenses.md](docs/licenses.md) and [library/NOTICES.md](library/NOTICES.md).

See [CONTRIBUTING.md](CONTRIBUTING.md). Report a problem or an idea in this repository's Issues.
