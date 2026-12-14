# Spool ingest, external channels, and roster

> Architecture: [Core domains](../../ARCHITECTURE.md#core-domains), [Core domain rules](../../ARCHITECTURE.md#core-domain-rules)

Read-only external message ingestion and owner-confirmed identity linking live in the `memory` schema (`channel_accounts`, `channel_rooms`, `channel_messages`, `channel_passes`, `channel_silences`, `people`, `person_links`, `link_proposals`, `link_answers`, `people_joined`). Only the database owner connection (`LINA_STORE_OWNER_DSN`) writes these tables. `lina_app` uses `memory.channel_extract_next(text)`, `memory.add_channel_line(...)`, and `memory.channel_notices_due(now)` for intake and notices.

## Spool ingest (`lina-core keep <spool>`)

Imports external message spool files idempotently into memory (`lina-core serve --spool <file>` runs this every 5 minutes via `LINA_STORE_OWNER_DSN`):
- Validates `version=1`, `uid=sha256`, and an allowed `source`.
- Tracks offsets in `external_message_cursors` and deduplicates by `messages:<uid>#digest`.
- Masks secrets and URL credentials with `permissions::redact::file_content` before storing.

## Channel import and poll tracking (`LINA_STORE_OWNER_DSN`)

- `lina-core keep channels <export file>`: atomically imports JSON-line messages (`channel`, `account`, `room`, `room_name?`, `id`, `sender`, `sender_name?`, `sender_phone?`, `sender_mail?`, `ts`, `text`, `attachments?`), masks strings via `permissions::redact::file_content`, sets `read_since` on owner accounts (`live = ts > read_since`), skips `left_out` rooms, and writes identity-linking candidates to `memory.link_proposals`.
- `lina-core keep channels leave-out <channel> <account> <room>`: excludes a room permanently and cascades to delete its stored messages and derived Brain lines.
- `lina-core keep channels pass|failed <channel> <node> <at> <messages|code>` and `held|lift <channel> <node>`: records poll health. Refusal codes (`sign_in_refused`, `grant_refused`, `challenge`, `signed_out`, `rate_limited`) set `held_at` and emit `channel_failing` or `channel_silent` notices when `channels.<name>` is enabled.

## Identity linking (`roster`)

- `lina-core roster answer <pair> same|different|later` and `lina-core roster split <channel> <account>`: confirm or split external accounts into owner-approved identities (`crates/lina-core/src/memory/people.rs`). Identity linking always waits for owner confirmation. Triggers keep `memory.pages.roster_person` synced (`owner` / `roster:<n>`).

`memory.channel_extract_next` feeds unread `live` messages from rooms where the owner participated to the extract refiner, which inserts `external`-grade lines with `chan:<id>` sources ([pages.md](pages.md#background-refiners)).

Nightly promotion uses `memory.promotion_sources(line)` to read message IDs and room references for an external line the agent can read. It includes live channel messages from participating rooms and kept messages from conversations. The function runs with the owner's rights and gives `lina_app` no table access or channel text. The model sees the fact and the sources with distinct `channel:` and `conversation:` room labels. `memory.confirm_line(line, id, true)` checks a channel source on the same page and records it in `confirmed_by_channel` and the confirmation event. Messages from one room and copied messages cannot confirm each other. Removing the confirming channel message clears its confirmation.

## Channel search and open

`search` takes optional `channel` and `person` parameters to query channel messages via `memory.search_channels(terms, by_channel, by_person, n)`, and `open` reads `chan:<id>` via `memory.open_channel_message(id, at, chars)`. Both return channel text only inside `<external-data>` quoted blocks, never in `talk.messages` or plain hit fields. A confirmed person in `memory.people` resolves to every linked account across channels in time order; an unlinked name matches at most one account. `memory.add_channel_line_sources(page, who, at, text, sources bigint[])` allows a conclusion to cite multiple channel messages from distinct non-owner accounts only when those accounts are linked to one confirmed person. `lina-core roster split` deletes any conclusion (`memory.lines`) that cited both sides of the split (via `line_channel_sources` or `confirmed_by_channel`) and stales affected compiled truths.
