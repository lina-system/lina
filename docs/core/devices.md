# Devices

Owner devices can request a runner service restart or sign-in on a work machine (`goals.machine_asks`, `0049_app_writes.sql`, `crates/lina-core/src/goals/machine.rs`). One open ask (`started`) per machine/action/target via `machine_asks_one_open`.

- `machine_ask(tx, name, Ask::Restart { service } | Ask::SignIn { runner })` -> `NoMachine` | `RunActive` | `NoRunner` | `Open` | `Started`, appending a `work` `machine` event.
- `machine_ask_end(tx, name, ask, state)` -> closes open ask with `^[a-z_]{1,32}$` (never `started`).

## Endpoints

See [`docs/api/board-client.yaml`](../api/board-client.yaml):
- `POST /api/lina/devices/{name}/restart` (owner-gated, `{service: "worker" | "proxy"}`): `200`, idempotent while open, `409 run_active` if a run is active.
- `POST /api/lina/devices/{name}/sign-in` (owner-gated, `{runner}`): `202`, `409 sign_in_running` if open, `400 unknown_runner`, `404 unknown_device`.
- `GET /api/lina/devices`: merges `tools`/`failing` sorted by name with `failure`, `signIn`, `signingIn`, host telemetry (`os`, `arch`, `cpus`, `memory`, `steady`, `fastLink`, `cap`), `unconfined`, `userSetup`, and `gpus` (`{index, memory, busy}`).

Machine runner polling to carry out asks (`lina#1150`, `lina#1151`) is not implemented yet.
