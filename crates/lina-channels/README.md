# lina-channels

Collects, excludes, searches and shows messages of outside messengers. It stores nothing itself:
`ChannelStore` is the boundary to Psyche's storage, and `MemoryChannelStore` implements it for tests.

## Collector plugins

A collector that does not belong in this repository runs as a program of its own.
LINA starts it once per pass with `PluginCommand`, by absolute path and with only the environment
variables its settings name. Everything on standard error is dropped.

LINA writes one line to the plugin's standard input:

```json
{"type":"read","version":1,"source":"example/owner","cursor":null,"excluded_rooms":["family"]}
```

- `source` is the connected account. The answer must repeat it.
- `cursor` is what the plugin returned last time, or `null` for the first pass.
- `excluded_rooms` must not be read. LINA drops their messages anyway, and does not start a plugin
  for an excluded source.

The plugin answers on standard output in UTF-8, one JSON object per line
([example](tests/fixtures/plugin-batch.jsonl)):

1. **`batch`** comes first, with `version` and `source`.
2. **`message`** follows for each message. `room`, `native_id`, `author.id`, `timestamp_us` and
   `body` are required. `room_name`, `author.name`, `edited_us` and `attachments` (`name`, `kind`,
   `size`) are optional. Times are microseconds since the Unix epoch.
3. **`status`** ends the batch. Output without it counts as cut off, and later lines are ignored.

| `status` | Meaning |
| --- | --- |
| `ok` | Everything asked for was read. No message then means that there is none. |
| `partial` | Some of it is missing. `code` says why. |
| `failed` | Nothing could be read. `code` says why. |

`code` is `auth_expired`, `credential_missing`, `grant_refused`, `rate_limited` or `unavailable`.
Any other value becomes `other`, so an error text cannot carry a secret into a log. `ok` and
`partial` may give a `cursor`, which LINA stores together with the messages.

- **Identity.** A message is named by `source`, `room` and `native_id`, so sending it again is safe.
  Give an edited message its `edited_us`, or the edit counts as a copy.
- **Refused items.** A broken line, or a message whose time is more than five minutes ahead, is
  counted and skipped. An `ok` pass with refused items becomes `partial`.
- **Limits.** 1 MiB per line, 64 MiB and 10,000 messages per batch. Send more in the next pass.
- **Threads.** A thread with an id of its own is a room of its own. Excluding the room it started
  in does not exclude it.
