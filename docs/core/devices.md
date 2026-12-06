# Devices

The owner can ask a work machine of the record for a restart of one of its services or a sign-in of one of its
runners (lina#1107). Machines pull from the core and the core cannot reach into a machine, so the core records what
the owner asked and the machine's own runner carries it out and ends it.

Migration `0049_app_writes.sql` adds the table.

| Table | What it holds |
| --- | --- |
| `work.machine_asks` | one ask of the owner: its machine, `action` `restart` or `sign-in`, `target` (the service or the runner), `state` and when it was asked and ended. `state` is `started` while the ask is open and one lower-case word once it ended, so no address, code or token fits in it. The unique index `machine_asks_one_open` allows one open ask for each machine, action and target. `lina_app` can read, add and change rows but not delete them |

## The record functions

Both are functions of the work record (`crates/lina-core/src/work/machine.rs`): each takes the events advisory lock
first, and each row it adds or ends appends one `work` event of kind `machine` with the machine's id, so the app's
devices read follows it.

- `machine_ask(transaction, name, ask)` records `Ask::Restart { service }` or `Ask::SignIn { runner }` for the
  machine named `name`. It answers `NoMachine` when no machine of that name is left unremoved, `RunActive` for a
  restart while a run of the machine is `running`, `NoRunner` for a sign-in of a runner that is a key of neither
  the machine's `tools` nor its `failing`, `Open` when the same ask is open already (no row, no event), and `Started` when it added the
  row.
- `machine_ask_end(transaction, name, ask, state)` ends the open ask with `state`, one word such as `done`,
  `signed_in`, `failed` or `needs_person`. It answers false, and changes nothing, when no such ask is open or `state`
  is not one lower-case word (`^[a-z_]{1,32}$`, never `started`).

## The paths

`POST /api/lina/devices/{name}/restart` and `POST /api/lina/devices/{name}/sign-in` of
[`docs/api/board-client.yaml`](../api/board-client.yaml) are behind the owner-device gate (403 `not_owner_device`,
[settings.md](settings.md)).

- A restart takes `{service: "worker" | "proxy"}`, else 400 `invalid_service`. It answers 200
  `{ok: true, device, action: "restart", state: "started"}`, also when the same restart is open already: asking
  twice is the same ask. A run active on the machine is 409 `run_active`.
- A sign-in takes `{runner: <text>}`, else 400 `invalid_runner`. It answers 202
  `{ok: true, device, action: "sign-in", state: "started"}` at once. A sign-in of the same runner already open is
  409 `sign_in_running`; a runner the machine does not report is 400 `unknown_runner`.
- No machine of that name is 404 `unknown_device`.

A reply, the core's output and the event carry only the machine's name or id and one word, never a sign-in address,
code or token.

`GET /api/lina/devices` shows, for each runner of a machine (each key of its `tools` and of its `failing`, sorted by
name), `{name, state, failure, signIn, signingIn}`: `state` is `passing` or `failing`; `failure` is null for a passing
runner, else `{kind, exitCode, tail, since}` from the machine's last poll ([runner.md](runner.md)); `signingIn` is true while a sign-in ask for it is open, and `signIn` is the state the
newest ended sign-in ask for it ended with, or null.

The same read shows `os`, `arch`, `cpus`, `memory` (MiB), `steady` and `fastLink` from the machine's last poll
(lina#1601). Each is null before that poll. `cap` stays `slots` from the same poll, 0 before it. `unconfined` lists
the runners the machine runs without their sandbox (lina#1636), empty when none and before the first poll.
`userSetup` lists the runners that still read the machine user's own setup (lina#1760), empty then too.
`gpus` lists each GPU the machine offers to batch runs as `{index, memory, busy}` (lina#1604), empty then too.
`busy` is true while a running batch run of that machine holds the GPU.

## The runner side

The machine's runner will be handed its open asks when it polls, restart its service or run the sign-in, and end
each ask with `machine_ask_end` (lina#1150, lina#1151). That side is not built yet: until it is, an ask stays open.
