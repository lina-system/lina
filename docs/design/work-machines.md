# Work machines: facts, task needs, and batch GPU work

Install roles: `lina-server` (core + engine + store + web app), storage, and work machines (`lina-runner` / `lina-worker`).

## What a machine reports (`facts`)

Joined machines send `facts` on every `poll` (`state.json` holds join flags `--room`, `--gpu-slots`, `--gpu`, `--unsteady`, `--slow-link`):
- Auto-detected: `os` (`linux|macos`), `arch` (`x86_64|aarch64`), `cpus`, `memory` (MiB), `gpus` (`[{index, memory}]`; omitted if unreadable), `permissions` (macOS `screen_recording` / `accessibility` queried from helper screen driver, never runner's own process).
- Free resources per poll: available slots (`slots - ordinary - gpu_slots * batch`) and `free_gpus`.
- Core stores `goals.machines.facts`, emitting `machine` events on changes and re-evaluating waiting queued tasks when skills change.

## What a task needs

`goals.tasks.needs` stores `own` (agent `plan` `needs`: `os`, `memory`, `gpu_memory`, `permissions`, `steady`, `fast_link`) and `joined` (strictest merge of tool row + task skills + `own`; conflicting `os` or unknown needs refuse). `subagent` tasks disallow `needs` and skills.
- `run_claim` & `run_take` match queued runs strictly against `facts` + free GPU fit (smallest fitting GPU; batch GPU runs start on >= 1 free slot while accounting `gpu_slots`, defaulting `1`).
- Tasks no joined machine can ever satisfy surface `no_machine: true` (waiting only on a busy GPU stays `queued`).

## Long runs & proof for a GPU tool

- Batch GPU runs track leased `goals.runs.gpu`, honor `--hold` (`storage-by-address.md`), keep `free_gpus` busy until the tool process group exits (including on `stop`/cancel, waiting 5s then killing), and enforce `--wall` (`12h` default -> `timeout`).
- Always-on inference services live behind `MAGPIE_BASE_URL` (leave their GPUs out of `--gpu`).
- **Proof for a GPU tool**: `runner_tools.rs` entries with `needs` accept only named tasks and validate via a real 5-minute test job producing a non-empty artifact file on a fitting free GPU (skipped cleanly when no fitting GPU exists on the host).
