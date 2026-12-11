# Changelog

All notable changes to LINA are documented in this file.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
Versions follow [docs/versioning.md](docs/versioning.md): `0.0.1-alpha.N` where `N` is the number of milestones closed, and `0.0.1-alpha.N.K` for later deploys in the same milestone.

## [Unreleased]

## [0.0.1-alpha.1.1] - 2026-12-11

An install of `0.0.1-alpha.1` upgrades once with [docs/upgrade-domain-names.md](docs/upgrade-domain-names.md) and the README's upgrade steps: the server, the web app, the Telegram bridge and every node change names together.

### Changed

- The source tree holds only what LINA builds and ships: earlier code, removed features and vendored copies are gone, and the tree is about 2.58 million lines smaller than `0.0.1-alpha.1` (#589, #603, #617).
- ARCHITECTURE.md and ARCHITECTURE.ko.md describe the revised architecture and are frozen like the manifesto; rule 3 names the acts that need the owner's approval (#620, #634, #635).
- The documentation was rewritten to match ARCHITECTURE.md: the README, the library, the core references, the design notes and the code comments; redundant documents were removed (#604, #638, #640, #642, #643).
- CI runs on GitHub-hosted runners only, and the merge queue no longer runs a check twice (#639).
- The token header is `X-Lina-Token`; the core no longer reads `X-Hermes-Session-Token`. The routes carry the goal and node names: `/api/lina/node` (was `/api/lina/runner`), `/api/lina/goals/items` (was `/work/items`), `/api/lina/settings` (was `/work/settings`) and `/api/lina/nodes` (was `/devices`), and the API fields `node`, `no_node`, `NodesView`, `RecordNode` and `byNode` replace their `machine` names. No old name is kept as an alias: the server, the web app, the Telegram bridge and the nodes are upgraded together. [docs/upgrade-domain-names.md](docs/upgrade-domain-names.md) has the steps to do once when upgrading from `v0.0.1-alpha.1` (lina#618).
- CI fails when a name from `services/store/renames.tsv` or an old program, header, route, field or module name comes back (`scripts/ci/check_old_names.py`).
- The store's schemas carry the five domain names of ARCHITECTURE.md: `talk`, `goals`, `memory`, `world` and `permissions`, with the tables several domains share in `public`. Migration `0206` moves every table with its rows and drops the schemas `brain`, `channel`, `reports`, `roster`, `vec` and `work`; `services/store/renames.tsv` maps each old name to its new one, and `data report --before` compares a report taken before the move table by table. The core's code lives in one folder per domain (lina#626).
- The work machine and the program on it are the node, as ARCHITECTURE.md names them. The program is `lina-node` (was `lina-runner`), an invite is `lina-core node invite`, and `lina-node run` with no folder uses `~/.lina-node`: on its first start it moves `~/.lina-runner` there whole, so a joined machine keeps its token, task folders and file cache. A service that names the folder keeps working after only the program name changes. Migration `0207` renames the tables `goals.machines` and `goals.machine_asks` to `goals.nodes` and `goals.node_asks`, the column `machine_id` to `node_id`, and the settings key `devices.workers` to `devices.nodes` in every stored revision. `docs/core/runner.md` and `docs/api/runner.yaml` are `nodes.md` and `nodes.yaml` (lina#627).

### Removed

- The store no longer keeps 88 tables that no code reads (the earlier context engine's schema `ctx`, the first work model, and tables of removed features) or the database role `honcho`, which was made with a login and a published default password. `HONCHO_DB_PASSWORD` is gone from `services/store/compose.yaml` and the first-start script. A dump taken before this version needs `CREATE ROLE honcho NOLOGIN` before it is restored into a new cluster (lina#594).
- The store no longer keeps the 13 tables and 4 views that only tests read (the brain's roots, timeline, dream cycles and proposals; identities; the labeled Korean set; the rule offers; the word list; goal corrections), the five rule offer functions, the column `brain.pages.root_id`, or the database role `lina_refiner`. A dump taken before this version needs `CREATE ROLE lina_refiner NOLOGIN` before it is restored into a new cluster (lina#624).

## [0.0.1-alpha.1] - 2026-12-09

### Added

- Vendored the `oh-my-pi` agent engine under `engine/`, added the `lina-engine lina` entry point, and implemented the JSON line protocol between `lina-core` and the engine (#98, #100, #209).
- Stored every engine session line in the database, one row per line (#102).
- Ran app conversations, goal turns, subagent runs, and voice checks on the engine, carrying turn notes, mid-turn steers, usage rows, streamed bubbles, host tools, policy rules, approval cards, and retry handling (#106, #239, #242, #244, #247).
- Added session compaction before a turn starts (#213) and while a turn is running when tool rounds outgrow the context window (#243).
- Added `lina-core data report`, `data lines`, and `data read-back` to verify that store migrations preserve every row and conversation line, along with CI checks blocking destructive migrations (#104).
- Added per-agent MCP server configuration (`lina-core agent set <agent> --mcp-servers`) so the engine connects only to the MCP servers configured for that agent and checks each tool call against the server's trust policy (#115, #291, #324).
- Forwarded images sent with messages and steers to the model on engine turns, retrying without images in the same turn if the model refuses them (#248).
- Recorded tool calls on engine turns in conversation history with their approvals, questions, answers, and secret-use records (#249).
- Kept content read by the `read` tool (#258) and responses from MCP server tools (#356) as turn sources with secrets masked.
- Restored `skills_list` and `skill_view` on engine turns: required skill variables are requested via a card, passed only through session environment variables, masked in model output, and never persisted (#298).
- One version, `0.0.1-alpha.1`, for the core and the app: `lina-core --version`, `lina-runner --version`, the status read (`core_version`) and a new 버전 group in the app settings report it, and a build that is not a release says so with `+dev` (lina#406).

### Changed

- Updated database cutover instructions in `docs/core/engine.md` to include a pre-cutover `pg_dump` backup, migration steps, and rollback instructions (#381).
- Updated `MANIFESTO.ko.md` to the owner's Korean translation (#193) and revised public documentation to use plain English without internal or private names (#332, #336).
- Updated delivery documentation for work-kind issue labels, `changelog.d/` fragments, and root documentation caps (#147, #325).
- Updated `serde_json` to `1.0.157` to resolve `RUSTSEC-2026-0649` and `RUSTSEC-2026-0650` (#255, #256).
- Consolidated command, read, and write rules into one policy module and slimmed the former turn module ahead of engine cutover (#235, #236).
- Continuous integration: added Linux arm64 test lanes and binaries (#201, #202), parallel Rust test execution and lower test disk writes (#219, #367), merge-queue check skipping and status deduplication (#83, #204), non-incremental Linux Rust builds and longer macOS test timeouts (#189, #342), scoped Swift CodeQL scans (#2), manifesto protection checks (#195, #222), shared label rules (#327), timing fixes (#232), and a pinned Postgres `15.20` test image (#386).
- Tests: migrated the turn, steer, stop, question, read, memory, tool, goal, voice, and to-do suites to run against the real engine with a local mock model gateway (#117, #271), isolated test homes and cluster folders (#373, #376), and fixed timing and environment flakiness across runner, voice, forge, digest, midnight seed, and steer tests (#205, #210, #217, #220, #240, #254, #260, #330, #365).
- Where the operating system holds a conversation's terminal to its scratch folder, a command whose only danger is a change to that machine's files (a recursive delete, `git reset --hard`, a heredoc script, `sudo`) runs without an approval card; a command sent over `ssh`, into a container or through `eval` still asks, and sending mail now asks (lina#428).
- A yes to a command sent over `ssh` covers the same kind of command on that machine until the conversation ends, and its card says so; commands on this machine still ask each time (lina#428).
- Agents send work for another machine as one `ssh` call with its command in single quotes, so one approval covers that kind of work on that machine for the rest of the conversation (lina#447).

### Fixed

- Runner file handling (security advisory GHSA-vwfc-32wf-7vcc).
- Kept an opened chat scrolled to its newest message in the app without showing a jump-to-bottom button while the input bar or message list grows (#188).
- Made `Control+K` open search as soon as the chat list appears on screen (#200).
- Kept a selected size chip's background fill on hover so its white label stays readable (#184).
- Showed what is being approved on an approval to-do and card, including the rule, the command, and for secrets the item title and vault (#278).
- Required every engine subagent kind to ask `lina-core` for tool permission or be blocked from starting (#215).
- Applied `lina-core` secret masking to file read and command outputs on the engine before they reach a model request (#234).
- Opened only the exact path judged by `lina-core` on file reads, preventing shell-escaped paths from bypassing read rules (#250).
- Blocked `@path` references in messages from being read directly into model requests without read rules and masking (#296).
- Enforced read rules file by file during engine searches and reported how many matches were omitted (#294).
- Restricted agents on the engine to reading and searching only the skills of their role (#306).
- Restricted conversation commands on the engine to writing inside the conversation scratch folder (enforced by the OS on Linux, and prompted for approval elsewhere) and set `TMPDIR` to that scratch folder so the `secrets` tool can store files written by commands (#279, #295).
- Passed mid-turn messages to the model with only `lina-core`'s bytes instead of engine wrapper notices (#214).
- Sent each model request once from all engine clients so `lina-core` controls retries (#216).
- Kept HTTP 400 request dumps inside the engine home directory instead of `~/.omp/logs` (#245).
- Waited for the engine session to finish before ending a turn so final lines are not dropped (#272).
- Reported `ended_early` and `store` failure causes on engine turns consistently with the app (#275).
- Sent the conversation or subagent run ID as the `session-id` header to the model gateway (#276).
- Prevented unstarted tool calls in a batch from starting after a mid-turn steer (#283).
- Allowed stopping an engine turn while a database write or compaction is stalled (#281).
- Carried text cut by a stop and queued messages ended by a stop into the next turn (#251, #282).
- Closed open approval and question cards when a turn is stopped, rejected late answers, and notified the model that those questions were withdrawn (#305).
- Refused unknown arguments on host tools by name instead of silently dropping them (#304).
- Stopped the engine from sending extra model requests for open to-do lists or background processes left behind by a command (#302, #349).
- Allowed an engine turn to start in the engine home when an agent's configured working folder no longer exists (#299).
- Enforced `lina-core`'s `--tool-limit` on engine commands instead of the engine's own deadline (#300).
- Ended running engine commands and their background child processes when `lina-core` shuts down on SIGTERM or SIGINT (#301).
- Delivered owner comments about a goal into a running goal turn on the engine (#303).
- Stopped storing a zero prompt size when a model reply reports no token usage (#369).
- A replaced picture of the person or of an agent shows in the app without a reload: the picture is read again once no mark shows it, and the old one's object address is released (lina#105).
- The person refiner is shown the lines an agent already kept from the messages it reads, and is told not to state them again, so a fact kept with `remember` is not written a second time in other words (lina#131).
- Search hits that tie come in the same order on every install: the store compares their references by byte order, not by the database's collation (lina#146).
- A turn on the engine names the folder of the Desk's inbox to the model in its notes, as the core's former loop did, so an agent can read a file the person left there when asked (lina#321).
- On a conversation on the engine, a later request carries a long tool result of an ended turn cut to its first 3,000 characters and a line to run the tool again, the same bytes every time, as the core's former loop did (lina#322).
- The image files the engine keeps under its `blobs` folder no longer pile up: each engine process keeps them in a folder of its own and removes it as it exits (lina#334).
- On the engine, a call of a tool of the core waits for the commands and file writes before it in the same reply of the model. A `secrets` call with a `file` source in the reply of the command that wrote the file read it too early and found no file (lina#340).
- On the engine, a list or an object where a tool of the core takes text is refused with a result that names the argument. It was turned into its JSON text, and the tool ran with that text as the value (lina#341).
- On a turn on the engine, what a web search found is kept as a source: the result the model read, kept as a tool result under `web_search` (lina#359).
- A skill variable the person skipped can be given later without a restart: the agent views the skill again with `ask`, which opens the card again. A given value that the engine cut at its line limit is masked whatever stands before it (lina#362).
- A long command output that the engine saves to a file of the session is masked there too: a token, a private key block or a password in an address no longer stays in that file after the call returns (lina#377).
- The core decides at start whether the embedding model works by one real embeddings call, not by the gateway's model list: a name that answers is used even when `GET /models` does not list it, and a name the gateway refuses turns embedding off with the gateway's own error (lina#385).
- A run of a tool a work machine starts without its own sandbox writes only in its task folder, the temporary folders and the tool's own state folders, and a run takes a step outside its folder only on the person's answer to a to-do of its task, never on words of its brief (lina#388).
- A job card attaches a file only from the run its summary comes from, and the goal digest names the machine each run worked on. (lina#389)
- An answered question shows as one closed card, not two (lina#390)
- A run never uploads its RESULT.md as an artifact, and the goal line asks for where the work stands without tools, machines, paths or commands (lina#391).
- The search panel shows a short "no results" label when the typed text matches nothing (lina#392).
- An answer from a page an agent read or a search it ran now links that page by name and address (lina#394).
- Settings reads the built-in runner as `claude`, not the removed `omo`: a runner with no model shows 자체 모델 instead of 없음, and choosing a default model on a fresh install writes a key the core accepts. (lina#395)
- An empty Desk folder shows the empty label, a running turn with no text yet shows the answering bubble after a reload, and the chat header button is named by the agent (lina#396).
- A conversation renders its stored system prompt again only after a pause of an hour, the life the gateway gives a cached start, instead of five minutes, so a pause inside the hour no longer writes the rest of the prompt to the cache again (lina#405).
- A run that names RESULT.md under its artifacts is judged as if it had not named it, and is no longer rejected for it (lina#416).
- A `task` call on the engine sends no model request of the engine's own: its subagent runs at the turn's effort, on the turn's model, where the engine first asked a model which level to run it at, in one to three requests, and ran it at that level or at `high` (lina#456).
- Encode non-ASCII brain page slugs as ASCII in `session-id` headers sent to the model gateway (lina#471)
- Reconnect transient WebSocket handshake failures instead of dropping valid sessions, prevent duplicate sockets on resume, and reject control characters in stored app tokens (lina#474)
- A rate limit that names a wait in fractional seconds, or a clock set back during a model call, no longer ends the engine session as malformed: the engine sends waits and durations as whole milliseconds, never negative (lina#475).
- A stopped answer keeps the lines the engine hands over more than a second after the stop: only a line the store itself holds for a second is dropped, where every line after that second was (lina#477).
- Prevent daily garbage collection from deleting live or reused large files, clean orphan staging folders, and use settled artifact reads (lina#478)
- Authenticate runner uploads before buffering bodies, check artifact claims before staging, and skip run_take when skills cannot be read (lina#479)
- Validate goal area names as single repository segments across area, Desk, and backup paths (lina#480)
- Keep live message heads from being overwritten by archive replays and preserve lifted pass state on delayed good reports (lina#482)
- Clear tool, machine, and GPU bindings when run_waits requeues an untyped task run (lina#483)
- Return 409 not_reopenable instead of a database error when reopening a to-do that shares a once_key with an open to-do (lina#484)
- Scan full RESULT.md and log tails for secrets before truncating run outputs (lina#485)
- Re-read goal state and wake counts inside each locked goal transaction in drive and goal_end (lina#486)
- Discard stopped steers before inserting them into a turn and finish queuing committed talk turns if the client disconnects (lina#487)
- Honor stopped embedding models during nightly batches and prevent summary nodes from spanning deleted turn gaps (lina#488)
- Answering a card a goal turn opened, such as an approval or a question, wakes the goal with its digest again, so it carries on with what it knows of the goal instead of the answer alone (lina#489).
- Handle IPv4-mapped loopback addresses in owner checks, escape runner settings lookups, revoke pending event tickets on pairing removal, avoid locking on malformed join/pairing codes, and fix quota reset tie-breaking (lina#490)
- A core that loses its lock on the store ends the engines it started, with what they run, before it exits. An engine that exited is not reaped until its process tree is ended, so the kill cannot reach another process that got its id. A secret in double quotes with an escaped quote in it is masked whole (lina#491).

### Removed

- Removed `lina-core`'s built-in turn loop and its duplicate file, search, and terminal tools; every turn now runs on the engine. `--engine` is required on `lina-core serve` and `lina-core voice check`, and `--question-limit` is removed (#106).
- Removed `lina-core serve`'s own MCP client, shell hooks (`LINA_HOME/hooks.json`), outbound webhooks, and web-search seed (`--web-seed` and `--safe-mode` flags). MCP servers now run only on the engine and web search uses the engine's `web_search` tool (#115).

### Known issues

- Saving into a Desk goal folder whose area has no forge repository yet fails as an unreachable forge (#183).
- Large tool results on one gateway route can be truncated to a file pointer instead of reaching the model whole (#133).
- A question that became a to-do is not always ended by the person's next message (#134).
- An external brain line received through a channel cannot be confirmed by a second room (#145).
- A tool call that turns into an approval card briefly appears as a started-and-failed tool in the app (#252).
- A turn on the engine whose tool calls make no progress does not stop automatically after repeated failures or identical results (#259).
- Stopping an engine turn can lag in proportion to how much output the turn has already produced (#286).
- Engine result masking inspects text without knowing the source file path, missing path-based redaction cases (#297).
- A fresh install needs the Desk's two Git repositories (`inbox` and `brain`) made by hand; the README's Install says how (#446).
- A subagent's model requests are not counted in the usage records (#458).
- A subagent's answer is kept in a file under the core's home before the core masks it, so a secret value it repeated can stay unmasked there (#459).
- Restoring a backup onto a new database server leaves the core unable to read its memory until a missing database role is created; restoring onto the server it came from works (#470).
- The first load of the app after a new version is deployed can show the previous version from the browser's cache until the page is reloaded once (#550).
- An approval card can be drawn twice in a conversation (#551).
- A goal can plan the same task twice, and can report the wrong machine for where its work ran (#552).

## Before 0.0.1

This repository was imported from the earlier repository `lina-system/lina-legacy` on 2026-12-06.
Earlier changelog entries and release history live in that repository's [CHANGELOG.md](https://github.com/lina-system/lina-legacy/blob/dev/CHANGELOG.md) and git history.
