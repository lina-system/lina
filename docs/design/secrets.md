# Secrets: vault access without value exposure

Core reads `--secrets <vault>` and `LINA_SECRETS_TOKEN` at startup (never via config settings; `test-tools` supports `LINA_CORE_STAND_IN`). If missing, secrets operations return `Secrets are off on this install...` cleanly.

## Four invariants
1. **Callers say names, core resolves values**: models, briefs, tasks, cards, DB rows, and events hold only item titles/field labels (`Secret` type cannot be formatted/logged/serialized).
2. **Exact-value containment**: secret values enter only two places: `op` stdin or scoped command/run environments. When `lina-core` spawns `lina-engine`, `crates/lina-core/src/wire/pump.rs` clears the child environment (`env_clear`) and passes only `PATH`, `HOME`, `USER`, `LANG`, `LC_ALL`, `TMPDIR`, `LINA_ENGINE_HOME`, and `PI_NATIVES_DIR` (plus `LINA_LANDLOCK_FD` and `LINA_WRITE_ROOT` when a held turn runs under Landlock), so `LINA_SECRETS_TOKEN` and `OP_*` never enter engine shells. Resolved values are masked as `[secret <ENV>]` or redacted before logs, tool results, pushes, or uploads (`crates/lina-core/src/permissions/redact.rs`).
3. **One named item per operation**: titles must match uniquely in the install's single vault (`list`, `use`, `add`, `change`, `archive`, `delete`, `share`); duplicate titles refuse.
4. **Hard boundary is the vault token**: masking catches accidental leaks; service-account vault permissions bound access (`read_items`, `write_items`, optional `share_items`).

## The interface & `op` backend

`Secrets` (`crates/lina-core/src/permissions/secrets.rs`) invokes `op` (>= `2.23.0`) as a child process with isolated env (`PATH`, `HOME`, `OP_SERVICE_ACCOUNT_TOKEN`) passing JSON payloads over stdin. No values are cached on disk or memory across calls.

- **Tool actions (`secrets`)**: `list`, `add`, `change`, `archive` (no card; records tier-2 goal decision + notice in goal sessions), `delete` (`secret_delete` approval card), `share` (`secret_share` approval card, requires >= 1 recipient address; supports `--view-once`).
- **Field sources**: `generate` (32 alnum), `file` (from conversation `$TMPDIR`, deleted after backend success), `text` (`concealed: true` for user-supplied secrets).
- **Values < 8 chars** are refused for runtime injection/masking (`run` / command env) because short literals cannot be reliably redacted.

## In a run (`lina-runner`)

Tasks declare `secrets: [{item, field, env, file?}]`. On claim (outside the DB lock, 20s timeout), the core resolves values into `Given.secrets` (base64), logs `permissions.secret_uses`, injects env vars or `0600` key files (`tasks/<id>/secrets/`, cleaned on start and exit), masks `log.txt` output, and scans outgoing `git rev-list` commits, trees, and blobs (`GIT_NO_REPLACE_OBJECTS=1`), `RESULT.md`, and staged uploads before transfer. Any detected leak aborts the run as `unverified` (`cause: secrets: ...`) before those git pushes, `RESULT.md`, or staged uploads leave the machine.

**What this does not stop.** The worker's coding tool is a program driven by a model, with the secret variable in its environment, and its outbound web requests are not inspected. LINA puts no secret value into its own model requests, but a tool whose model prints or sends the variable puts it into that tool's own requests. The brief forbids it, and the mask and outgoing checks catch a value printed or written as it is. A value whose form is changed, encoded, or split passes both the mask and the check. The single vault and the service-account token's permissions bound what can be lost.

## In a conversation

**What this does not stop.** The model writes the command it asks the engine to run. A command written to change a secret value's form before printing it, or to copy the value into a file, passes the mask. Fixed per-service recipes (where the model names a service and the core runs a command the model did not write) are not built, and a run on a work machine has the same limit regardless of what the core does.

## The token

- Keep `LINA_SECRETS_TOKEN` in the service environment alongside `LINA_STORE_DSN`, validated with `lina-core secrets check --secrets <vault>`.
- Missing/invalid items or offline backend queue/refuse cleanly (`permissions.connections` tracks last real vault check per item).
- Write operations never retry automatically on timeout to prevent duplicate writes.
