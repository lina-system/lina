# Verifying a run

`verify::drive` (at startup, on `POST /runner/runs/{run}/end`, and every 10s) verifies `checking` runs via guarded `run_check` transitions (`crates/lina-core/src/goals/verify.rs`).

## Result contract (`RESULT.md`)

Headers (`result`: `done|blocked`, required `stands`, `next`; optional `title`, `artifacts`, `needs`) followed by free body.
- `result: blocked` -> `unverified` (`cause: <end>: the run says it is blocked[, needs <needs>]`).
- `TaskKind::Code`: only `blocked` runs transition here; `done` waits on forge checks.
- `TaskKind::Other`: non-`"exit"` ending or non-zero `exit_code` -> `unverified`; missing/unparseable `RESULT.md` -> `unverified`; `done` with missing upload -> `rejected`; `done` with all artifacts uploaded -> `proven` (marks task `done` atomically).

## Files

- Runners upload `<= 8 MiB` files (`<= 64 MiB` without `--large-files`) with `x-lina-sha256` to `LINA_HOME/artifacts/<run>/<sha256>` (`4 GiB` staging cap -> `507 staging_full`; `422 pointer_as_file` rejects pointer payloads). Larger files upload directly to S3 via presigned `PUT` (`202` -> `204`, `>= 8 MiB..5 GiB`, [storage-by-address.md](../design/storage-by-address.md)).
- `crates/lina-core/src/forge.rs` commits `proven`/`accepted` non-code artifacts to `<goal id>/<name>` on the goal's `area` repo (or `inbox`), writing large files as 3-line `lina-large-file 1` pointers and updating `goals.artifacts.repo`/`commit`. `work::goal_area` moves files byte-for-byte between area repos.
- `crates/lina-core/src/removal.rs` runs daily to prune unreferenced S3 objects & rejected staging after 7 days (failing closed if forge enumeration fails) and scratch/tool-results after 30 days.

## The plain subagent

`tool: subagent` runs execute directly in core (`work::run_start`) with the goal agent's model and a single `artifact` file tool (max 8 tool rounds); verified by the same rules.
