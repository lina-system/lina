# The runner protocol

Work machines (**LINA Worker** / `lina-worker`, currently driven via `lina-runner`) pull tasks from `lina-server` via [`docs/api/runner.yaml`](../api/runner.yaml) under `/api/lina/runner`, authenticating with `Authorization: Bearer <token>` (machine SHA-256 tokens; revoked/unknown returns `401 unauthorized`).

## Joining & polling

1. On `lina-server`: `lina-core machine invite <name> --keeper <agent> --core <url>` emits a 10-minute single-use code (`POST /join` trades it -> `401 bad_code` otherwise).
2. On the work machine: `lina-runner join <url> <code> [--room <n>] [--gpu <indexes>|none] [--gpu-slots <n>] [--unsteady] [--slow-link] [--unconfined] [--folder <path>]` writes `state.json` (`0600`) under `~/.lina-runner` and runs `lina-runner run` polling every third of the lease (5m timeout for poll, 30s otherwise). Edit `state.json` + restart to change flags without re-joining.

Every `POST /poll` reports:
- `facts`: `os`, `arch`, `cpus`, `memory` (MiB), `slots`, `steady`, `fast_link`, `permissions` (`screen_recording`, `accessibility` queried from helper driver on macOS), `gpus` (`nvidia-smi` / Apple silicon index 0), `gpu_slots`, `unconfined`, `user_setup`. Changes update `goals.machines.facts` and emit a `machine` event.
- `free_gpus`: indexes with no active batch run or lingering tool process group.
- `failing`: tools failing proof (`kind`, `exit_code`, `tail`, `since`). Exit `126`/`127` or missing binary omits the tool from both `tools` and `failing`. Newly broken tools notify the keeper (`notices.md`).

## Claims, needs, skills & secrets

- `machine_can_take` (`crates/lina-core/src/goals/run.rs`) matches task joined needs (`goals.machine_has`) and `free_gpus` (smallest fitting GPU for `gpu_memory` batch runs, starting on >= 1 free slot and deducting `gpu_slots`). Missing skills / changed `LINA_HOME/skills` version re-join queued tasks on poll; role eligibility (`roles`, `disable-model-invocation: true`) refuses disallowed skills as `unverified` (`skills: ...`).
- Approved skills render cleanly under `.lina-runner`-marked `lina-<name>` folders in the tool's skills dir; conflicts with tracked dirs abort setup.
- `after` task files mount read-only under `work/after/<task>/<name>`.
- `secrets` resolve at claim (20s timeout outside DB lock), write `permissions.secret_uses`, pass via base64 `Given.secrets`, inject as env vars / `0600` files in `tasks/<id>/secrets/` (cleaned on startup/exit), mask `log.txt` as `[secret <ENV>]`, and scan every `git rev-list` push commit/tree/blob (`core.hooksPath=/dev/null`, `GIT_NO_REPLACE_OBJECTS=1`), `RESULT.md`, and staged upload — any match aborts as `unverified` (`cause: secrets: ...`) and emits `leak` with zero data sent.

## Execution, leases, holds & files

- Supported tools (`runner_tools.rs`): `claude` (`--safe-mode`, `--settings {"ultracode":false}`, stream-json `notes`), `codex`, `cursor-agent`, `agy`, `transcribe` (`gpu_memory: 8000`, `steady`, real 5m proof). Sandbox failures report `kind: sandbox`; `--unconfined` confines tools via Linux Landlock or macOS `sandbox-exec`.
- Lease defaults to `90s` (`--lease`). Silent runs hold for `max(--hold 1800s, min(run_elapsed, 12h))` before another machine claims them via `run_take` (`409 stale_claim` to late uploads/reports); silent runs expose `silent_since` and cancel via `POST /runs/{run}/cancel`. Plain subagent runs (`machine_id IS NULL`) re-queue after 10s lease loss.
- `POST /runs/{run}/end` submits `RESULT.md` (`<= 64 KiB`), `line`, or usage-limit `limit_until` (re-queues same row with `not_before`, skipping uploads).
- Large files (`> 8 MiB` with `--large-files`, `<= 5 GiB`) upload via `POST /runs/{run}/large-artifacts/{name}` (`202` signed `PUT` -> `204`) and download via `GET /large-files/{sha256}` (`503 large_files_off` without store). `lina-runner fetch` caches files under `files/<sha256>` (`0444`, symlinked into `work/large/`), bounding `tasks/` + `files/` under `--disk` (`50 GiB` default, 30d TTL).
