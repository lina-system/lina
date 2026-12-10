# Settings

`work.settings` stores server settings (`version` + JSON blob, ETag `"v<version>"`). Mutating endpoints require `If-Match` (`428` missing, `412` stale, `422` invalid JSON or `work/settings_check.rs` failure).

- `GET /settings` — returns settings + current ETag.
- `PATCH /settings` — shallow-merges keys into `work.settings`, bumps `version`.
- `POST /settings/rollback` — restores prior version snapshot.

## To-dos

`todos.ceiling` (default cap) and `todos.times` control reminders and scheduled nudges across channels; validated by `work/settings_check.rs`.

## Channels and person

`channels` config maps inbound/outbound adapters and schedules.

`work.person` stores `lina_agent`, `watch_agent`, `person_name`, and `person/avatar`:
- Managed via `lina-core person set` and HTTP person endpoints.
- Owner-sensitive settings, agent configuration, and desk writes require a Tailscale owner device (`--owner-agents`, `--owner-devices`, `--owner-login`).
