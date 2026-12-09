# Changelog

All notable changes to LINA are documented in this file.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
Versions follow [docs/versioning.md](docs/versioning.md): `0.0.1-alpha.N` where `N` is the number of milestones closed, and `0.0.1-alpha.N.K` for later deploys in the same milestone.

## [Unreleased]

## [0.0.1-alpha.1]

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

### Changed

- Updated database cutover instructions in `docs/core/engine.md` to include a pre-cutover `pg_dump` backup, migration steps, and rollback instructions (#381).
- Updated `MANIFESTO.ko.md` to the owner's Korean translation (#193) and revised public documentation to use plain English without internal or private names (#332, #336).
- Updated delivery documentation for work-kind issue labels, `changelog.d/` fragments, and root documentation caps (#147, #325).
- Updated `serde_json` to `1.0.157` to resolve `RUSTSEC-2026-0649` and `RUSTSEC-2026-0650` (#255, #256).
- Consolidated command, read, and write rules into one policy module and slimmed the former turn module ahead of engine cutover (#235, #236).
- Continuous integration: added Linux arm64 test lanes and binaries (#201, #202), parallel Rust test execution and lower test disk writes (#219, #367), merge-queue check skipping and status deduplication (#83, #204), non-incremental Linux Rust builds and longer macOS test timeouts (#189, #342), scoped Swift CodeQL scans (#2), manifesto protection checks (#195, #222), shared label rules (#327), timing fixes (#232), and a pinned Postgres `15.20` test image (#386).
- Tests: migrated the turn, steer, stop, question, read, memory, tool, goal, voice, and to-do suites to run against the real engine with a local mock model gateway (#117, #271), isolated test homes and cluster folders (#373, #376), and fixed timing and environment flakiness across runner, voice, forge, digest, midnight seed, and steer tests (#205, #210, #217, #220, #240, #254, #260, #330, #365).

### Fixed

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

### Removed

- Removed `lina-core`'s built-in turn loop and its duplicate file, search, and terminal tools; every turn now runs on the engine. `--engine` is required on `lina-core serve` and `lina-core voice check`, and `--question-limit` is removed (#106).
- Removed `lina-core serve`'s own MCP client, shell hooks (`LINA_HOME/hooks.json`), outbound webhooks, and web-search seed (`--web-seed` and `--safe-mode` flags). MCP servers now run only on the engine and web search uses the engine's `web_search` tool (#115).

### Known issues

- A work run can act outside its folder based on brief text without an approval card (#388).
- App settings still treat the removed `omo` runner as built-in, showing default and job models as "none" and rejecting selections (#395).
- An answered question card is shown twice in a conversation, including after reload (#390).
- The search panel stays blank when nothing matches instead of showing an empty state (#392).
- Small app UI defects remain in Desk empty folder labels, reload addresses, answering bubbles, and header names (#396).
- The app's lens history and picture cache can go stale while the app stays open (#105).
- Saving into a Desk goal folder whose area has no forge repository yet fails as an unreachable forge (#183).
- A finished job card can attach a file from an earlier failed run instead of the summarized run (#389).
- `RESULT.md` can be attached raw as a run artifact, and goal status lines can expose internal tool or machine details (#391).
- Copied `--input` files for worker tasks are not removed from the worker node after the task settles (#39).
- The person refiner may restate facts that an agent already saved during a turn (#131).
- Large tool results on one gateway route can be truncated to a file pointer instead of reaching the model whole (#133).
- A question that became a to-do is not always ended by the person's next message (#134).
- An external brain line received through a channel cannot be confirmed by a second room (#145).
- A tool call that turns into an approval card briefly appears as a started-and-failed tool in the app (#252).
- A turn on the engine whose tool calls make no progress does not stop automatically after repeated failures or identical results (#259).
- Stopping an engine turn can lag in proportion to how much output the turn has already produced (#286).
- Engine result masking inspects text without knowing the source file path, missing path-based redaction cases (#297).
- Conversation history can list an approval card before the message that triggered it (#312).
- Engine search silently skips unreadable folders instead of reporting them (#316).
- Searching the home folder on macOS can trigger OS permission prompts for protected folders such as Desktop, Documents, and Downloads (#318).
- A model tool call with invalid JSON arguments is not retried automatically on the engine (#319).
- Tool results from a single round on the engine are not capped by a shared round budget (#320).
- Engine turns are not told the path of the Desk inbox folder (#321).
- Long tool results from earlier ended turns are not trimmed in later requests, consuming extra context (#322).
- Image files under `<engine_home>/blobs/` are never cleaned up (#334).
- A `secrets` call reading a file can run alongside a command in the same reply instead of waiting for it (#340).
- Killing an engine session can leave background commands it started running (#358).
- `web_search` results on engine turns are not saved as turn sources (#359).
- A skipped skill variable cannot be given until `lina-core` restarts, and cut or subagent values may lose masking (#362).
- Long command output saved to a session file by the engine does not receive pattern masking (#377).
- An embedding model that the gateway answers but does not list verbatim in `/models` disables embeddings (#385).
- Answers based on a fetched web page do not always include a link to that page (#394).

## Before 0.0.1

This repository was imported from the earlier repository `lina-system/lina-legacy` on 2026-12-06.
Earlier changelog entries and release history live in that repository's [CHANGELOG.md](https://github.com/lina-system/lina-legacy/blob/dev/CHANGELOG.md) and git history.
