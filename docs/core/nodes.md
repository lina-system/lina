# Nodes and worker runs (`lina-node`)

A **node** is a work machine running the `lina-node` daemon (`crates/lina-core/src/bin/lina-node/`). A **worker** is an ephemeral task run executed on a node, not a machine or separate binary ([ARCHITECTURE.md](../../ARCHITECTURE.md#nodes-and-workers)). Nodes always initiate connections outbound to `lina-core` under `/api/lina/node` ([docs/api/nodes.yaml](../api/nodes.yaml)), authenticating with `Authorization: Bearer <token>` (SHA-256 hashed node token).

> **Current implementation vs ARCHITECTURE.** Today, worker runs on `lina-node` execute external coding tools (`claude`, `codex`, `cursor`, `antigravity`) and GPU tools (`transcribe`) directly on the host rather than `lina-engine` worker bundles inside isolated container slots with an outbound network gate. Migrating worker runs to `lina-engine` bundles and container slots is tracked in #163 and #111.

## Joining and polling

1. On `lina-server`, create a 10-minute single-use invite code:
   ```sh
   lina-core node invite <name> --keeper <agent> --core <url>
   ```
2. On the work machine, join and start the daemon:
   ```sh
   lina-node join <url> <code> [--room <n>] [--gpu <indexes>|none] [--gpu-slots <n>] [--unsteady] [--slow-link] [--unconfined] [--folder <path>]
   lina-node run [--folder <path>]
   ```
   `join` writes `state.json` (`0600`) under `~/.lina-node` (an older `~/.lina-runner` folder is moved to `~/.lina-node` on first start). Edit `state.json` and restart to adjust flags without re-joining. `lina-node run` polls every third of the lease (5m timeout on poll, 30s on other requests).

Every `POST /api/lina/node/poll` reports:
- `facts`: `os`, `arch`, `cpus`, `memory` (MiB), `slots`, `steady`, `fast_link`, `permissions` (`screen_recording`, `accessibility` probed on macOS), `gpus` (`nvidia-smi` or Apple silicon index 0), `gpu_slots`, `unconfined`, `user_setup`. Changes update `goals.nodes.facts` and emit a `machine` event.
- `free_gpus`: GPU indexes with no active batch run or lingering process group.
- `failing`: installed tools failing self-proof (`kind`, `exit_code`, `tail`, `since`). Missing binaries or exit `126`/`127` are omitted from both `tools` and `failing`.

## Placement, skills, and secrets

- **Placement.** `machine_can_take` (`crates/lina-core/src/goals/run.rs`) matches task needs (`goals.node_has`) and `free_gpus` (smallest fitting GPU for `gpu_memory` runs, requiring at least one free slot and deducting `gpu_slots`).
- **Work-kit skills.** Missing skills or a changed `LINA_HOME/skills` digest re-sync on poll. Skills render into `.lina-node`-marked `lina-<name>` folders inside the tool's skills directory; conflicts with tracked directories abort setup.
- **Upstream artifacts.** `after` task files mount read-only under `work/after/<task>/<name>`.
- **Secrets and pre-egress scan.** Task `secrets` resolve at claim (20s timeout outside DB lock), write `permissions.secret_uses`, arrive base64-encoded in `Given.secrets`, and inject as env vars or `0600` files under `tasks/<id>/secrets/` (cleaned on startup and exit). `lina-node` masks `log.txt` as `[secret <ENV>]` and scans outgoing `git rev-list` commits/trees/blobs (`core.hooksPath=/dev/null`, `GIT_NO_REPLACE_OBJECTS=1`), `RESULT.md`, and staged uploads before transfer. Any match aborts the run as `unverified` (`cause: secrets: ...`) with zero data sent ([secrets.md](secrets.md#current-limits)).

## Current worker tools, confinement, leases, and files

- **Supported tools** (`crates/lina-core/src/goals/node_tools.rs`):
  - `claude` (binary `claude`, supports live stdin `notes` via stream-json)
  - `codex` (binary `codex`)
  - `cursor` (binary `cursor-agent`)
  - `antigravity` (binary `agy`)
  - `transcribe` (binary `transcribe`, requires `gpu_memory: 8000` and `steady`)
- **Confinement (`--unconfined`).** By default, coding tools run under their own built-in sandbox. On nodes started with `--unconfined`, when a tool's own sandbox cannot start (such as `cursor` or `antigravity`), `lina-node` runs the tool without its internal sandbox and instead confines its writes via Linux Landlock or macOS `sandbox-exec` to the run folders, the temp folders (`$TMPDIR` and `/tmp`) and the tool's own state folders under the home (such as `~/.cursor`).
- **Leases and holds.** Lease defaults to `90s` (`--lease`). Silent runs stay held for `max(--hold 1800s, min(run_elapsed, 12h))` before another node can claim them (`409 stale_claim` rejects late uploads from the stale claim). Plain subagent runs (`node_id IS NULL`) re-queue after 10s lease loss.
- **Run end and quota backoff.** `POST /api/lina/node/runs/{run}/end` submits `RESULT.md` (`<= 64 KiB`), `line`, or a subscription usage-limit `limit_until` timestamp (which re-queues the same run with `not_before` instead of failing).
- **Large files and disk cap.** Files above 8 MiB (up to 5 GiB) upload via `POST /api/lina/node/runs/{run}/large-artifacts/{name}` (`202` signed `PUT` -> `204`) and download via `GET /api/lina/node/large-files/{sha256}` (`503 large_files_off` when no large-file store is configured). `lina-node fetch` caches files under `files/<sha256>` (`0444`, symlinked into `work/large/`), bounding `tasks/` and `files/` to `--disk` (default `50 GiB`, 30-day TTL).
