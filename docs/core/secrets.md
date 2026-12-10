# Secrets: `op` backend and `secrets check`

Implements `Secrets` (`crates/lina-core/src/permissions/secrets.rs`): `Op` (child `op >= 2.23.0` with `PATH`, `HOME`, `OP_SERVICE_ACCOUNT_TOKEN` and `--vault`, 30s timeout, JSON over stdin for writes, no caching) and `StandIn` (`test-tools` + `LINA_CORE_STAND_IN`). Enabled by `--secrets <vault>` + `LINA_SECRETS_TOKEN`; `use` rejects values `< 8` chars.

## How `op` runs

Mutations (`add`, `change`, `archive`, `delete`) serialize behind an in-process write lock (`op item list|get|create|edit|delete|share`, `--reveal`-free `--format json`, `--view-once` on one-time share). Ambiguous or missing item titles refuse without mutating. Stderr is masked (`«redacted-secret»`) on reads and omitted on `add`/`change` writes to avoid echoing secret values.

## `lina-core secrets check`

```sh
lina-core secrets check --secrets <vault>
```

Connects with `LINA_SECRETS_TOKEN` (no DB), lists the vault, prints `items <n>` (and `vaults <n>` if token accesses multiple), or exits `1` with sanitized error.

Note: `op` CLI JSON does not detect passkeys cleanly (`change` caveat); live `op` is verified at deploy via `secrets check` while CI runs against `crates/lina-core/tests/fixtures/op`.
