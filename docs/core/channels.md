# Channels and the roster

LINA keeps the person's own messages from their channels in schema `channel`, apart from the conversation tables of
`memory`. Schema `roster` holds the people the person confirmed. A roster row holds a confirmed name, the linked
accounts and when each link was confirmed. It holds no opinion about a person. Both schemas come from
`services/store/migrations/0168_channel_roster.sql` and hold private data. `lina_app` has no grant on either.

## The tables

- `channel.accounts`. A row is one account seen on a channel, the person's own included. `key` is the account's id
  on that channel and `name` the name it has there. `phone` and `mail` are kept as evidence for a later proposal. They
  link nothing. An account is unique by `channel` and `key`.
- `channel.rooms`. A row is one room, read through one of the person's own accounts. `account_id` is that own
  account. It is the one place that says which accounts are the person's own, and there is no flag for it. A room is
  unique by `account_id` and `key`.
- `channel.messages`. A row is one message in a room, with its sender account, `ts` and `text`. `attachments` is an
  array of `{name, kind}` and nothing else of an attachment. A message is unique by `room_id` and `key`, so it is
  stored once by its channel, account, room and own id.
- `roster.people`. A row is one person. The person using LINA is the one row with `owner` true. That row's `name` is
  NULL, because their name stays in `work.person`. Every other row has the name the person confirmed.
- `roster.links`. A row is one account the person confirmed as a person, with `confirmed_at`. The person's own
  accounts are not links. They are the accounts rooms are read through.

## The command

`lina-core keep channels <export file>` takes a channel export into the channel tables
(`crates/lina-core/src/keep/channels.rs`). It runs on the owner's connection, `LINA_STORE_OWNER_DSN`. It runs by hand
for now. It prints one line: `lina-core: read <n> messages, wrote <m> rows`. The count of rows written counts the
messages inserted or changed.

## The export line

The export has one JSON object a line, one message a line. These are the fields:

- `channel`. The channel's name, such as `talk` or `sms`.
- `account`. The person's own account the room is read through.
- `room` and `room_name`. The room's id on the channel and its name.
- `id`. The message's own id in its room.
- `sender`, `sender_name`, `sender_phone` and `sender_mail`. The sender's account id, and its name, phone and mail.
- `ts`. The time the message was sent.
- `text`. The message's text.
- `attachments`. An array of objects with `name` and `kind`.

`room_name`, `sender_name`, `sender_phone`, `sender_mail` and `attachments` may be left out. Every other field of a
line or of an attachment is ignored.

## The checks

Each line is checked before anything of it is stored:

- The line is a JSON object, and each field above is a string, or an array for `attachments`.
- `ts` is an RFC 3339 time with a time zone.
- `channel`, `account`, `room`, `id` and `sender` are not empty after masking.

The whole file is one transaction. A line that fails a check stops the run, and the run stores nothing. The error
names the line number and the rule it broke: `line <n> of the export breaks a rule: <rule>`. It holds no text of the
line, which may hold an unmasked secret.

## Masking

Every string of a line but `ts` is masked before it is stored, with the mask `lina-core keep` uses
([keep.md](keep.md#masking)). The attachment's `name` and `kind` are masked too.

## A second read and a changed message

A message that is stored and unchanged writes nothing, so a second read of the same export prints `wrote 0 rows`. A
message whose sender, time, text or attachments changed updates its own row and keeps its `message_id`. An account's
name, phone and mail, and a room's name, take each value a line gives. A value the line leaves out keeps the stored
one.

## What intake leaves alone

Intake writes no row of `roster.people` or `roster.links`, so it links no account to a person. It makes no model
call. The spool path of `lina-core keep <spool file>` does not write these tables, and these tables do not feed
`memory.messages`.

## The fixture

`crates/lina-core/tests/fixtures/channels/two-channels.jsonl` is an invented export of two channels, `talk` and `sms`.
The core test `crates/lina-core/tests/channels.rs` takes it in twice and once more with one message changed. These are
the people in it:

- Rin Avel is the person, with the own accounts `t-rin` on `talk` and `+15550100` on `sms`.
- Mira writes on both channels with the same phone and two names, `Mira Solen` and `Mira S.`.
- Tavi writes on both channels with the same name only. The `talk` account has a mail and no phone.
- Kes writes on `talk` only, in the room `r-hike`, with no phone or mail.
- Odo writes on both channels with the same phone, and every message of Odo is from March 2024.
- Front Desk writes in the room `r-notice`, where Rin never writes.

One message, `h3`, carries the attachment `trail-map.pdf`.

## Not built yet

The issue builds the rest in this order (lina#1468):

1. Proposals, the linking to-do, and the answers same person, different people and split.
2. The channel branch of `search`, by channel and by person.
3. LINA Helper's reading of the messenger, then of the Mac's messages.
4. The chat server, mail and the work chat into the same tables.
5. A one-time import, by hand, of what the earlier collector kept in `memory.messages`.
