# Pairing

Each device of the app gets its own app token by a pairing step, and the owner can take one device's token back
without touching the others (lina#1424). On a device already in the app the person names the new device and starts a
pairing; the app shows a code, and the person types it on the new device, which trades it for its own token.

Migration `0169_pairings.sql` adds the table.

| Table | What it holds |
| --- | --- |
| `work.pairings` | one pairing: its id, its `name`, and when it was created, paired and taken back. The store holds only the sha256 of its code and of its token. A row is in one of three states: pending (`code_sha256` and `code_until` set, `token_sha256` and `removed_at` null), paired (`code_sha256` and `code_until` null, `token_sha256` and `paired_at` set) or removed (`code_sha256`, `code_until` and `token_sha256` null, `removed_at` set). `token_sha256` is unique. `lina_app` can read, add and change rows but not delete them |

## The record functions

They are functions of the work record (`crates/lina-core/src/work/pairing.rs`). Each one that changes a row takes the
events advisory lock first and appends one `work` event of kind `pairing` with the pairing's id; the two reads take
no lock and append no event.

- `pairing_start(transaction, name, code, valid)` adds a pending row with the sha256 of `code`, good until `valid`
  from now, and answers its id.
- `pairing_redeem(transaction, code, token)` pairs the pending row whose code is `code` and whose time has not
  passed: it clears the code, stores the sha256 of `token` and sets `paired_at`. It answers the pairing's id and name,
  or none for a code that is unknown, used or past its time.
- `pairing_remove(transaction, id)` clears the code and the token of a pending or paired row and sets `removed_at`.
  It answers false, and changes nothing, for a row that is missing or already removed.
- `pairing_by_token(transaction, token)` answers whether `token` is the token of a paired row that is not removed.
- `pairings(transaction)` answers the paired rows that are not removed, oldest paired first, each with its id, name
  and `paired_at`.

## The paths

The four paths are in [`docs/api/settings-client.yaml`](../api/settings-client.yaml). Bodies and answers are JSON,
and a refusal has the contract's `Error` shape.

- `POST /api/lina/pairings` takes `{name: <text>}`. It needs the token and is behind the owner-device gate (403
  `not_owner_device`, [settings.md](settings.md)). The name is trimmed and must be 1 to 64 characters, else 400
  `invalid_name` `name must be 1 to 64 characters`. It answers 200 `{ok: true, id, name, code, expires_in: 600}`.
  The code is 10 characters from `ABCDEFGHJKLMNPQRSTUVWXYZ23456789`, works once, and lasts 600 seconds.
- `POST /api/lina/pair` takes `{code: <text>}`. It is the one app path that needs no token. The code is normalised
  before the lookup: only its ASCII letters and digits are kept, upper-cased, so `abcde-fghjk` matches `ABCDEFGHJK`.
  A body that is not `{code: <text>}` is 400 `invalid_code` `the body is {"code": text}`. A code that is unknown,
  used or past its time is 401 `bad_code` `the pairing code is unknown, used or past its time`. It answers 200
  `{token, id, name}`. The token is 32 random bytes in hex; the store keeps only its sha256, and only this answer
  carries it.
- `GET /api/lina/pairings` needs the token. It answers the paired devices that are not removed, oldest paired first,
  as `{version, at, pairings: [{id, name, paired_at}]}` with `paired_at` in epoch seconds, and an ETag as the other
  reads do.
- `POST /api/lina/pairings/{id}/remove` needs the token and is behind the owner-device gate. It takes back a pending
  or paired pairing and answers 200 `{ok: true, removed}`. `removed` is false for an id that is not a uuid, names no
  pairing, or names one already removed, so a second call leaves the same state.

## The token check

A request passes the token check when `X-Hermes-Session-Token` is `LINA_APP_TOKEN` or the token of a paired device
that is not removed. `LINA_APP_TOKEN` still passes: it is the operator's token, the first device starts with it, and
`lina-telegram` uses it. A paired token is looked up in the store on every request, so a token taken back is refused
`401 unauthorized` on the next call. A store error answers the store's refusal. An events socket that is already open
stays open until it closes ([events.md](events.md)).

The code and the token travel only in a body or the header, never in an address or a log line.
