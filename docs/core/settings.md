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
revision stays valid against the schema the reads are tested with. The top level, `devices`, `todos`, `worker` and
`worker.models` take only the keys the schema names. The fields of a device, a runner, a rule, its `when` and an alias
have the types and values the schema declares, and other fields of those are kept. `worker.access` maps each name to
`read-only`, `workspace-write` or `full`. `todos.ceiling` and `todos.times` have the types and bounds under
[To-dos](#to-dos). Beside the schema:

- `worker.default_runner` and each rule's `runner` name a key of `worker.runners` or the built-in `claude`.
- A field whose name holds `key`, `token`, `secret` or `password` (any case), and a field `env`, are refused at any
  depth. A name someone chose (a device, a runner, an alias, a mode, an agent) is not a field, so a runner may be
  named `monkey`.
- At most 128 devices, 64 runners and 64 rules.

The Python layer's other rules are not carried: the person and file device rules, seats, installers, ACP flavours,
goal limits, `config.yaml` remnants and outside edits. The core reads none of them; machines are rows of
`work.machines`.

## To-dos

Two keys set when held judgement to-dos reach the person ([goal.md](goal.md#held-judgements)). Each pass reads them
from the newest revision.

| Key | Holds | Unset |
|---|---|---|
| `todos.ceiling` | the most held to-dos shown at set times in a day, a whole number of at least 1 | `5` |
| `todos.times` | the set times, a list of 1 to 24 texts `HH:MM` from `00:00` to `23:59`, read in the person's zone | `["09:00", "18:00"]` |

The person's zone is not a setting. It is `memory.agents.timezone` of `lina_agent`, or UTC when `lina_agent` is unset.

## Channels

The key `channels` maps a channel's name to a boolean. A channel with `true` is switched on, and a missing key or
`false` is off. Only a channel that is on gets a notice when its passes fail or stop for a day
([channels.md](channels.md#passes)). A value that is not a boolean is refused.

## Who writes

The writes are taken only from the owner's devices and agent machines, through the gate of
`crates/lina-core/src/serve/gate.rs`. It asks `<tailscale> whois --json <address>` who the caller is. The address is
the direct peer, or the last `X-Forwarded-For` entry when the peer is loopback, as behind the hub's own
`tailscale serve`. A device named by `--owner-agents <a,b>` passes with any login; a device named by
`--owner-devices <a,b>` passes only with the login of `--owner-login <login>`. `--tailscale <command>` (default
`tailscale`) is the command asked. Without those flags, or when whois fails, nobody writes through the app. Who may
write is a flag of `lina-core serve`, never a setting, so a write cannot change it. `writable` in
`GET /api/lina/work/settings` says whether the gate admits the caller.

## The agent that is Lina and the person

`work.person` holds one row (migration `0075_person.sql`, with the rename in `0082_lina_agent.sql`). `lina_agent` is
the id of an agent the core serves, a row of `work.agents` whose model is set. `lina_agent` names that one
agent, not the product.
`watch_agent` (migration `0123_watch_agent.sql`) is the agent that watches all goals ([goal.md](goal.md)); unset,
no agent watches them, and every agent, `lina_agent` too, is told only its own goals. `name` is the person's display name.
`lina-core person set [--lina-agent <id>] [--watch-agent <id>] [--name <text>]` writes the row on the owner
connection. A flag that is not given keeps the stored value. An id with no model, or one `work.agents` does not
list, is refused, and that command writes nothing. The read returns `lina_agent`, `watch_agent` and `person_name` when they are set, and leaves
each out when it is not. They are not keys of `settings`, so a patch cannot set them.

The person's picture is the file `<LINA_HOME>/person/avatar.png` or `.jpg`. It is a PNG or JPEG of at most 1 MB, and
a link out of that folder is no picture. `GET /api/lina/person/avatar` serves it as stored, the way an agent's picture
is served. The settings read includes `person_picture: true` only when that file is a picture.

The settings `ETag` is the revision and a hash of its settings. When `lina_agent`, `watch_agent`, a name or a picture
is set, the hash covers those too, so a later read is not a 304 of the previous body. With none of them set, the hash
is of the settings alone.
