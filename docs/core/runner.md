# The runner protocol

A work machine's runner asks the core for work over [`docs/api/runner.yaml`](../api/runner.yaml), under
`/api/lina/runner`. Every request carries the machine token as `Authorization: Bearer <token>`, not the app's session
token. The token of a machine that is removed or never joined is answered `401 unauthorized`.

- `POST /poll` renews the lease of every claim the runner sends and lists under `stop` each one that no longer holds
  its run. When the runner has room and names a tool, it hands out at most one queued run under a new claim. A renewal
  moves no state and appends no event.
- `POST /runs/{run}/end` moves a `running` run to `checking` with the end report, only under its claim. A claim that
  does not hold the run is answered `409 stale_claim`, and no row and no event changes.

A runner holds a run by its claim and a lease. `lina-core serve --lease <seconds>` sets the lease, 90 by default.
Every 10 seconds the core rejects each `running` run whose lease ran out with cause `lost` and queues its task's next
attempt for any machine, in one commit. The first time is one lease after the core started: the leases ran on while
the core was down, so a runner gets a whole lease to poll again.

`lina-runner run <folder>` (`crates/lina-core/src/bin/lina-runner`) is the client on a work machine. It reads
`state.json` in the folder (`core`, `token` and `room`), polls at a third of the lease, and drives each run with a
coding tool in `tasks/<task id>/work`. It looks for the tools on its `PATH` only. Each run delivers its own end report
beside the polls. The memo is the first 64 KiB of `work/RESULT.md`. A later run of a task in a folder the machine
already has first fetches the task's branch, and starts from a new clone when the folder cannot fast-forward to it.
