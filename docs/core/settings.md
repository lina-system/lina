# Settings

`public.settings` stores server settings (`rev` + JSON blob, with an `ETag` computed from the revision and person state). Mutating endpoints require `If-Match` (`428` missing, `412` stale, `422` invalid JSON or `work/settings_check.rs` failure).

- `GET /api/lina/work/settings`: returns settings, person fields, `writable`, and the current ETag.
- `PATCH /api/lina/work/settings`: shallow-merges keys into `public.settings` and writes a new revision.
- `POST /api/lina/work/settings/rollback`: restores a prior revision snapshot.
- `GET /api/lina/work/settings/history` and `GET /api/lina/work/settings/history/{rev}`: list or read stored revisions.
- `POST /api/lina/work/settings/route`: previews which agent routes a label and size pair.

## To-dos

`todos.ceiling` (default cap) and `todos.times` control reminders and scheduled nudges across channels; validated by `work/settings_check.rs`.

## Channels and person

`channels` config maps inbound and outbound adapters and schedules.

`world.person` stores `lina_agent`, `watch_agent`, `person_name`, and `person/avatar`, managed via `lina-core person set` and HTTP person endpoints.

## Who writes

Owner-sensitive settings, agent configuration (`PATCH /api/lina/agents/{agent}`), pairing mutations, and desk writes require a Tailscale owner device (`--owner-agents`, `--owner-devices`, `--owner-login`). Unadmitted callers receive `writable: false` on reads and `403` on writes.
