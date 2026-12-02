# Work settings

Migration `0044_work_settings.sql` adds `work.settings` (lina#1102); `0049_app_writes.sql` lets `lina_app` insert
into it (lina#1107).

`work.settings` holds one row per revision of the work settings: its number `rev`, time, author `by`, the revision
`base` it was made on, the whole `settings` object, its `changes` and the revision a rollback restored. The newest
row is the settings now; a store with no row is r0, the empty start. `GET /api/lina/work/settings` and its history
read it.

## Writes

`work::settings_write` (`crates/lina-core/src/work/settings.rs`) is the only writer of `work.settings`. It takes the
events lock first, so two writers queue, then reads the newest revision. When the ETag the caller holds is not the
newest revision's, it writes nothing and returns the newest. Otherwise it makes the edit on the newest settings:

- `PATCH /api/lina/work/settings`: a merge patch (RFC 7396); null removes a key.
- `POST /api/lina/work/settings/rollback`: the settings of the revision before the newest (r0's `{}` before r1),
  written with `by.kind` `rollback` and `rollback_of` the newest revision, so a second rollback undoes the first. At
  r0 there is nothing to roll back.

The result must pass the checks below, else nothing is written. `changes` is one `{path, from, to}` for each leaf
that differs, by dotted path; a list is one leaf. An edit that changes nothing writes no row and no event, and
answers the newest revision with no changes. Otherwise the function inserts the next revision and appends one event
`{source: settings, kind: revised | rolled_back, id: r<rev>}` in the same transaction ([events.md](events.md)).

Both paths answer, in this order: `403 not_owner_device` from the gate below; `428 precondition_required` without
`If-Match` (a leading `W/` is ignored); for a PATCH, `400 invalid_patch` when the body is not a JSON object;
`412 stale` with the newest `ETag` when `If-Match` is not it; `422 invalid_settings` with the first fault as
`<dotted path>: <why>` and ` (+N more)` when there are more; else `200` with the revision, its changes and its
`ETag`, which is the next read's, so the app can write again with it. There is no rate limit.

`GET /api/lina/work/settings` answers the revision's `ETag` to a caller the gate admits and the same tag ending in
`-ro` to any other. A caller whose first read met a whois that failed is then not answered `304` once the gate
admits it, and reads `writable: true`.

## What a write must pass

`work/settings_check.rs` has one table for each object of the `Settings` schema in
[`docs/api/settings-client.yaml`](../api/settings-client.yaml) and one interpreter over them, so every stored
revision stays valid against the schema the reads are tested with. The top level, `devices`, `worker` and
`worker.models` take only the keys the schema names. The fields of a device, a runner, a rule, its `when` and an alias
have the types and values the schema declares, and other fields of those are kept. `worker.access` maps each name to
`read-only`, `workspace-write` or `full`. Beside the schema:

- `worker.default_runner` and each rule's `runner` name a key of `worker.runners` or the built-in `claude`.
- A field whose name holds `key`, `token`, `secret` or `password` (any case), and a field `env`, are refused at any
  depth. A name someone chose (a device, a runner, an alias, a mode, an agent) is not a field, so a runner may be
  named `monkey`.
- At most 128 devices, 64 runners and 64 rules.

The Python layer's other rules are not carried: the person and file device rules, seats, installers, ACP flavours,
goal limits, `config.yaml` remnants and outside edits. The core reads none of them; machines are rows of
`work.machines`.

## Who writes

The writes are taken only from the owner's devices and agent machines, through the gate of
`crates/lina-core/src/serve/gate.rs`. It asks `<tailscale> whois --json <address>` who the caller is. The address is
the direct peer, or the last `X-Forwarded-For` entry when the peer is loopback, as behind the hub's own
`tailscale serve`. A device named by `--owner-agents <a,b>` passes with any login; a device named by
`--owner-devices <a,b>` passes only with the login of `--owner-login <login>`. `--tailscale <command>` (default
`tailscale`) is the command asked. Without those flags, or when whois fails, nobody writes through the app. Who may
write is a flag of `lina-core serve`, never a setting, so a write cannot change it. `writable` in
`GET /api/lina/work/settings` says whether the gate admits the caller.
