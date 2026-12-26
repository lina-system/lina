# Spool ingest, external channels, and roster

> Architecture: [Core](../ARCHITECTURE.md#core) · [Services](../ARCHITECTURE.md#services)

The `channels` domain covers outside messenger accounts, rooms, messages, and delivery. Its module lives in `core/src/channels` and its records in the `channels` schema. [channels.yaml](../../contracts/openapi/channels.yaml) defines the intake, coverage and left-out room routes, which `core/src/channels/routes.rs` serves.

Outside accounts, rooms, messages, poll health and import progress live in `channels.accounts`, `channels.rooms`, `channels.messages`, `channels.passes`, `channels.silences`, `channels.backfills` and `channels.collector_names` (migration `0384` moved the first five out of `memory`). Owner-confirmed identity linking stays in `memory` (`people`, `person_links`, `link_proposals`, `link_answers`, `people_joined`) and reads senders through `channels::records`. Only the database owner connection (`LINA_STORE_OWNER_DSN`) writes these tables. `lina_app` has no grant on them. It uses `channels.extract_next(text)`, `channels.extract_history_next(text)`, `channels.add_line(...)`, `channels.notices_due(now)` and `channels.refusals()`.

## Which rooms are included

Every room of a connected channel is included from the first message stored for it, a shared mailbox too. Only the owner leaves a room out, one room at a time, with `lina-core keep channels leave-out <channel> <account> <room>`. This deletes the room's stored messages and what was derived from them, and later passes and imports store nothing for it. No reader or setting leaves a room out by itself.

Other domains read messages through `channels.included_messages()`, which returns messages of included rooms only. A message from before the account was connected counts there like a later one: refinement, confirmation, to-do evidence and search use both, and both are eligible for room summaries ([#1932](https://github.com/lina-system/lina/issues/1932)). Refinement and channel confirmation also ask that the owner has written in the room.

## Spool ingest (`lina-core keep <spool>`)

Imports external message spool files idempotently into memory (`lina-core serve --spool <file>` runs this every 5 minutes via `LINA_STORE_OWNER_DSN`):
- Validates `version=1`, `uid=sha256`, and an allowed `source`.
- Tracks offsets in `external_message_cursors` and deduplicates by `messages:<uid>#digest`.
- Masks secrets and URL credentials with `permissions::redact::file_content` before storing.

## Channel import and poll tracking (`LINA_STORE_OWNER_DSN`)

- `lina-core keep channels <export file>`: atomically imports JSON-line messages (`channel`, `account`, `room`, `room_name?`, `id`, `sender`, `sender_name?`, `sender_phone?`, `sender_mail?`, `ts`, `text`, `attachments?`), masks strings via `permissions::redact::file_content`, sets `read_since` on owner accounts (`live = ts > read_since`), skips `left_out` rooms, and writes identity-linking candidates to `memory.link_proposals`.
- `lina-core keep channels leave-out <channel> <account> <room>`: excludes a room permanently and cascades to delete its stored messages and derived Brain lines.
- `lina-core keep channels backfill`: imports [earlier messages](#earlier-messages) once.
- `lina-core keep channels pass|failed <channel> <node> <at> <messages|code>` and `held|lift <channel> <node>`: records poll health. Refusal codes (`sign_in_refused`, `grant_refused`, `challenge`, `signed_out`, `rate_limited`) and `credential_missing` set `held_at` and emit `channel_failing` or `channel_silent` notices when `channels.<name>` is enabled. See [refused sign-ins](#refused-sign-ins) for the ones that also alert.
- `POST /api/lina/channels/intake` (owner device, `X-Lina-Token`): HTTP intake used by LINA Helper on the owner's Mac. Stores new messages idempotently through the same owner-store batch path as `lina-core keep channels` (deduplicating identical messages handed in from multiple Macs by `(room_id, key)`), updates identity-linking proposals, and records every pass in `channels.passes` -- including empty (`0`-message) passes and failed passes (`key_mismatch`, `grant_refused`, `store_missing`, `store_unreadable`, `rooms_unknown`).
- `GET /api/lina/channels/left-out?channel=<channel>` (owner device): the account and key of each room the owner left out. LINA Helper asks it before it reads KakaoTalk.
- `POST /api/lina/channels/left-out` (owner device) with the JSON body `{"channel": "messages", "rooms": ["<room>", ...]}`: answers `{"rooms": [...]}` with those of the named rooms that are left out, each exactly as given and in the order asked. Stored room keys are masked, so the list from `GET` holds a masked key where the mask changes an id, and a caller cannot compare its own id with it. Here the core masks the given id and matches it as its own readers do, by channel and room without the account. A room the core does not know is not left out. A mail room is only known together with its account, so `mail` is refused with `400`. A list that is empty or longer than 500 rooms is refused with `400`, a body over 64 KiB with `413`. LINA Helper asks it before it reads Messages and before it sends each batch of either messenger. If the lookup fails, the answer is `500` and names no room, so a caller must not read it as "not left out". Room ids travel only in the body: the core writes none of them to a log, an error or a row. The answer carries `Cache-Control: no-store`.

## Earlier messages

`lina-core keep channels backfill` brings an account's messages from before it was connected (`ts <= read_since`) into its rooms. `lina-core serve` runs the same import in its own process every 5 minutes, with or without `--spool`, after the `keep` pass. It reads the messages that `lina-core keep <spool>` already stored in `talk.messages` and changes none of them. It opens no spool file and calls no messenger.

- **Matching:** a stored message belongs to the connected account with its `platform` and `account` (`imessage` in the collector is the channel `messages`). For KakaoTalk the SHA-256 of the account's user id counts as the same account. The collector can also store a name of its own. `lina-core keep channels collector-name <channel> <account> <name>` says which connected account that is, and the next import scans the account again. In Messages the collector writes the owner as `me`, which becomes the account. A name cannot be taken back, and what it brought in stays, also beside the copies another account later imports as its own, so check it first. A name that is the key of another connected account, or its SHA-256 for KakaoTalk, is refused, and is no longer used once such an account is connected. A message that names another account, or none, stays out, and `backfill` prints how many there are for each name. A Discord message without a numeric channel id also stays out. An account stays connected when its channel is switched off in the settings, so its stored messages are still imported.
- **Order and progress:** all accounts advance together, newest first, in batches of at most 500. A batch and the place it reached (`channels.backfills`) commit together, so an interrupted run resumes there. Earlier messages the collector stores while an account's import is under way follow once that import has ended. The server runs one import at a time. A message key a room already holds is not stored again or changed.
- **Daily allowance:** the import adds no more messages than today's 2,000 extraction calls have left beside the earlier messages already waiting. A message in a room the owner never wrote in costs no call and does not count, so such messages have no daily limit. If the import then finds a message the owner wrote in that room, all its earlier messages wait at once and the import pauses until the refiner has worked them down. The refiner checks the 2,000 before each call, so the day stays within them. It takes earlier messages newest first, and only when no newer input waits.
- **Forgetting:** a forgotten message, a left-out room and a forgotten page do not return through the import. Forgetting an imported message removes the channel's copy and what was drawn from it. The collector's original in `talk.messages` stays until those messages move to `channels` (lina#1912).

A stored message can also answer a request that intake filed as a to-do. The core then links it to that to-do in the same transaction ([goals.md](goals.md#questions-nobody-answers)).

## Refused sign-ins

When an account refuses the sign-in (`sign_in_refused`, `signed_out`) and the channel had a good pass on that node before, its notice also gets one [`risk` alert](goals.md#outgoing-notifications-and-pacing), written with it. The first failed pass after the account last worked names the failure (`failing_since` in `channels.passes`): lifting the hold and being refused again adds a notice and no second alert, also when a good pass from before the failure is reported late. The alert closes at the next good pass after the failure. Lifting the hold alone does not close it.

The core's readers record `credential_missing` when secrets are off, or the vault item or its field is missing or unusable. No account refused anything then, so the channel is held and there is no alert. The other refusal codes stay ordinary notices too.

## LINA Helper readers on macOS

LINA Helper (`services/helper/macos`) reads KakaoTalk and then the Mac's Messages (`chat.db`) directly on the owner's Mac on a 10-minute cadence when policy grants `channels.read`:

- **Read-only copy:** Each pass copies the store and its `-wal` and `-shm` siblings into a private `0700` temporary directory, opens only the copy read-only, writes nothing to an app's files, and deletes the temporary copy when the read ends. Each copy holds a lock while it is in use. If Helper itself ends during a read, the copy stays until the next start of the channel readers, which deletes every copy whose lock is free and leaves those another running Helper uses. A copy left by a version without this lock is not deleted. No store file leaves the Mac, and Helper never signs in to any account.
- **KakaoTalk:** The encrypted SQLCipher store is decrypted in memory only. The 32-byte key is derived on that Mac from the Mac's hardware UUID (`IOPlatformUUID`) and the account's user ID (PBKDF2-HMAC-SHA256, 100,000 rounds), wiped from memory after decryption, and never stored, logged, or sent to the core.
- **Messages:** Reads iMessage, RCS, and SMS, and hands in every room, also one the owner never wrote in. Sign-in codes sent by SMS are therefore stored and searchable like any other message. Attachments carry only `{name, kind}` metadata.
- **Left-out rooms:** Helper reads and sends no message of a room the owner left out. For Messages it lists the ids of the rooms with new messages it could hand in, asks the core which of them are left out, and reads the others from the same copy. A chat that appears in between waits for the next pass. Room ids are compared byte for byte. A message that is in a left-out room and in another one is read and sent as part of the other. In Messages a room is one chat of one service, so leaving out a person's iMessage chat does not leave out an SMS chat with the same person. For KakaoTalk it fetches the list of left-out rooms, and the query on the copy skips them. The account is not compared, so a KakaoTalk chat left out under an earlier account is skipped under the current one too. Before each batch Helper asks about the rooms in it and drops the messages of those left out since. A longer question is split at 500 rooms or 64 KiB, and a pass without new rooms asks nothing about them. Any answer other than `200`, or 15 seconds of silence, counts as no answer, also from a core that does not know the question yet: Helper then reads or sends nothing more, the pass fails as `rooms_unknown`, and the cursor stays. A message in several chats has one row ID, so the cursor passes it only after all of its chats are handed in, and the core drops a copy it is given again. Both stores are still copied whole, and KakaoTalk's, which is one encrypted file, is decrypted whole in memory.
- **Failure and empty pass reporting:** Every 10-minute pass is reported to `POST /api/lina/channels/intake`, including passes with no new messages. Unopenable stores (key mismatch after a new Mac or reinstall, revoked Full Disk Access, missing or unreadable store) are reported as failed passes with channel and machine, never passed over.
- **Data boundary:** Text read from channels is external source material. The core passes channel text to models only inside `<external-data>` blocks marked line by line (`> `), never as the owner's words.

## Channel readers (Discord, mail, Slack, calendar)

### Where the readers run and why

The Discord, mail, Slack, and calendar readers (`core/src/channels/readers/`) run as a 10-minute background routine inside `lina-core serve` rather than as a separate daemon beside the core:

- **Single credential boundary:** only the core holds the install vault (`--secrets` and `LINA_SECRETS_TOKEN`). Running the readers in the core keeps sign-in tokens inside one process and avoids handing vault access or raw secrets to another program.
- **Single database writer:** only the core holds `LINA_STORE_OWNER_DSN` to write the `channels` tables. A separate daemon would require either its own owner DSN or new HTTP ingest and pass-reporting endpoints.
- **No local device dependency:** unlike `lina-helper` on macOS (which must run on the owner's Mac to read local KakaoTalk and Messages stores), Discord, mail, and Slack are HTTPS APIs directly reachable from the core host.

### Settings and vault sign-in

Each reader runs only when both switched on in `settings.channels.<name>` (`true`) and configured in `settings.channel_readers.<name>`:

- `item` (required): vault item title in the install vault; never a secret value in settings or files.
- `field` (optional, default `credential`): vault field label holding the read-only token.
- `account` is required for Discord and calendar. Use the person's Discord user ID for Discord so rooms belong to the person. Use a specific calendar ID for calendar.
- `shared_mailboxes` (`mail` only, optional): accepted for settings saved by earlier releases and without effect. A shared mailbox is [included](#which-rooms-are-included) like any other.

### Read-only call sets and pass reporting

Each reader has its own module, allows only HTTP `GET`, skips `left_out` rooms, and makes at most 50 calls per pass. Calendar uses a sync token. Message readers resume from stored messages and reader state. Non-secret pagination and room-traversal continuation state is carried across passes (`channel-readers-state.json` under the core home) so hitting the per-pass call cap never skips older mail or Slack pages or starves later rooms. Right before each call that returns messages or calendar events, the reader looks up again whether the room or calendar is left out, so one left out during a pass or while its pages are queued is not read any more. If that lookup fails, the pass ends. Passes are recorded in `channels.passes` under node `core`. A revoked grant (`401`, `403`, `429`, or Slack auth/scope errors) records a refusal code (`sign_in_refused`, `grant_refused`, `rate_limited`), sets `held_at`, and stops further passes until lifted. So does a credential the vault does not hold (`credential_missing`).

**What leaving out a room means for a provider:** no reader asks for the content of a left-out room, which is its messages, mail text or events. Metadata needed to tell what may be read can still name it. Each reader below says what its provider still returns. The reader drops such an entry, and once it knows the room, it makes no further call about it. One exception: a mail count that is already running can still ask for the metadata of a thread left out meanwhile. A room can be left out only once the core has stored something from it, and it stores at the end of a pass. Until then the command finds no such room. So a calendar cannot be left out during its first pass, which can read up to 50 pages. Ids that the mask turns into the same text count as one room.

- **Discord (`readers/discord.rs`):** bot token (`Authorization: Bot`), server text and announcement channels only (no direct messages), rooms owned by `channel_readers.discord.account`. Allowed calls: `GET /users/@me/guilds`, `GET /guilds/{guild_id}/channels`, `GET /channels/{channel_id}/messages`. The list of a server's channels names a left-out one with, among other settings, its id, type, name, topic, category, permission overwrites and last message id. Discord leaves a channel out of that list only if the bot has no permission to view it there.
- **Mail (`readers/mail.rs`):** account read-only OAuth token (`Authorization: Bearer`), inbox and sent with `nextPageToken` pagination, shared mailboxes included, keeping attachments as `{name, kind}` only. Allowed calls: `GET /gmail/v1/users/me/profile`, `GET /gmail/v1/users/me/messages`, `GET /gmail/v1/users/me/messages/{id}`. When the list does not name a message's thread, a metadata call with only the thread, labels and date comes before the body. A message whose thread stays unknown is counted as unavailable and its body is not read. Scheduled mail counts use metadata calls only. Each message list, those of the counts included, names the message id and thread id of mail in a left-out thread, because the mail search has no filter for a thread. If the list does not name the thread, the metadata call also returns that message's labels and date.
- **Slack (`readers/slack.rs`):** user token with read grants (`Authorization: Bearer`), channels the user is in and direct messages, draining `conversations.history` pagination before advancing the room watermark. Allowed calls: `GET /auth.test`, `GET /users.conversations`, `GET /conversations.history`. The conversation list names a left-out one with, among other settings, its id, name, earlier names, topic, purpose, creator and creation time. The name and purpose of a group conversation name its members. A direct message comes with the other person's id. Its only filter by the user's choice is for conversations muted in Slack, which are not the ones left out here, so the reader does not use it.

### Calendar reads (lina#1463)

The calendar reader takes one explicit Google Calendar ID in `channel_readers.calendar.account`. The `primary` alias can refer to a different calendar after a sign-in change. The reader expects a vault `item` with a `calendar.events.readonly` grant. The optional `field` defaults to `credential`. Enable `channels.calendar` to run the configured reader on the same ten-minute schedule as mail.

The only provider request is `GET /calendar/v3/calendars/{calendarId}/events`. It returns events, so a pass makes no request for a left-out calendar, and no provider list names it. The reader refuses redirects. `calendar::probe` requests one entry and validates the list without changing the cursor. Nothing in the core calls it yet, and it does not ask whether the calendar is left out. An empty `items` array is valid. Missing items, a profile, and a refusal fail the read.

`CalendarState::coverage` reports the selected calendar's sync progress in Unix seconds. These bounds describe changes the reader checked. They cannot establish that no appointment occurred on a given day. `through` is the start of the last scan that reached a final sync token. `in_progress_since` identifies an unfinished scan. A partial read can succeed without extending coverage. On HTTP 410 the reader starts a new snapshot. Only its last page identifies missing events. `last_gap` records the latest interval whose intermediate changes the provider can no longer establish.

Each calendar is one room. Search and open use the room label `Calendar` so the configured calendar ID stays out of the source line. Each event keeps its ID across edits. A deleted event becomes `cancelled`. An event missing from a fresh snapshot becomes `unavailable`. The message date records the update time so a future appointment cannot shift the roster window. The searchable text includes the local start, exclusive end, and time zone. `search` with `channel` set to `calendar` returns external quotes. `open` reads the `chan:` reference with grade `external`.

A cancelled occurrence keeps its original start time or all-day date. The reader links it to its series across pages and restarts. Even if only the exception arrives, the series keeps its recurrence rule and lists the cancelled start on the same reference. Restoring that occurrence removes its cancellation from the series.

### Owner read coverage (lina#1449, lina#1463)

`GET /api/lina/channels/coverage` reads saved progress without contacting the provider. It requires the session token and an owner device. The server returns `401` for a missing or invalid token and `403` for another device. A successful response carries `Cache-Control: no-store`.

`channels.mail` and `channels.calendar` describe enabled, configured readers. The server omits disabled or missing readers and excluded calendars. The response has no account identifier, so clients cannot match the status to an individual account on another screen.

| `status` | Evidence |
| --- | --- |
| `uncollected` | No successful pass is recorded. |
| `unknown` | The server cannot match a previous success to the current reader. This includes a restart before the first verified read, a configuration change and a mismatch between the saved cursor and the pass record. |
| `failed` | The latest read failed or the reader is on hold for this connection. |
| `read` | The saved progress matches a successful pass on this server for the current mailbox or calendar. |

Mail includes progress only for `read`. A failed calendar read can retain verified progress for the same calendar if the reader is still active. `last_success` gives the pass time and `last_pass_items` counts items handed to intake. A zero count can occur during pagination. `in_progress` marks an unfinished scan. `completed_through` is the upper bound of the last completed scan in Unix seconds, or `null` before one completes. `last_gap` is `null` if no gap was recorded. For mail it otherwise reports `kind: unavailable`, a positive `count` and the scan bounds `after` and `before` in Unix seconds. `after` can be `null` for an initial scan.

For calendar, a completed replacement scan after an expired sync token reports `kind: unknown_history` with `after` and `before` in Unix seconds. There is no count because the intermediate changes are unknown. An empty search alone cannot establish whether a reader ran or whether a period contained any mail or events.

### Mail read failures and gaps (lina#1369)

A mail list response must contain a message array, a zero `resultSizeEstimate`, or a nonempty `nextPageToken`. A profile alone fails the list read. The failed pass leaves `channels.passes.good_at` and the saved cursor unchanged. The next pass resumes from that cursor. A successful pass can still have pages or messages left to fetch.

In `channel-readers-state.json`, `mail.watermark` advances only when the reader finishes both labels and all pending messages. If a listed message returns HTTP 404, the reader continues and counts it as unavailable. `mail.last_gap` keeps the latest completed interval with unavailable messages, including its `after` and `before` bounds in Unix seconds and the `unavailable` count. A null `after` means the reader had no lower bound.

### Retry a held mail read (lina#1382)

When a profile identifies the account and listing messages returns HTTP 401 or 403, the core can offer a retry on the existing failure notice. A registered owner device calls `GET /notices/{id}/mail-recovery` for the question. The same device can send `POST` to that path with the returned `attempt` and `retry: true` once within five minutes. Reading or dismissing the notice triggers no mail request. This flow creates no additional outgoing notice or to-do.

The core compares the current profile with the account that failed, then requests at most one inbox entry. Only a valid list response releases that specific hold. The next scheduled pass resumes from the saved cursor. A failed retry leaves the hold in place and the owner can request a fresh attempt on the same notice.

The account comparison and attempt live in memory. A core restart, a change to the mail reader configuration, or a missing profile leaves the hold in place without offering a retry. This operation does not sign in, grant access or return login credentials.

## Identity linking (`roster`)

- `lina-core roster answer <pair> same|different|later` and `lina-core roster split <channel> <account>`: confirm or split external accounts into owner-approved identities ([`core/src/memory/people.rs`](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/core/src/memory/people.rs)). Identity linking always waits for owner confirmation. Triggers keep `memory.pages.roster_person` synced (`owner` / `roster:<n>`).

`channels.extract_next` feeds unread messages from included rooms where the owner participated to the extract refiner, and `channels.extract_history_next` feeds the [earlier](#earlier-messages) ones after them. The refiner inserts `external`-grade lines with `chan:<id>` sources ([pages.md](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/pages.md#background-refiners)).

Nightly promotion uses `memory.promotion_sources(line)` to read message IDs and room references for an external line the agent can read. It includes channel messages from included rooms where the owner participated, earlier ones too, and kept messages from conversations. The function runs with the owner's rights and gives `lina_app` no table access or channel text. The model sees the fact and the sources with distinct `channel:` and `conversation:` room labels. `memory.confirm_line(line, id, true)` checks a channel source on the same page and records it in `confirmed_by_channel` and the confirmation event. Messages from one room and copied messages cannot confirm each other. Removing the confirming channel message clears its confirmation.

## Channel search and open

`search` takes optional `channel` and `person` parameters to query channel messages via `memory.search_channels(terms, by_channel, by_person, n)`, and `open` reads `chan:<id>` via `memory.open_channel_message(id, at, chars)`. Messages of up to 20,000 characters are found through the gram index `messages_grams`. Longer ones are listed by the partial index `messages_long` and checked one by one. Both return channel text only inside `<external-data>` quoted blocks, never in `talk.messages` or plain hit fields. A confirmed person in `memory.people` resolves to every linked account across channels in time order; an unlinked name matches at most one account. `memory.add_channel_line_sources(page, who, at, text, sources bigint[])` allows a conclusion to cite multiple channel messages from distinct non-owner accounts only when those accounts are linked to one confirmed person. `lina-core roster split` deletes any conclusion (`memory.lines`) that cited both sides of the split (via `line_channel_sources` or `confirmed_by_channel`) and stales affected compiled truths.
