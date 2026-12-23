# Capture (`capture`)

> Architecture: [Core](../ARCHITECTURE.md#core)

`capture` is the core domain for what the owner's devices collect outside a conversation. This page is its source contract ([#1965](https://github.com/lina-system/lina/issues/1965)). It says which domain keeps an original, how an original is named, who may call whom, and when an original goes.

**Nothing of `capture` is built.** The core has no `capture` module, schema, API file or route, and no source writes to it. Every rule below is a requirement on the code that will be written. Only two parts describe running code: [What exists today](#what-exists-today), and the current script in [Edits the boundary check needs](#edits-the-boundary-check-needs).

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
- **`screen_capture` parts.** The [input part](talk.md#owner-input) of that name is a picture the owner attaches. It is not a capture source.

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
| Holder | Whose data it is: the owner, a linked person or a group, as in [pages.md](pages.md#scopes-rls-and-trust-grades) |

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

**Masking (required, not built).** It runs once, before the original is recorded, so every later step reads masked text. It covers passwords and credentials, and card, account and national ID numbers. Phone numbers stay, mobile numbers included, in captured screen text and in heard speech. The owner decided that on 2026-12-24, and it replaces the masking of mobile numbers in the design on #90 and in #1969. Names stay too, so memory can still know people.

The owner decided on 2026-12-24 that this is masking to a reasonable degree. Fixed rules in `permissions` find the common forms, and no extra model reads the text for it. The rules for card, account and national ID numbers have to be added there. Some cases get through, such as an account number with no label, bank name or IBAN check digits, a password nothing marks as one, or a number spoken as words. Masking once, before recording, is a provisional choice ([#2035](https://github.com/lina-system/lina/issues/2035)).

Masking covers text. An imported file that decodes as text is masked before it is kept, as `talk` does with an attached one. A photo or another binary file is kept as sent. Text a step takes from it is masked before it is stored or reaches another step. A photo's location metadata is removed before it leaves the core, and a photo marked private is not sent to an outside model ([#1972](https://github.com/lina-system/lina/issues/1972)). A picture the owner attaches in a conversation follows [the rule of `talk`](talk.md#owner-input) and goes to the model as sent.

No ambient source (listening, screen reading, the computer's sound) writes audio or a picture of the screen to the database, the large-file store, a file or a log. Speech and sound are kept as text, and so is a screen read. A photo or another binary file the owner imports is kept as sent, a screenshot or a voice memo included.

### Where each step runs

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
- **Listening needs a session the owner opened.** Speaker labels sort the words of a session and never authorize one ([#1970](https://github.com/lina-system/lina/issues/1970)). The listening source is off by default, provisionally, and a legal review comes before that changes. Whether glasses may ever listen outside such a session is undecided, so no source does.
- **The computer's sound is its own source.** The owner approves it once at setup, and it then runs without a session. Calls stay out unless the owner changes that, and a call then needs its own session. Before it ships on by default, its cost is measured and reported to the owner (D5, [#1975](https://github.com/lina-system/lina/issues/1975)).
- **Another capture tool** is one source, imported only until LINA reads the screen itself (D7). It is off by default, provisionally, because app and site exclusions, password managers and banking included, cannot be enforced on a summary that names no app. The same screen is never counted twice. Forgetting in LINA does not delete that tool's own copy, and the source's description says so ([#1966](https://github.com/lina-system/lina/issues/1966)).

## Retention

The owner decided on 2026-12-18 (D3) that captured originals are deleted after 30 days and refined data stays.

| What | Kept |
| --- | --- |
| Captured text: transcripts, screen text, typed text, sound as text, another tool's records | 30 days from the received time (the start is provisional) |
| A captured original that a typed record points to | While the record exists. When no record points to it and its 30 days are over, the next expiry pass deletes it. |
| Photos and files the owner sends on purpose, by import or in a conversation | Until the owner deletes them |
| Text an extraction step takes from an original (provisional) | As long as that original |
| Text and links the owner imports on purpose, with no conversation (provisional) | Until the owner deletes them |
| Summaries, lines, typed records and day pages | Expiry never removes them |

Another tool's summaries are originals here, not refined data, because LINA did not make them. That reading of D3 is provisional.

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

### Edits the boundary check needs

`scripts/ci/check_domain_boundaries.py` skips the imports of a domain it does not know, and reads of that domain's tables. With the current script, a `core/src/capture` module could import any domain, and any module could read a `capture` table, without a finding. These edits belong to [#2039](https://github.com/lina-system/lina/issues/2039) and land before the first capture code ([#1966](https://github.com/lina-system/lina/issues/1966)).

1. Add `"capture"` to `DOMAINS` in `scripts/ci/domain_sql.py`. The check then covers the imports of the module, the SQL that names the `capture` schema, and the functions and views defined in it.
2. Add `"capture": {"memory", "permissions"}` to `ARROWS` in `scripts/ci/check_domain_boundaries.py`. Without this entry, step 1 stops the script with a `KeyError` as soon as the module imports another domain.
3. Add `"capture"` to the `memory` entry of `ARROWS`.
4. Cover both directions in `tests/ci/test_check_domain_boundaries.py`: the allowed calls pass, and a call from `capture` to `talk` or `goals`, a call from `talk` to `capture`, and a direct read of a `capture` table each fail.

`.github/domain-boundary-allowlist.txt` needs no entry. New code starts without known crossings.

## What exists today

| Part of the contract | Current behavior |
| --- | --- |
| Messenger originals | The `channels` module and schema are empty. Reader messages are in `memory.channel_messages`, and spool messages are in `talk.messages` ([channels.md](channels.md)). |
| Owner messages from Telegram | The bridge posts to the `talk` route, so the only original is the `talk` row. Question 1 above holds after #1912. |
| Reference | No shared shape exists. A spool message has a `uid` hashed from source, room and native id, and an edit adds a digest suffix. A reader message is unique by room and key. |
| Holder | `talk.messages` and `memory` rows carry `holder`. |
| Grades | The store allows `owner`, `agent` and `external`. A trigger on `talk.messages` sets the grade from the speaker, and a writer can only lower it. |
| Masking | `permissions::redact` masks credentials in the text of owner input and imported messages. It has no rule for card, account or national ID numbers. Run activity has its own rules for card and IBAN numbers, and for labelled account and national ID numbers (`core/src/goals/activity/privacy.rs`). Pictures and files that are not text are not masked. |
| Coverage | `memory.channel_passes` keeps the last good and the last failed pass for each messenger and machine. It keeps no history. |
| Quoted block | `core/src/platform/quoted.rs` treats only the kinds `msg`, `line` and `chan` as external. A capture kind has to be added. |
| Bytes | The large-file store names objects by SHA-256. The app's upload route refuses a file at or below the [large-file threshold](storage.md#large-file-threshold), and a picture in a conversation is stored in its message row. |
| Cleanup and backup | The daily sweep knows Forge pointers, run artifacts and conversation files, so it would remove an object that only a capture original names. `storage backup` does not copy the large-file store ([storage.md](storage.md)). |
| Forgetting | Deleting a source message removes the lines that depend on it. The store appends a `withdrawn` row for each decision that cites it ([permissions.md](permissions.md#sources-and-withdrawal)). |
| LINA Helper | It can read messengers, return an accessibility tree and take a screenshot when its policy allows. None of these is a capture source, and it has no never-capture rules. |

## Undecided

- **Where masking runs.** This page masks once, before recording, as a provisional default ([#2035](https://github.com/lina-system/lina/issues/2035)). What it covers is decided.
- **How forgetting by app or site reaches what was derived from an expired original.** The reference that outlives the content keeps neither name. [#1973](https://github.com/lina-system/lina/issues/1973) has to settle this before a device source ships.
- **Which steps run locally and which use the gateway** ([#1971](https://github.com/lina-system/lina/issues/1971)). The table above is the working default.
- **Whether another tool's summaries may be imported by default**, although app and site exclusions cannot be enforced on them. The import is off until the owner turns it on.
- **Who owns extracted text, and what remains after forgetting.** `capture` owns the text, it goes with its original, and a marker without content remains.
- **Whether a pause also stops the messenger readers.** It does not.
- **When the glasses may listen** ([#1970](https://github.com/lina-system/lina/issues/1970)). Code that depends on it waits for the owner's decision.
- **Which outside steps may be on by default**, and under which retention terms ([#1971](https://github.com/lina-system/lina/issues/1971)). They are off until then, the transcription fallback of D6 included.
- **Whether text and links the owner imports on purpose expire after 30 days.** The table above keeps them until the owner deletes them, as a provisional default. Retention is one value per source, and text and links come from another source than photos and files, so a different answer changes that one value.
- **Whether the 30 days start when an original is received or when it was observed.** The table counts from the received time, so a late upload stays longer.
- **Whether another tool's summaries expire like originals.** The table says they do.
- **Whether typed text and imports are always `external`.** This page grades them so.
- **How the architecture names local models.** It sends every model call through one gateway, while transcription, speaker labels and screen text run on local models.
