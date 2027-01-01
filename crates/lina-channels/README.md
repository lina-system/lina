# lina-channels

Collects, excludes, searches and shows messages of outside messengers. It stores nothing itself:
`ChannelStore` of `lina-contract` is the boundary to Psyche's storage, and `MemoryChannelStore` implements it for tests.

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
`partial` may give a `cursor`, which LINA stores together with the messages. If storing fails, the
next pass gets the old cursor again.

A batch that is cut short gives a new `cursor` and `"has_more":true`, and LINA asks again at once from
there. `"has_more":false` ends the pass. Without the field, LINA asks again while a batch brings
messages and a new cursor. One pass ends after 100 batches or at its time limit, and the next one goes on.
LINA does not ask again at once after one of the codes above.

- **Identity.** A message is named by `source`, `room` and `native_id`, so sending it again is safe.
  Give an edited message its `edited_us`, or the edit counts as a copy.
- **Unsent messages.** Send the message again with an empty `body`, no attachments and the time it was
  unsent as `edited_us`. The stored text goes away and the message keeps its place in the room.
- **Refused items.** A broken line, or a message whose time is more than five minutes ahead, is
  counted and skipped. An `ok` pass with refused items becomes `partial`.
- **Limits.** 1 MiB per line, 64 MiB and 10,000 messages per batch. Send more in the next pass.
- **Threads.** A thread with an id of its own is a room of its own. Excluding the room it started
  in does not exclude it.

## Messages exports

`read_imessage_jsonl` reads rows of the Messages app on macOS (iMessage, SMS and RCS), one JSON object per line
([example](tests/fixtures/imessage.jsonl)). The fields have the names of the columns in its store:

| Field | From | |
| --- | --- | --- |
| `guid`, `date`, `text`, `is_from_me` | `message` | `guid` and `date` are required. |
| `date_edited`, `date_retracted`, `item_type`, `associated_message_type` | `message` | Absent counts as 0. |
| `chat_guid`, `display_name` | `chat` | `chat_guid` is `chat.guid` and is required. |
| `handle` | `handle.id` | The sender. |
| `attachments` | `attachment` | A list with `transfer_name` or `filename`, `mime_type` or `uti`, and `total_bytes`. |

- **Times** count from 2001, in nanoseconds or, on older systems, in seconds.
- **Text.** Newer systems often leave `text` empty and keep it in `attributedBody`. The exporter has to decode it.
  A row without text and attachments is refused, so the pass does not look complete.
- **Not messages.** Reactions, stickers on a message, votes and group events are left out and not counted as refused.
- **Unsent messages** (`date_retracted`) replace the stored text with an empty one.
- **Rooms.** One person can have a chat for each service. Excluding one does not exclude the other.
