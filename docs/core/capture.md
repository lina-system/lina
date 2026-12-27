# Capture (`capture`)

> Architecture: [Core](../ARCHITECTURE.md#core)

`capture` is the core domain for what the owner's devices collect outside a conversation. This page is its source contract ([#1965](https://github.com/lina-system/lina/issues/1965)). It says which domain keeps an original, how an original is named, who may call whom, and when an original goes.

**The base is built and no device source uses it yet.** Three parts describe running code: [Registry, writers and coverage](#registry-writers-and-coverage) ([#1966](https://github.com/lina-system/lina/issues/1966)), [What exists today](#what-exists-today), and the check under [Calls between domains](#calls-between-domains). Every other rule is a requirement on code that will be written, unless it says it is built.

## What `capture` owns

| `capture` owns | It does not own |
| --- | --- |
| The list of capture sources, each with its device, grade and raw retention | Messenger accounts, rooms and messages (`channels`) |
| Listening and reading sessions | Conversations and their attachments (`talk`) |
| Coverage and state of each source | Summaries, lines, pages, typed records and day pages (`memory`) |
| Never-capture rules and pause | Policy, approval and the masking rules (`permissions`) |
| The originals its sources collect, the text its extraction steps take from them (provisional, [#1972](https://github.com/lina-system/lina/issues/1972)), and the expiry of both | Cards and questions (`goals`) |

The sources are speech heard in a listening session, the text of a screen, finished typed text, the computer's sound as text, explicit imports such as "save to LINA" on the phone (photos and files are one source, text and links another), and the records of another capture tool.

A read of the source list may show messenger readers and conversation intake beside capture sources. It projects their own state. `capture` has no authority over a `talk` or `channels` original.

### Alternatives that lost

The owner chose a new domain on 2026-12-18 (D1 in #1965).

| Alternative | Why it loses |
| --- | --- |
| Widen `channels` and change the naming rule of [#1916](https://github.com/lina-system/lina/issues/1916) | A messenger has accounts, rooms, senders and delivery. A screen or a microphone has none of them, and needs sessions, never-capture rules and an expiry. The word `channel` would stop naming one thing. |
| Keep the originals in `memory` | `memory` would own both the source and what is refined from it. Its role is refined data only, and a withdrawal has to start with the owner of the original. |
| Make everything a `talk` turn | A turn is something said to an agent. A screen read or overheard speech is addressed to nobody, would fill the conversation, and must expire while the conversation stays. |

## Registry, writers and coverage

The code is in `core/src/capture`, the tables are in the `capture` schema, and the routes are in [capture.yaml](../../contracts/openapi/capture.yaml). Every route needs an owner device. Capture has no agent tool.

### The source registry

A source is one row of `capture.sources`. A new source of an existing kind needs a row and no code in the core.

| Column | Meaning |
| --- | --- |
| `instance` | The source instance of the [reference](#one-reference-for-every-original), unique for its holder |
| `kind` | `submission` (one item handed over on purpose), `periodic` (a reader that looks again every so often) or `stream` (a reader that hands over what it observes as it happens) |
| `observes` | What it observes, such as `screen`, `speech` or `typed_text` |
| `device`, `description` | Where it runs, and what the owner should know about it |
| `grade` | Always `external`. The store sets it, and a client cannot name one. |
| `raw_retention_days` | How long an original stays. Null keeps it until the owner deletes it. The expiry itself belongs to [#1967](https://github.com/lina-system/lina/issues/1967). |
| `never_capture` | The name of the never-capture rule set that applies. [#1969](https://github.com/lina-system/lina/issues/1969) adds the rules under that name. Until then it has no effect. |
| `stall_after_seconds` | How long a live source may go without a good read |
| `enabled` | The switch. A source that is off keeps nothing. |
| `switched_at` | When `enabled` got its value: at the last switch, or at registration |
| `first_read_at` | The earliest time it read. It outlives the originals. A read more than 30 days before it arrived comes from a wrong clock and counts from its arrival. |

A trigger appends every value of `enabled` with its time to `capture.switches`, which nothing can change later. It decides when a source was off. A source registered as off was off at all times before its first switch-on, so nothing observed before that is kept.

The switch has the core's clock and an observation has the device's, so a device whose clock is wrong is judged by the wrong times. With a clock ten minutes slow, what it observed in the first ten minutes after a switch-off is kept once the source is on again, and what it observed in the first ten minutes after a switch-on is refused.

`GET /capture/sources` lists capture sources beside the messenger readers and conversations. The application layer (`core/src/application/capture.rs`) composes it: `channels` and `talk` each project their own state, and `capture` calls neither. Their entries have no `id`, so no capture route can name one.

### One writer for each kind

`capture::writer` has `submission`, `periodic` and `stream`. Each masks the text and every field once through `permissions::redact::captured`, checks the whole batch, and only then calls `capture.keep_original`. `lina_app` has no other way to write an original. An event id or revision that carries a secret is refused, because two masked ids could become one. An id of digits alone is taken as a counter and is not checked. An observation in the future is refused too.

The mask looks for the common forms of passwords and credentials, card numbers, bank account numbers, Korean resident and foreigner registration numbers, and US social security numbers. An account number is recognized by its label, a bank's name or the IBAN check digits. A field's name is a label too, also for each number in an array. Names stay, and so does a number in a phone's shape, also after a bank's name or an account label. Some cases get through:

- an account number with no label, bank name or IBAN check digits, one written with spaces, one shaped like a phone number (`123-456-7890`), or one with fewer than 8 digits after a label or 10 after a bank's name
- a card number in other groups than fours or 4-6-5, of a length other than 15 or 16 digits, or with a wrong check digit
- an account number in an object below the field that names it, such as `{"account_number": {"value": "..."}}`
- a resident registration number with neither a hyphen nor a label, and the national ID numbers of countries other than Korea and the US
- a password nothing marks as one, and any number spoken as words

The mask can also hide too much. A field whose name marks a secret, such as `password`, `token` or `auth`, also judges every text and number at any depth below it. Under a clear name like `password` that hides a phone number too, and under a weaker one like `auth` a text that looks like a secret, such as a name with a phone number. In a row of four or more four-digit numbers, four in sequence can pass a card's check digit by chance and are then masked for good. So can a number of 16 digits that starts like a card (22 to 27, or 3, 4, 5, 6, 8 or 9), one of 15 digits that starts with 34 or 37, and a phone number with spaces that is followed by more four-digit numbers. A row of only years from 2000 to 2199 cannot. A number in the shape of a Korean or US national ID, such as `261224-1234567`, is always masked. So is one of 10 or more digits right after a word that is also a bank's name, such as `우리` or `하나`, unless it is shaped like a phone number.

| Outcome | When |
| --- | --- |
| `kept` | A new original. The answer has its id and reference, and later steps cite and open it by that id. |
| `repeated` | This revision of the event is already kept. The answer has the first id and reference. |
| `conflict` | This revision is kept with other content, which stays |
| `cut` | LINA's own screen reading covers what an outside summary describes |
| `off` | The source is switched off, or it was off during any of the time the item was observed. Sending the item again later does not change the second case. |

The switch history decides what was observed while a source was off, for `periodic` and `stream` sources. An observation that covers a span is refused when any part of it was off. One that is already kept stays `repeated`. **A `submission` is the exception:** only the switch at arrival counts. The owner hands the item over on purpose, and its observed time says when it came about, such as when a photo was taken, not when LINA collected it.

A source that names no revision gets one from the content, so an edit is a new original. `capture.counted_originals`, which readers of originals must use, has only the revision of each event that arrived last, also when a device sends an older one late. An edit that is taken back is `repeated`, so the changed text stays the counted one. Text is stored once in `capture.payloads` by the SHA-256 of its masked form, also across holders. Row-level security shows a payload only to a holder with an original that points at it.

### Coverage

A periodic pass and a stream each report the interval since their last report: the switch, a reason when a grant or provider blocked them, the last good read, the oldest observation still waiting for extraction, and how many were dropped. `capture.record_coverage` appends it to `capture.coverage` and adds the last keep from the originals. A trigger refuses every later change, for the owner role too. A submission source has no coverage.

- **A source leaves out time it did not run**, as when the machine slept. One read at the end says nothing about the hours before it, so a stream that was on and not blocked may report at most `stall_after_seconds` at once, and a longer interval is refused. A periodic pass covers its whole interval, because it reads back over it.
- **The switch history decides when a source was off, not the report.** A device can go on reporting `on` after the owner switched its source off. Its report is kept as it was sent, and every read puts the times from `capture.switches` over it. A read it claims for such a time does not count. So one interval can span several switches, and a retry after a switch is still `repeated`.
- **Each answer to a report or a batch has `enabled`**, the switch as it is now. A device that reads `false` stops collecting.
- Items of a periodic pass that are refused as `off` are added to its dropped count, because the parts of the pass for which the source was on still read `covered`. A later retry can keep an item that was observed while the source was on, and the count stays. A changed report for an interval that is already recorded is a `conflict`, and items refused with it are not counted.
- **A stream adds the items answered `off` to the dropped count of its next report.** The store does not count them itself, so without that a busy time can read as quiet.

The state of a time is computed from the interval that covers it and is never stored. Where two intervals overlap, the later record counts.

| State | Meaning |
| --- | --- |
| `not_recorded` | No interval covers the time, as when the machine slept or the reader did not run |
| `off` | An interval covers the time, and the switch was off, by the switch history or by the report |
| `blocked` | The source could not collect, for the cause in `reason`, such as a refused grant, a failed program or `switched_off` |
| `stalled` | The process reported, but its last good read or its oldest waiting observation is older than `stall_after_seconds` |
| `covered` | Reads came through. With nothing kept and nothing dropped, the time was quiet. |

The current state is `not_recorded` once the last report is older than `stall_after_seconds`.

### Another tool's screen summaries

`lina-core serve --screen-summaries <program>` adds one periodic source, `outside-screen-summary`. **It is off by default**, and the program does not run until the owner switches the source on with `PATCH /capture/sources/{id}`. The reason is a gap: a summary names no app, so app and site exclusions, password managers and banking included, cannot be enforced on it. Masking before storage still applies, but it covers only the [credentials and numbers it recognizes](#one-writer-for-each-kind). No pass switches the source on by itself.

While it is on, every ten minutes the core runs `<program> <from> <until>` with two RFC 3339 times. The program wraps the tool's own command and prints one JSON object a line:

```json
{"id": "summary-1", "from": "2026-12-01T09:00:00Z", "until": "2026-12-01T09:10:00Z", "text": "Wrote a letter.", "title": "Editor"}
```

- `title` is optional. No output means there was nothing to read. An exit code other than 0, a line that breaks this shape, more than 4 MiB, or a run of more than 30 seconds keeps nothing, and the pass is recorded as `blocked`. So is each later pass that gets the same broken output.
- A summary the writer refuses, such as one with blank text or one that ends before it begins, is left out and counted as dropped, and the rest of the pass is kept. Each pass that reads it again counts it again.
- The program gets `HOME` and `PATH` and no other variable of the core.
- Each pass asks again for the hour before the last good read, because a summary is written after the time it covers. It never asks for time before the owner last switched the source on, and it leaves out a summary that began before that. A pass that finds the source switched off, or switched while the program ran, keeps nothing. It is recorded as `blocked` with the reason `switched_off`, and the switch history shows the part that was off as `off`. When the source is on but was switched on since the last pass, the time between that pass and the switch is `not_recorded`.
- **No screen counts twice.** Once a source that observes `screen` has read, a summary that ends after that first read is `cut`. One that was kept before LINA's read arrived leaves `capture.counted_originals`. So does an earlier version of a summary the tool changed.
- **The import ends when LINA reads the screen.** The next pass switches the source off and no longer runs the program. The time since the pass before reads `blocked` with the reason `switched_off` if the source was on, and from then on the source reads `off`. Expiry of the screen originals does not bring it back.
- Forgetting these records in LINA does not delete that tool's own copy. The source's description says so.

## Which domain keeps an original

Ask these questions in order about how the item reached LINA. The first yes decides.

1. Did it come from an outside account that `channels` reads or bridges (a messenger, mail or a calendar), through a bridge, a reader or an export? It is a `channels` original, even when the owner sent it to LINA. The `talk` turn it starts points at it ([#1912](https://github.com/lina-system/lina/issues/1912)).
2. Was it sent into a conversation through a LINA client? It is a `talk` original, however many items it holds.
3. Otherwise a device collected it without a conversation, or the owner imported it explicitly with no conversation. It is a `capture` original.

A file the owner uploads to the Desk is a Desk file in the Forge, not an original of these three domains.

Only the path into LINA and the destination count. The kind of content, the number of items, and where the content was before do not.

| Case | 1. Outside account | 2. Conversation | Original belongs to |
| --- | --- | --- | --- |
| An album of 50 photos sent to an agent in a LINA client | no | yes | `talk` |
| A share-sheet import, "save to LINA" with no conversation chosen | no | no | `capture` |
| A messenger photo the owner forwards to LINA inside the messenger | yes | not asked | `channels` |
| A screenshot attached in a conversation | no | yes | `talk` |
| A fresh read of "this" screen, made because the owner asked about it | no | no | `capture` |
| An import from another capture tool | no | no | `capture` |
| Mail or a calendar event a reader fetches | yes | not asked | `channels` |
| A message LINA Helper reads from a messenger's store on the Mac | yes | not asked | `channels` |
| A messenger export loaded with `lina-core keep channels` | yes | not asked | `channels` |

- **A changed path is a different case.** An album sent through a messenger is a `channels` original. A share sheet that sends to an agent's conversation is question 2. A messenger photo that the owner saves and then attaches in a LINA client is question 2 as well.
- **"This" screen.** The owner's words are the `talk` original. The device collects the read, so the read is a `capture` original. The turn keeps a reference to it and no copy of its text, so expiry and forgetting reach the read.
- **Speech addressed to an agent.** Once it is sent into a conversation as a message, it is a `talk` original, and an open listening session does not keep the same words again. Its words were heard, so they stay `external`, and by voice alone nothing lasting changes (#90).
- **`screen_capture` parts.** The [input part](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/talk.md#owner-input) of that name is a picture the owner attaches. It is not a capture source.

## One reference for every original

Each original on any of the three paths has one reference with these fields.

| Field | Meaning |
| --- | --- |
| Source owner | `talk`, `channels` or `capture`, by the rule above |
| Source instance | The one account, conversation or device source it came from |
| Native event id | The id the source gives the event. When the source gives none, the collector makes one at collection and sends the same id on every retry. |
| Revision | Which version of that event this is |
| Observed time | When it happened or was seen at the source |
| Received time | When the core first kept it |
| Holder | Whose data it is: the owner, a linked person or a group, as in [pages.md](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/pages.md#scopes-rls-and-trust-grades) |

The owner, instance, event id, revision and holder identify the original. The two times describe it.

- A retry of the same event is the same original and keeps its first received time.
- An edit is a new revision of the same event.
- The same bytes in two events are two originals. So are the same bytes for two holders.
- **Payloads are separate.** Bytes are stored once by content hash, and originals point at them. A shared hash gives no access. Each read is authorized through an original its holder may read. A payload goes only when no original points at it ([#1967](https://github.com/lina-system/lina/issues/1967)).

A summary, line or record cites this reference. It never cites the hash, which cannot say where or when something was seen.

## Grade and provenance

There are three evidence grades: `owner`, `agent` and `external`. Capture adds none.

- What was heard, read on a screen or heard from the computer is `external`. That includes the owner's own voice and text the owner typed, because a device cannot prove who produced them.
- An import is `external` too. Saving something shows that the owner wanted it kept, not that its content is the owner's statement.
- The grade of typed text and of imports is provisional. #1965 names only what was heard, read on a screen or heard from the computer.
- "Collected by a device" is provenance, stored with the source. It can only take capabilities away. A captured original never sets a rule, changes an agent, records a lasting correction, orders a forget, or approves an act.
- A fact from a captured original reaches a briefing only after independent corroboration or the owner's confirmation. One statement seen through several sources is one source ([#1978](https://github.com/lina-system/lina/issues/1978)).

## The rules every source follows

This restates "The source contract" of the [design on #90](https://github.com/lina-system/lina/issues/90#issuecomment-7455390536), with the domain and the grade as decided later in that issue.

| Rule | What a source must do |
| --- | --- |
| One writer | Each kind of source has one writer. It masks every text field, titles and addresses included, and only then keeps the original. Nothing else inserts one. |
| Grade | The store sets the grade from the source's row. A writer cannot raise it. |
| Coverage | Coverage comes from real reads and real writes, never from a running process. It is an append-only list of intervals. A time with no covered interval reads "not recorded", which differs from "quiet", "paused" and "stalled". |
| Model input | An original, and any text taken from it, reaches a model only inside the quoted `<external-data>` block, with its source and date. A picture or a sound file cannot be quoted, so it goes only to its own extraction step. |
| Forgetting | It starts in the domain that owns the original. Everything derived cites its originals, so it can be found and removed. Forgetting an item covers every revision of its event. |
| Collection only | No step on the collection path sends, replies or marks anything read. |

**Masking.** It runs once, before the original is recorded, so every later step reads masked text. It covers passwords and credentials, and card, account and national ID numbers. Phone numbers stay, mobile numbers included, in captured screen text and in heard speech. The owner decided that on 2026-12-24, and it replaces the masking of mobile numbers in the design on #90 and in #1969. Names stay too, so memory can still know people.

The owner decided on 2026-12-24 that this is masking to a reasonable degree. Fixed rules in `permissions` find the common forms, and no extra model reads the text for it. Some cases get through, and [the writers' section](#one-writer-for-each-kind) lists the known ones. Masking once, before recording, is a provisional choice ([#2035](https://github.com/lina-system/lina/issues/2035)).

The writers do this for the text and fields they are given. The rules below for imported files, for photos and for text a step takes from an original are required, not built: no `capture` route takes a file, and `capture` has no extraction step.

Masking covers text. An imported file that decodes as text is masked before it is kept, as `talk` does with an attached one. A photo or another binary file is kept as sent. Text a step takes from it is masked before it is stored or reaches another step. A photo's location metadata is removed before it leaves the core, and a photo marked private is not sent to an outside model ([#1972](https://github.com/lina-system/lina/issues/1972)). A picture the owner attaches in a conversation follows [the rule of `talk`](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/talk.md#owner-input) and goes to the model as sent.

No ambient source (listening, screen reading, the computer's sound) writes audio or a picture of the screen to the database, the large-file store, a file or a log. Speech and sound are kept as text, and so is a screen read. A photo or another binary file the owner imports is kept as sent, a screenshot or a voice memo included.

### Where each step runs

> **Not decided.** Where LINA calls a model, which model answers and how are settled in Psyche once it is complete, or discussed separately (owner decision, 2026-12-27). The table below is an earlier proposal. The privacy rules of this page stay.

This split is not built. It is provisional until it is recorded on [#1971](https://github.com/lina-system/lina/issues/1971).

| Capture step | Runs | Default |
| --- | --- | --- |
| Transcription, speaker labels, screen text | Locally, on the core or the collecting device | Follows the source's own rules |
| Summaries, record extraction, owner photos, embeddings | Through the model gateway | Off |
| Transcription, only while the local speech server is slow or down | An outside service that keeps nothing, through the model gateway, with each call logged with its cost (D6, [#1972](https://github.com/lina-system/lina/issues/1972)) | Off |

An outside step stays off, even once its route's retention terms are known, until the owner turns it on. This default is provisional. For the transcription fallback it is stricter than D6, which allows the fallback without a separate switch: while it is off and the local server is down, nothing is transcribed and coverage says so.

The default applies to capture steps only. It does not change the model calls of conversations or of memory built from other originals.

### Before anything is collected

- **Never-capture rules and pause come first.** They are checked on the device before content is requested, and again before anything is sent to the core or a model. When it is unknown whether an item may be read, its content is not requested ([#1969](https://github.com/lina-system/lina/issues/1969)). A pause covers capture sources only, provisionally, so the messenger readers go on.
- **Typed text is finished text only (D2).** The source keeps what was entered into a field, including a draft that was never sent. It never collects single keystrokes, password fields or payment fields.
- **Listening needs a session the owner opened.** Speaker labels sort the words of a session and never authorize one ([#1970](https://github.com/lina-system/lina/issues/1970)). The listening source is off by default, provisionally, and a legal review comes before that changes. The glasses listen only while the person has the app open, and only inside such a session ([0023](../decisions/0023-listening-starts-with-the-person.md)). Wearing them starts nothing, and closing the app stops listening at once. Inside those limits the person turns listening and meeting recording on and off, and LINA sets no further product rule in advance. A meeting transcript follows the [retention](#retention) of other captured text, and its summaries stay.
- **The computer's sound is its own source.** The owner approves it once at setup, and it then runs without a session. Calls stay out unless the owner changes that, and a call then needs its own session. Before it ships on by default, its cost is measured and reported to the owner (D5, [#1975](https://github.com/lina-system/lina/issues/1975)).
- **Another capture tool** is one source, imported only until LINA reads the screen itself (D7). It is [off by default](#another-tools-screen-summaries), provisionally, because app and site exclusions, password managers and banking included, cannot be enforced on a summary that names no app. The same screen is never counted twice. Forgetting in LINA does not delete that tool's own copy, and the source's description says so ([#1966](https://github.com/lina-system/lina/issues/1966)).

## Retention

The owner decided on 2026-12-18 (D3) that captured originals are deleted after 30 days and refined data stays. On 2026-12-28 the owner confirmed the 30 days for the five kinds of captured text in the first row, and that text and links imported on purpose stay until the owner deletes them.

| What | Kept |
| --- | --- |
| Captured text: transcripts, screen text, typed text, sound as text, another tool's records | 30 days from the received time (the start is provisional) |
| A captured original that a typed record points to | While the record exists. When no record points to it and its 30 days are over, the next expiry pass deletes it. |
| Photos and files the owner sends on purpose, by import or in a conversation | Until the owner deletes them |
| Text an extraction step takes from an original (provisional) | As long as that original |
| Text and links the owner imports on purpose, with no conversation | Until the owner deletes them |
| Summaries, lines, typed records and day pages | Expiry never removes them |

Another tool's summaries are originals here, not refined data, because LINA did not make them. They expire with the other captured text.

Among originals that expire, only one a typed record points to is kept past 30 days. A summary, a line, a day page or a turn that cites one does not.

`capture` expires its own originals only. Conversations and messenger messages follow the rules of `talk` and `channels`.

**Expiry and forgetting are different operations.**

| | Expiry | Forgetting |
| --- | --- | --- |
| Starts | By age | By the owner |
| Original | Deleted | Deleted, whatever its age and even when a record points to it |
| Refined data | Stays | Everything built from the original goes. A record or line with another original stays on that one. |
| Citation | Stays, marked expired, and is never offered as openable | Goes with what cited it |
| Decisions that rest on it | Stay | Withdrawn by `permissions` |

Expiry must therefore not run through the delete path of forgetting, because deleting a source row there removes the lines built on it.

Forgetting still works after expiry. The reference outlives the original's content, so what was derived from it can be found. After forgetting, a marker with the source, the holder, the event id and no content remains (provisional), so a retry is recognized. An upload or extraction that arrives late for a forgotten item or time range keeps nothing ([#1973](https://github.com/lina-system/lina/issues/1973)).

## Calls between domains

| Caller | May call | For |
| --- | --- | --- |
| `memory` | `capture` | Reading originals to refine, search and open them. Holding an original while a typed record cites it, and releasing it. `memory` never reads a `capture` table. |
| `capture` | `memory` | Starting a withdrawal of what was refined from an original |
| `capture` | `permissions` | Policy, approval and masking, and starting the withdrawal of decisions that cite an original |

No other domain call to or from `capture` is allowed.

- **Holds.** `memory` takes a hold in the transaction that writes the record, and releases it in the one that removes the record's last citation of that original. Expiry skips a held original. Both lock the original's row, so a hold on one that has already expired fails and the record is not written as if it could be opened.
- **Withdrawal.** `capture` starts it and names the originals. Each affected domain removes its own rows through its own interface, in the same transaction. `capture` deletes nothing in another schema. Bytes in the large-file store, Forge history and backups cannot be erased in that transaction. They are recorded as pending work and retried.
- **Several domains at once.** The application layer (`core/src/application`) composes them. A turn that needs "this" screen gets the read there, so `talk` does not call `capture`. A withdrawal that also reaches rows of `talk` or `goals` is composed there too.
- **Cards and questions.** `goals` owns them. `capture` reports its state, and the application layer opens a card through `goals` when the owner has to act.
- **Shared platform.** Events, the usage ledger, the scheduler and `wire` stay platform modules. `capture` uses them and owns none of them.

`scripts/ci/check_domain_boundaries.py` enforces the table ([#2039](https://github.com/lina-system/lina/issues/2039)). It fails on any other import to or from `capture`, and on SQL in another domain that names the `capture` schema. `.github/domain-boundary-allowlist.txt` has no entry for `capture`.

## What exists today

| Part of the contract | Current behavior |
| --- | --- |
| Messenger originals | Reader messages are in `channels.messages`, and spool messages are in `talk.messages` ([channels.md](channels.md)). |
| Owner messages from Telegram | The bridge posts to the `talk` route, so the only original is the `talk` row. Question 1 above holds after #1912. |
| Reference | Capture originals have the shape above. `talk` and `channels` originals do not yet. A spool message has a `uid` hashed from source, room and native id, and an edit adds a digest suffix. A reader message is unique by room and key. |
| Holder | `talk.messages` and `memory` rows carry `holder`. |
| Grades | The store allows `owner`, `agent` and `external`. A trigger on `talk.messages` sets the grade from the speaker, and a writer can only lower it. |
| Masking | `permissions::redact` masks credentials in the text of owner input and imported messages. Captured text goes through `redact::captured`, which also masks the common forms of card, account and national ID numbers. Owner input and messages keep those numbers. Run activity has its own rules for card and IBAN numbers, and for labelled account and national ID numbers (`core/src/goals/activity/privacy.rs`). Pictures and files that are not text are not masked. |
| Coverage | Capture sources have [intervals](#coverage). For messengers, `channels.passes` keeps the last good and the last failed pass for each messenger and machine. It keeps no history. |
| Quoted block | [Psyche’s `quoted.rs`](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/core/src/platform/quoted.rs) treats only the kinds `msg`, `line` and `chan` as external. A capture kind has to be added. |
| Bytes | The large-file store names objects by SHA-256. The app's upload route refuses a file at or below the [large-file threshold](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/storage.md#large-file-threshold), and a picture in a conversation is stored in its message row. |
| Cleanup and backup | The daily sweep knows Forge pointers, run artifacts and conversation files, so it would remove an object that only a capture original names. `storage backup` copies the built-in large-file store into each set ([storage.md](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/storage.md#lina-core-storage-backup)). |
| Forgetting | Deleting a source message removes the lines that depend on it. The store appends a `withdrawn` row for each decision that cites it ([permissions.md](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/permissions.md#sources-and-withdrawal)). |
| LINA Helper | It can read messengers, return an accessibility tree and take a screenshot when its policy allows. None of these is a capture source, and it has no never-capture rules. |

## Undecided

- **Where masking runs.** This page masks once, before recording, as a provisional default ([#2035](https://github.com/lina-system/lina/issues/2035)). What it covers is decided.
- **How forgetting by app or site reaches what was derived from an expired original.** The reference that outlives the content keeps neither name. [#1973](https://github.com/lina-system/lina/issues/1973) has to settle this before a device source ships.
- **Which steps run locally and which use the gateway** ([#1971](https://github.com/lina-system/lina/issues/1971)). The table above is the working default.
- **Whether another tool's summaries may be imported by default**, although app and site exclusions cannot be enforced on them. The import is off until the owner turns it on.
- **Who owns extracted text, and what remains after forgetting.** `capture` owns the text, it goes with its original, and a marker without content remains.
- **Whether a pause also stops the messenger readers.** It does not.
- **Which outside steps may be on by default**, and under which retention terms ([#1971](https://github.com/lina-system/lina/issues/1971)). They are off until then, the transcription fallback of D6 included.
- **Whether the 30 days start when an original is received or when it was observed.** The table counts from the received time, so a late upload stays longer.
- **Whether typed text and imports are always `external`.** This page grades them so.
- **How the architecture names local models.** It sends every model call through one gateway, while transcription, speaker labels and screen text run on local models.
