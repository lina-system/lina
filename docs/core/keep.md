# Keep spool ingest

`lina-core keep <spool>` imports external message dumps idempotently into memory.

- **Envelope checks**: requires `version=1`, `uid=sha256`, and an allowed `source`.
- **Cursor & dedup**: tracks offsets in `external_message_cursors`; message digests keyed as `messages:<uid>#digest`.
- **Safety**: runs `redact::file_content` and masks URL credentials before storage.
