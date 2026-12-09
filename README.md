# LINA

*Lifelong Intelligent Navigator & Ally.*

**Your world. One connected mind.**

Agents to think aloud with. LINA is the first of them. Your agents carry your shared history across conversations and devices, notice what needs doing, turn it into goals and to-dos, and follow through to verified outcomes.

Why it exists: [MANIFESTO.md](MANIFESTO.md) ([Korean](MANIFESTO.ko.md)).

**The roadmap is [issue #1](https://github.com/lina-system/lina-next/issues/1).** Every wave, milestone and child issue starts there.

> Alpha. Not ready for use yet. Expect rough edges and frequent changes.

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
