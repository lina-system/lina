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

| Path | What lives here |
| --- | --- |
| `crates/` | Rust core (`lina-core`), CLI entry (`lina-cli`), and store reader |
| `engine/` | Agent execution engine, built on [oh-my-pi](https://github.com/can1357/oh-my-pi) |
| `app/` | Web, desktop, and mobile app, plus the smart-glasses lens |
| `helper/macos/` | Native macOS helper and screen/accessibility driver |
| `services/store/` | PostgreSQL + `pgvector` schema migrations and row-level security |
| `library/` | Base agent rules and work skills (`pstack`, `paperthin`) |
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

2. Unpack the core. It holds `lina-core`, `lina-runner`, `lina-telegram`, `lina-store-reader`, the agent engine
   `lina-engine`, the library skills (`skills/`), the database's first-start script (`store/initdb`) and the licence
   files (`licenses/`).

   ```sh
   # An upgrade unpacks over the same folder: clear the old skills first, so a removed one does not stay.
   rm -rf ~/lina/skills && mkdir -p ~/lina && tar -xzf lina-core-<version>-linux-<arch>.tar.gz -C ~/lina --strip-components=1
   cd ~/lina && ./lina-core --version
   ```

3. Start the database: Postgres 15 with pgvector. The first-start script makes the roles, the schemas and the
   row-level security; it runs once, on an empty volume. Pick three passwords.

   ```sh
   docker run -d --name lina-db --restart unless-stopped -p 127.0.0.1:54320:5432 \
     -e POSTGRES_USER=lina -e POSTGRES_DB=lina -e POSTGRES_PASSWORD=<owner password> \
     -e LINA_APP_PASSWORD=<app password> -e HONCHO_DB_PASSWORD=<third password> \
     -v lina-db:/var/lib/postgresql/data -v ~/lina/store/initdb:/docker-entrypoint-initdb.d:ro \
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
   mkdir -p ~/lina/forge ~/lina/home && for r in inbox brain; do git init -q --bare ~/lina/forge/$r.git; done
   ```

   Put the library skills where the core reads them, `$LINA_HOME/skills`. On an upgrade, replace that folder with
   the new archive's `skills/`, so a skill the release removed is gone too.

   ```sh
   rm -rf ~/lina/home/skills && cp -R ~/lina/skills ~/lina/home/skills
   ```

6. Start the core. `LINA_APP_TOKEN` is the token the app and your requests carry; keep it secret.
   `MAGPIE_BASE_URL` and `MAGPIE_API_KEY` are the gateway's address and key (the key is required even when the
   gateway takes none). `LINA_EMBEDDING_MODEL` must be an embedding model the gateway answers: the core tries it
   once at start, and when the gateway refuses it memory search stays off and the core says so.

   ```sh
   export LINA_HOME=~/lina/home LINA_APP_TOKEN=$(openssl rand -hex 24)
   export MAGPIE_BASE_URL=<gateway url>/v1 MAGPIE_API_KEY=<key> LINA_EMBEDDING_MODEL=<embedding model>
   ./lina-core serve --listen 127.0.0.1:8642 --engine ~/lina/lina-engine --forge "file://$HOME/lina/forge/{repo}.git"
   ```

7. Talk to LINA. The answer streams back as server-sent events, and `GET` on the same address returns the
   conversation:

   ```sh
   curl -N -H "X-Hermes-Session-Token: $LINA_APP_TOKEN" -H 'content-type: application/json' \
     -d '{"message":"Hello"}' http://127.0.0.1:8642/api/lina/agents/lina/talk
   ```

8. The app. The core serves only `/api/lina`, so a web server serves the app's files under `/app/` and passes
   `/api/lina` to the core, on one origin. With [Caddy](https://caddyserver.com), for example:

   ```sh
   mkdir -p ~/lina/www && tar -xzf lina-app-<version>.tar.gz -C ~/lina/www --strip-components=1
   cat > ~/lina/Caddyfile <<EOF
   :8080 {
     handle /api/lina/* {
       reverse_proxy 127.0.0.1:8642
     }
     handle_path /app/* {
       root * $HOME/lina/www/app
       try_files {path} /index.html
       file_server
     }
   }
   EOF
   caddy run --config ~/lina/Caddyfile
   ```

   Open `http://<this machine>:8080/app/`; the app asks for `LINA_APP_TOKEN` once. Changes from the app (settings,
   answers, to-dos) are taken only from your own devices: start the core with `--owner-login` and `--owner-devices` on
   a Tailscale network ([docs/core/settings.md](docs/core/settings.md#who-writes)).

The core's other flags and variables (large files, secrets, push, channels) are in
[docs/core/README.md](docs/core/README.md).

## Repository

This repository continues the earlier `lina-system/lina` repository with the history of the code that carries over: the Rust core (`crates/`), the store migrations (`services/store/`), the app (`app/`), LINA Helper (`helper/`), the base texts and skills (`library/`) and the docs (`docs/`). The earlier Python tree stays in the earlier repository. `dev` is the default branch; `main` holds releases. The layout moves to the one in issue #1 in later pull requests.

## License and contributions

LINA is licensed under AGPL-3.0 ([LICENSE](LICENSE)). Parts of it come from [Hermes Agent](https://github.com/NousResearch/hermes-agent), MIT-licensed ([LICENSES/Hermes-MIT.txt](LICENSES/Hermes-MIT.txt)). `paperthin/upstream/` is an unchanged copy of [paperthin](https://github.com/LilMGenius/paperthin) (commit `1306ea4a`), MIT License, Copyright (c) 2026 LilMGenius ([LICENSES/Paperthin-MIT.txt](LICENSES/Paperthin-MIT.txt)); its `NOTICE` credits [mattpocock/skills](https://github.com/mattpocock/skills) (MIT, Copyright (c) 2026 Matt Pocock). `pstack/upstream/` is an unchanged copy of [pstack](https://github.com/cursor/plugins/tree/main/pstack) (commit `eb55343a`), MIT License, Copyright (c) 2026 Lauren Tan ([LICENSES/pstack-MIT.txt](LICENSES/pstack-MIT.txt)). `engine/` is the [oh-my-pi](https://github.com/can1357/oh-my-pi) agent engine (commit `e8c09171`, version 19.4.6, changed by LINA), MIT License, Copyright (c) 2025 Mario Zechner, Copyright (c) 2025-2026 Can Bölük, Copyright (c) 2026 Stencil Labs, Inc. ([engine/LICENSE](engine/LICENSE)); its crates and packages keep their own licence and notice files ([docs/core/engine.md](docs/core/engine.md)). The `verification-gate` skill is adapted from [oh-my-hermes](https://github.com/rlaope/oh-my-hermes) (commit `59270ab4`), MIT License; the skill carries the notice. [docs/licenses.md](docs/licenses.md) has one row for each inherited source, with its licence, its notice files and the release archives that carry them.

See [CONTRIBUTING.md](CONTRIBUTING.md). Report a problem or an idea in this repository's Issues.
