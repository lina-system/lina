# Secrets: vault access without value exposure

Core reads `--secrets <vault>` and `LINA_SECRETS_TOKEN` at startup (never via config settings; `test-tools` supports `LINA_CORE_STAND_IN`). If missing, secrets operations return `Secrets are off on this install...` cleanly.

## Four invariants
1. **Callers say names, core resolves values**: models, briefs, tasks, cards, DB rows, and events hold only item titles/field labels (`Secret` type cannot be formatted/logged/serialized).
2. **Exact-value containment**: secret values enter only two places: `op` stdin/args or scoped command env (`BLOCKED` strips `LINA_SECRETS_TOKEN` and `OP_*` from shells), and are masked as `[secret <ENV>]` / redacted before logs, tool results, pushes, or uploads (`crates/lina-core/src/redact.rs`).
3. **One named item per operation**: titles must match uniquely in the install's single vault (`list`, `use`, `add`, `change`, `archive`, `delete`, `share`); duplicate titles refuse.
4. **Hard boundary is the vault token**: masking catches accidental leaks; service-account vault permissions bound access (`read_items`, `write_items`, optional `share_items`).

## The interface & `op` backend

`Secrets` (`crates/lina-core/src/work/secrets.rs`) invokes `op` (>= `2.23.0`) as a child process with isolated env (`PATH`, `HOME`, `OP_SERVICE_ACCOUNT_TOKEN`) passing JSON payloads over stdin. No values are cached on disk or memory across calls.

- **Tool actions (`secrets`)**: `list`, `add`, `change`, `archive` (no card; records tier-2 goal decision + notice in goal sessions), `delete` (`secret_delete` approval card), `share` (`secret_share` approval card, requires >= 1 recipient address; supports `--view-once`).
- **Field sources**: `generate` (32 alnum), `file` (from conversation `$TMPDIR`, deleted after backend success), `text` (`concealed: true` for user-supplied secrets).
- **Values < 8 chars** are refused for runtime injection/masking (`run` / command env) because short literals cannot be reliably redacted.

## In a run (`lina-runner`)

Tasks declare `secrets: [{item, field, env, file?}]`. On claim (outside DB lock, 20s timeout), core resolves values into `Given.secrets` (base64), logs `work.secret_uses`, injects env vars / `0600` key files (`tasks/<id>/secrets/`, cleaned on start & exit), masks `log.txt` output, and scans all outgoing `git rev-list` commits/trees/blobs (`GIT_NO_REPLACE_OBJECTS=1`), `RESULT.md`, and staged uploads before transfer. Any detected leak aborts the run as `unverified` (`cause: secrets: ...`) with zero bytes leaving the machine.

## The token

- Keep `LINA_SECRETS_TOKEN` in the service environment alongside `LINA_STORE_DSN`, validated with `lina-core secrets check --secrets <vault>`.
- Missing/invalid items or offline backend queue/refuse cleanly (`work.connections` tracks last real vault check per item).
- Write operations never retry automatically on timeout to prevent duplicate writes.
