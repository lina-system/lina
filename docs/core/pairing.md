# Pairing

Each app device pairs to get its own token (`permissions.pairings`, `0169_pairings.sql`, `crates/lina-core/src/permissions/pairing.rs`). Store holds only sha256 digests of codes and tokens; states are pending, paired, or removed.

## Endpoints

See [`docs/api/settings-client.yaml`](../api/settings-client.yaml):
- `POST /api/lina/pairings` (owner-device gated, `403 not_owner_device`): trims `name` (1–64 chars), returns 10-char one-time code valid for `600s`.
- `POST /api/lina/pair` (unauthenticated): normalizes ASCII alphanumerics uppercase (`abcde-fghjk` -> `ABCDEFGHJK`), trades code (`401 bad_code`) for 32-byte hex `token`.
- `GET /api/lina/pairings`: lists paired unremoved devices oldest first with ETag.
- `POST /api/lina/pairings/{id}/remove` (owner-device gated): revokes pending/paired row (`removed: false` if missing/already removed).

Requests pass `X-Hermes-Session-Token` matching `LINA_APP_TOKEN` or an active paired token (`401 unauthorized` on revoke; open event WebSockets remain until closed). Codes and tokens never appear in URLs or logs.
