# Channels and the roster

Private channel messages live in schema `memory` (`channel_accounts`, `channel_rooms`, `channel_messages`, `channel_passes`, `channel_silences`) and owner-confirmed people live there too (`people`, `person_links`, `link_proposals`, `link_answers`, `people_joined`). Only the store owner connection writes them (`lina-core keep channels` / `roster`); `lina_app` gets USAGE/EXECUTE only on `memory.channel_extract_next(text)`, `memory.add_channel_line(...)`, and `memory.channel_notices_due(now)`.

## CLI commands (`LINA_STORE_OWNER_DSN`)

- `lina-core keep channels <export file>`: atomically imports JSON-line messages (`channel`, `account`, `room`, `room_name?`, `id`, `sender`, `sender_name?`, `sender_phone?`, `sender_mail?`, `ts`, `text`, `attachments?`), redacts strings via [keep.md](keep.md), sets `read_since` on owner `account`s (`live = ts > read_since`), skips `left_out` rooms, and proposes linking candidates into `memory.link_proposals`.
- `lina-core keep channels leave-out <channel> <account> <room>`: excludes a room and deletes its stored messages + derived memory lines.
- `lina-core keep channels pass|failed <channel> <machine> <at> <messages|code>` and `held|lift <channel> <machine>`: tracks poll health; refusal codes (`sign_in_refused`, `grant_refused`, `challenge`, `signed_out`, `rate_limited`) set `held_at` and emit `channel_failing` / `channel_silent` notices when `channels.<name>` is enabled ([notices.md](notices.md)).
- `lina-core roster answer <pair> same|different|later` and `lina-core roster split <channel> <account>`: links/splits accounts into confirmed people; `memory.pages.roster_person` tracks `owner` / `roster:<n>` joins via trigger (`crates/lina-core/src/memory/people.rs`).

## The extract refiner

`memory.channel_extract_next` yields `live` unread messages from rooms where the owner's account has participated, inserting `external`-grade lines via `memory.add_channel_line` with `chan:<id>` sources ([refine.md](refine.md#the-six-refiners)).
