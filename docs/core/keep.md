# Keep

`lina-core keep <spool file>` stores each external message of the collectors' spool raw, once, in `memory.messages`
(`crates/lina-core/src/keep.rs`). It runs on the owner's connection, `LINA_STORE_OWNER_DSN`, because `lina_app` may
not write a shared row. It prints one line: how many lines it read and how many rows it stored.

## When it runs

A person can run the command at any time. `lina-core serve` also runs it every 5 minutes, from the `keep` routine
([routines.md](routines.md#core-jobs)), when it has `--spool <spool file>`. The core starts the command as a child
process, which connects with `LINA_STORE_OWNER_DSN` from the core's environment. When the process ends, its output
goes to the core's standard error, and the refine loop wakes, so the extract refiner reads what was stored
([refine.md](refine.md#the-extract-refiner)). A run that fails also writes
`lina-core: the keep job ended with <status>`. Without `--spool` the job stores nothing, and the core says so when it
starts: `lina-core: no --spool: the keep job stores nothing`.

`lina-core keep channels <export file>` takes a channel export into tables of its own ([channels.md](channels.md)).

## What it reads

The spool is the append-only file the collectors write (`hermes_cli/sources/spool.py`). Each line is one JSON event.
The command reads under a shared lock on the file, so a line the collector is still writing stays out. It reads only
complete lines. A last line with no newline is left for the next run.

## The checks

Each line is checked before anything of it is stored:

- `version` is 1, `event_id` is 32 hex characters, and `messages` is an array of objects.
- Each message has the string fields `source`, `room_id`, `native_id`, `uid`, `author_id`, `text`, `ts` and
  `ingest_path`.
- `uid` is the sha256 of the compact JSON array `[source, room_id, native_id]`.
- `source` is one of `kakao`, `discord`, `line`, `imessage`, `mail` and `slack`.
- `ingest_path` is one of `archive`, `live` and `export`.
- `ts` is a time with a time zone.

A line that fails a check stops the run, and the run stores nothing. The error names the byte offset of the line and
the rule it broke. It holds no text of the line, which may hold an unmasked secret.

## The row

A kept message is a row with uid `messages:<uid>`, source `messages`, no agent, scope `agents` and role `user`. Its
author is `<source>:<author_id>` and its conversation is `messages:<source>:<room_id>`. The store's triggers give it
speaker `outside` and grade `external`. `native` keeps the collector's identity and thread fields, the link of a mail
or a Slack message, `platform`, `event_id` and `payload_sha256`. The platform's `raw` payload is dropped.

## Masking

Secrets are masked before the row is stored, with the redactor the core already has (`redact::file_content`). The
content, the author, the conversation and every string of `native`, keys included, are masked. A private key block is
masked too: each line it touches becomes the mask, as `read_file` shows it. The userinfo of a URL becomes `***:***`
and the value of a credential-named URL parameter (`access_token`, `code`, `sig` and the like) becomes `***`, last, as
the Python intake masked them, so a message it kept reads the same. NUL characters are removed.

## Versions

The digest of a message is the sha256 of the compact JSON of `[content, author, conversation, ts, native]`, keys
sorted. It is the digest the Python reader computes, byte for byte, so a store that Python fed gets no message twice.
A message whose uid is not stored, or is stored with the same digest, goes under its uid and is stored once. A message
whose digest differs is a new version under `messages:<uid>#<first 16 hex of the digest>`, and the old row keeps its
text. `memory.external_message_heads` names the current version for the Python readers.

## The cursor

`memory.external_message_cursors` holds, for each spool path, a byte offset and the sha256 of the bytes before it. The
cursor is only a shortcut. When the file still starts with those bytes, the read continues at the offset. In every
other case it reads from byte 0, and the digests keep the second read from storing anything new. The rows and the
new cursor of one run commit in one transaction. The run takes the same advisory lock as the Python reader, so the
two never read at once.
