# Push

The core pushes a question to the person to the owner's subscribed devices as Web Push (lina#1107), per
[`docs/api/push-client.yaml`](../api/push-client.yaml). The code is `crates/lina-core/src/serve/push.rs` (the key and
the two subscription paths), `serve/push/sender.rs`, `serve/push/message.rs` and the record functions of
`crates/lina-core/src/work/push.rs`.

## The key

`LINA_PUSH_VAPID_PRIVATE_KEY` is the base64url of a raw 32-byte P-256 private key. `lina-core serve` reads it once,
when it starts; without it, or with a value that is not such a key, push is off: `GET /api/lina/push/key` answers
`enabled: false`, subscribing answers `503 push_off` and no sender runs. Only the sender holds the private half; it
is never logged, written or returned. `GET /api/lina/push/key` returns the public half, which the app subscribes with.

## The tables

Migration `0049_app_writes.sql` adds two tables. The functions of `work/push.rs` are their only writers, and they
append no event: a push changes nothing the app reads.

| Table | Holds |
|---|---|
| `work.push_subscriptions` | One device to push to: its endpoint, its P-256 key `p256dh` and `auth` secret, and when it expires. The id is the first 32 hex digits of the sha256 of the endpoint, so the same endpoint again refreshes its row. |
| `work.pushes` | What a device shows now: for each tag, the last `show` message its push service accepted. Removing a device removes its rows. |

- `push_subscribe(endpoint, p256dh, auth, expires)` adds the device or refreshes its keys and expiry, and says
  whether it is new. A new device is recorded as shown every message wanted now, so it hears of changes from then on
  and is not sent what is already open.
- `push_unsubscribe(endpoint)` removes it.
- `push_owed()` first forgets the devices past their expiry, then returns what each device is owed: a `show` for each
  wanted tag whose shown message differs or is missing, and a `close` for each shown tag that is no longer wanted.
- `push_shown(subscription, tag, message)` records what a push service accepted: the `show` message, or none for a
  `close`. `push_gone(subscription)` removes a device.

`POST /api/lina/push/subscriptions` takes the browser's `PushSubscription.toJSON()`. The endpoint must be `https` on
a known push service host (`fcm.googleapis.com`, `android.googleapis.com`, or a host ending in `.push.apple.com`,
`.push.services.mozilla.com` or `.notify.windows.com`), with no user, the default port and at most 2048 characters,
so a client cannot make the core post to an address of its choosing. `p256dh` must be a 65-byte P-256 point and
`auth` 16 bytes, base64url with or without padding. Anything else is `400 invalid_subscription`.
`POST /api/lina/push/subscriptions/remove` takes `{endpoint}`. Neither path is behind the owner-device gate; both
need the token, as every path does.

## What pushes

Only a question to the person: each open to-do of the work record that is shown, which is each row of `work.items`
with `on_person`. A held judgement is not pushed until a pass shows it ([goal.md](goal.md#held-judgements)).
One SQL read builds every wanted message whole: the tag `todo:<item id>`, the kind `ask`, the item id as
the target, the item's `since` as `at`, the item's title, and as the body the keeping agent's name, then ` · ` and the
goal's title when the to-do has a goal. Title and body are cut to 300 characters. A change of the to-do changes its
message, so it is sent again under the same tag; an answered to-do is no longer wanted, so its tag gets a `close`.
An agent's reply to the person's word and a stopped task are not pushed: the core's record has no source for them
yet. Nothing marks a notice read.

## The sender

One task, started with `lina-core serve` when there is a key. It sweeps once at start, then whenever
`memory.events` gained a `work` event since its cursor, and again 60 s after a sweep that left something owed. It
follows the events as the events socket does: the store's wake, and a read every 3 s for writes of other processes.
A wake alone never starts a sweep, since the sweep's own commits wake the store.

A sweep sends what `push_owed` returns, each device in tag order. Each message is encrypted per RFC 8291
(`aes128gcm`, one record, a new sender key and salt each time) and signed per RFC 8292 (an ES256 JWT with `aud` the
endpoint's origin, `exp` 12 hours on and `sub` `https://github.com/lina-system/lina`), with `TTL: 86400`,
`Urgency: high` and a `Topic` hashed from the tag, so a push service replaces a message it has not delivered yet. A
2xx answer is recorded with `push_shown`. A 404 or 410 removes the device with `push_gone`. Any other answer, or none
within 15 s, is one line on stderr that names only the endpoint's host and the status, and the device gets nothing
more until the next sweep.

## What a restart does

The sender keeps no state of its own: what each device shows is a row of `work.pushes`, written only after its push
service accepted the message. A core that starts again sends each device the difference between the open to-dos and
those rows, so what changed while it was down goes out once and nothing it already sent goes out again. A message
whose answer was lost when the core stopped is sent again, and the device replaces it under the same tag.
