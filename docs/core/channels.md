# Channels and the roster

LINA keeps the person's own messages from their channels in schema `channel`, apart from the conversation tables of
`memory`. Schema `roster` holds the people the person confirmed. A roster row holds a confirmed name, the linked
accounts and when each link was confirmed. It holds no opinion about a person. Both schemas come from
`services/store/migrations/0172_channel_roster.sql` and hold private data.
`services/store/migrations/0174_linking.sql` adds the linking tables `roster.proposals` and `roster.answers`, private
too, the table `roster.joined`, and the index `messages_ts` on `channel.messages (ts)`. It also replaces
`roster.person_of`, so the mark of a joined person names the person that kept its links.

`lina_app` has no grant on a table of either schema. It has USAGE on schema `channel` and EXECUTE on two functions
with the store owner's rights, `channel.extract_next(text)` and `brain.add_channel_line(text, text, date, text,
bigint)`. These are the extract refiner's only way into the channel tables ([below](#the-extract-refiner)).

## The tables

- `channel.accounts`. A row is one account seen on a channel, the person's own included. `key` is the account's id
  on that channel and `name` the name it has there. `phone` and `mail` are kept as evidence for a later proposal. They
  link nothing. An account is unique by `channel` and `key`. `read_since` is set on the person's own accounts only
  ([below](#own-accounts-and-live-messages)).
- `channel.rooms`. A row is one room, read through one of the person's own accounts. `account_id` is that own
  account. `left_out` is true for a room the person marked as not to be read. A room is unique by `account_id` and
  `key`.
- `channel.messages`. A row is one message in a room, with its sender account, `ts` and `text`. `attachments` is an
  array of `{name, kind}` and nothing else of an attachment. A message is unique by `room_id` and `key`, so it is
  stored once by its channel, account, room and own id. `live` says whether the message arrived after LINA began to
  read the room's own account.
- `roster.people`. A row is one person. The person using LINA is the one row with `owner` true. That row's `name` is
  NULL, because their name stays in `work.person`. Every other row has the name the person confirmed.
- `roster.links`. A row is one account the person confirmed as a person, with `confirmed_at`. The person's own
  accounts are not links. They are the accounts rooms are read through.
- `roster.proposals`. A row is one pair of the open linking to-do and nothing else. `n` is the pair's number on the
  to-do, 1 to 20. `account_a` and `account_b` are the two accounts, `account_a` the lower id, and a pair is unique.
  `evidence` is an object with any of the keys `phone`, `mail` and `name`, each the value the two accounts share. It
  is never empty. An answered pair's row is deleted, so no row records a merge.
- `roster.answers`. A row is what the person said of a pair that is not a link, by `account_a` and `account_b`.
  `answer` is `different` or `later`, and `at` is when it was said.
- `roster.joined`. A row is the id of a person that the answer the same person joined into another, and `kept`, the
  person that took its links. It goes when the kept person goes.

## The command

`lina-core keep channels <export file>` takes a channel export into the channel tables
(`crates/lina-core/src/keep/channels.rs`). It runs on the owner's connection, `LINA_STORE_OWNER_DSN`. It runs by hand
for now. It prints one line: `lina-core: read <n> messages, wrote <m> rows`. The count of rows written counts the
messages inserted or changed. After the intake commits, the same run proposes pairs ([below](#proposals)) and prints
nothing more.

Two more commands answer the linking to-do ([below](#linking)). They run on the owner's connection too, by hand for
now, as intake does:

- `lina-core roster answer <pair> same|different|later`
- `lina-core roster split <channel> <account>`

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

The run takes an advisory lock for its transaction, so two intakes never run at once. The extract refiner follows
message ids with one mark, and a run that committed lower ids after another run's higher ones would leave its live
messages behind that mark.

## Masking

Every string of a line but `ts` is masked before it is stored, with the mask `lina-core keep` uses
([keep.md](keep.md#masking)). The attachment's `name` and `kind` are masked too.

## A second read and a changed message

A message that is stored and unchanged writes nothing, so a second read of the same export prints `wrote 0 rows`. A
message whose sender, time, text or attachments changed updates its own row and keeps its `message_id` and its
`live`. An account's name, phone and mail, and a room's name, take each value a line gives. A value the line leaves
out keeps the stored one.

## Own accounts and live messages

An account is the person's own when its `read_since` is set. The first intake that writes the account as a line's
`account` sets `read_since` to that run's time, and no later run changes it. An account first seen as a sender gets
its `read_since` when a later line names it as `account`.

`live` is decided when the message is inserted, and never changed. A message is live when its `ts` is after the
`read_since` of its room's own account. The messages of the first export through an account were sent before that
run, so its backlog is stored with `live` false. A message sent after that run and taken in by a later one is live.

## A room left out

`lina-core keep channels leave-out <channel> <account> <room>` marks one room as not to be read. `<account>` is the
person's own account the room is read through, and the three values are the keys as the export writes them. The
command masks them as intake does, sets the room's `left_out`, and deletes every message of the room, in one
transaction. A line drawn from a deleted message goes with it ([brain.md](brain.md#private-and-shared-pages)). The
room row stays, and so does every account, an account seen only in that room included. The command runs on the
owner's connection and prints `lina-core: left out room <room>, forgot <n> messages`. With no stored room for the
three values it fails with `no stored room <room> is read through the account <account> of channel <channel>`.

At every later intake a line of a left-out room is read and counted, and stores nothing. It writes no message, no
sender account and no room name.

## Passes

A pass is one read of a channel through one machine. The core records passes, not messages, so a quiet channel has
passes with nothing new and tells the person nothing. Migration `services/store/migrations/0179_channel_passes.sql`
adds `channel.passes` and `channel.silences`.

`lina-core keep channels pass <channel> <machine> <at> <messages>` keeps a good pass. `<messages>` is a whole number of
0 or more, and 0 is a pass with nothing new. It prints `lina-core: kept a pass of <channel> on <machine>`.

`lina-core keep channels failed <channel> <machine> <at> <code>` keeps a pass that could not read. `<code>` is a word
of lower case letters, digits and `_`, from a letter, at most 40 characters. It prints `lina-core: kept a failed pass
of <channel> on <machine>`.

Both run on the owner's connection. `<at>` is an RFC 3339 time with a time zone, as the export's `ts`. `<channel>` and
`<machine>` are not empty. A bad value fails with one line that names the argument, and nothing is written.

`channel.passes` has one row for a channel and a machine:

- `channel` and `machine`. The row's key.
- `good_at` and `good_messages`. The last good pass and the messages it took in. Both are null before a good pass.
- `failed_at` and `failed_code`. The last failed pass and its code. Both are null before a failed pass.
- `told`. True once the fault that began after the last good pass was told. A good pass that ends the fault sets it
  false.
- `held_at`. When the channel refused a pass and the row was put on hold. Null is not held.

A good pass sets `good_at`, `good_messages` and, when it is after the failed pass, `told`. A failed pass sets
`failed_at` and `failed_code` and leaves `told` as it was.

A report older than the stored one is no error: it prints the same line and stores nothing. A good pass at or before
`good_at` and a failed pass at or before `failed_at` change no row, so a replay never moves a time back or tells a
told fault again.

### The hold

A pass the channel itself refused puts that channel on that machine on hold. These are the refusal codes of `failed`:
`sign_in_refused`, `grant_refused`, `challenge`, `signed_out`, and `rate_limited`, which is a limit beyond the wait the
channel states. A refusal sets `held_at`, and the failed pass is one notice that says reading stops until the person
lifts the hold, even when a fault of ours was told before it. A refusal reported older than the last good pass is kept
but puts nothing on hold. Any other code is a fault on our side, such as `store_unreadable` for a store that cannot be
opened or the core not reached: it is kept and told as before, never held, and the next pass is taken.

A rate limit on a granted API that states its wait is waited out by the reader. It reports no failed pass for it, only
the pass it makes after the wait, so the core stores nothing for it and it is no hold.

While a row is on hold, `pass` and `failed` for it write nothing and fail with `<channel> on <machine> is on hold until
the person lifts it`. A channel with a held row gets no silence notice, since the hold already told the person.

`lina-core keep channels held <channel> <machine>` prints `held` or `not held` and exits 0 both ways, so a reader asks
before it reads. `lina-core keep channels lift <channel> <machine>` clears `held_at`, keeps the failed pass as told,
sets `lifted`, and prints `lina-core: lifted the hold of <channel> on <machine>`. The kept failed pass is the mark a
replay of that refusal is older than, so a replay neither holds the channel again nor is told again. The next failed
pass after the lift is a new fault and is told once. A good pass later than the failed pass clears `lifted`; a delayed report of an earlier good pass leaves it, so the next fault is still told. A channel that is not on hold
fails with `<channel> on <machine> is not on hold` and nothing is written. Both run on the owner's connection.

A channel is switched on by the setting `channels.<name>` set to `true` ([settings.md](settings.md#channels)). A channel
that is off, or has no key, writes no notice, and nothing of it is marked told. Its fault is told when it is switched
on while the fault lasts.

`channel.notices_due(now)` finds what is due and marks it told in the same call. It is a function with the store
owner's rights, and `lina_app` can run it and nothing else of these tables. The goal driver's pass calls it
([notices.md](notices.md#who-writes-one)). It finds two things:

- A failed pass of a switched-on channel that is newer than its last good pass, and not told yet. It is one notice for
  one fault of one channel and machine, `channel_failing`, with `held` true when the channel refused the reader. A
  failed pass after a second failed pass writes none, except a refusal after a fault of ours, which is told once more
  as the hold. A good pass starts it over.
- A silence. It starts at the newest good pass of the channel on any machine, or when the channel was switched on if
  that is later. When that start is more than a day old, it is one notice, `channel_silent`. A silence with the same
  start is told once. A silence with another start is a new one, so `channel.silences` holds the start that was told.

## Linking

An account is linked to a person only by the person's answer. Intake proposes pairs of accounts that may be one
person, the person answers each pair, and an answer of the same person links the two. The app's own way to answer a
pair is not built, and no agent answers one. Every link is the person's answer, given with `lina-core roster answer`.
The code is `crates/lina-core/src/roster.rs`.

### Proposals

Proposing runs at the end of `lina-core keep channels <export file>`, after the intake committed, in a transaction of
its own on the same connection. It takes the intake's advisory lock first. Answer and split take it too, so the three
never interleave. It proposes nothing when `work.person` has no `lina_agent`, and nothing while a linking to-do is
open. Otherwise it first deletes every row of `roster.proposals`, so the pairs of a to-do the person ended as a whole
are dropped, as if answered not now.

The recent window is the 90 days before the newest stored message, not before now. An account talked when it sent a
message inside the window in a room where the room's own account also sent one inside the window. Its count is the
number of those messages and its last the newest of them.

A pair is two accounts, neither of them the person's own, that share a value of one of three kinds:

- `phone`, the same phone.
- `mail`, the same mail.
- `name`, the same name.

An empty value shares nothing. The pair is proposed only when at least one of the two talked, when the two are not
both linked already, and when the person has not answered that they are different people. Its `evidence` holds each
shared value by its kind.

Pairs never asked come first, then those answered not now, the longest ago first. Within each, the higher count of the
two summed comes first, then the newer last of the two. At most twenty pairs are proposed, numbered from 1 in that
order. With none, no to-do is opened.

### The linking to-do

The pairs go on one to-do with `once_key` `linking`, so only one is open at a time. It is kept by `work.person`'s
`lina_agent`. It has no goal and no task, it is opened by the agent, it is not a judgement, and it is held, so it
reaches the person at a set time under the day's ceiling ([work.md](work.md)). Its `what` is `Which of these accounts
are the same person?`. Its material is one line a pair:

```
<n>. <name a> (<channel a>) / <name b> (<channel b>): <evidence>
```

A name is the account's name, or its key when it has none. The evidence is `phone <value>`, `mail <value>` and `name
<value>` for each kind present, in that order, joined by `, `. For example: `1. Mira Solen (talk) / Mira S. (sms):
phone +15550111`.

### The answers

`lina-core roster answer <pair> same|different|later` answers the pair numbered `<pair>`, in one transaction. A pair
that is not a number, or a third word other than these three, is the usage error. With no proposed pair of that
number it fails with `no open linking to-do holds the pair <n>` and writes nothing.

- `same` links the two accounts to one person. When neither is linked, it adds a person named after `account_a` and
  links both. When one is linked, it links the other to that person. When the two are linked to different people, it
  moves every link of the person with the higher id to the lower one and deletes the higher. The deleted person's id
  is kept in `roster.joined`, so a page marked for it names the kept person from then on. It deletes any answer
  stored for the pair. Every other proposed pair whose two accounts are then linked to one person leaves the to-do
  too, as answered. It prints `lina-core: pair <n>: the same person`. When the one person would hold two accounts
  the person answered are different people, it is refused with `the pair <n> would put two accounts answered as
  different people under one person; answer it different or later`, nothing is written and the pair stays.
- `different` stores the answer `different`. The pair is never proposed again. It prints `lina-core: pair <n>:
  different people`.
- `later` stores the answer `later`, the answer not now. The pair may be proposed again, after every pair never asked.
  It prints `lina-core: pair <n>: not now`.

Each answer deletes the pair's row of `roster.proposals`. When no pair is left, the linking to-do ends, by the person.
Otherwise its material is written again with the pairs still to answer, each with its own number. A linking to-do the
person ended as a whole is left as it is, and its pairs are dropped at the next proposing.

### Split

`lina-core roster split <channel> <account>` undoes a link, in one transaction. The two values are the keys as the
export writes them, masked as `leave-out` masks its keys. The command stores the answer `different` for the account
against every other account linked to the same person, so the next proposing does not propose again what the person
split. It deletes the account's link. When the person is left with one link, it deletes the person and that link with
it. When the person is left with two or more, the person's name becomes that of the earliest remaining link, so no
name from the split account stays. It prints `lina-core: split the account from its person`. With no
stored account of those keys, or one linked to no person, it fails with `the account <account> of channel <channel>
is linked to no person` and writes nothing.

After a split of two merged accounts, both are unlinked and no person row remains, as before the answer. The roster
keeps no trace of the merge: no link, no person or name that came from it, and no proposal. The `different` rows are
the same rows the answer different people writes.

## The extract refiner

The extract refiner ([refine.md](refine.md#the-extract-refiner)) reads a channel message only when it is live and its
room holds a message sent by the room's own account, a room the person writes in. The backlog is never live, so it
costs no model call. The refiner asks the kept messages of `lina-core keep` first and a channel message when none of
those is due.

`channel.extract_next(zone)` returns the oldest such message above the mark row `('extract', 'channel', <message
id>)`. The message's reference is `chan:<message_id>`, and its origin is `<channel>:<sender> in <room>`, each by its
name when one is stored and its key otherwise. A valid item becomes one line by `brain.add_channel_line`, graded
`external`, with the message as its one row of `brain.line_channel_sources`. Then the mark moves to the message.

The one mark gives two limits:

- A live message in a room the person has not written in yet is passed over. Once the mark moves past it, it is not
  read, even after the person writes in that room.
- A changed message keeps its `message_id`, so the mark is already past it, and it is not asked again.

## The roster id on a page

`brain.pages.roster_person` is the roster row of a page's person. A trigger of the store fills it on each insert and
update of a page, so no writer of a page passes it. The mark is the file's front matter mark, `marked_person`, or for
a rows-only page its `person`. Two marks name a row:

- `owner` names the owner row.
- `roster:<n>` names row n, when that row exists, or the row that person n was joined into
  ([above](#the-answers)).

Any other mark leaves `roster_person` NULL. A page marked `roster:<n>` before row n exists keeps NULL until the page
row is written again. A conclusion about the person is a line on the page, and it carries the row through its page.

Nothing in `roster` points at the brain. Deleting a page deletes its lines and leaves `roster.people` and
`roster.links` as they were. Deleting a roster row clears `roster_person` on its pages.

## What intake leaves alone

Intake writes no row of `roster.people` or `roster.links`, so it links no account to a person. After its commit the
run proposes pairs, and only the person's answer links them. It makes no model call. The spool path of `lina-core
keep <spool file>` does not write these tables, and these tables do not feed `memory.messages`.

## The fixture

`crates/lina-core/tests/fixtures/channels/two-channels.jsonl` is an invented export of two channels, `talk` and `sms`.
The core test `crates/lina-core/tests/channels.rs` takes it in twice and once more with one message changed, marks a
page for a roster row, and leaves out the room `r-notice`. `crates/lina-core/tests/talk/channels.rs` takes it in,
then later messages, and checks which of them reach extract. `crates/lina-core/tests/linking.rs` takes it in,
answers the pairs it gives and splits a link. These are the people in it:

- Rin Avel is the person, with the own accounts `t-rin` on `talk` and `+15550100` on `sms`.
- Mira writes on both channels with the same phone and two names, `Mira Solen` and `Mira S.`.
- Tavi writes on both channels with the same name only. The `talk` account has a mail and no phone.
- Kes writes on `talk` only, in the room `r-hike`, with no phone or mail.
- Odo writes on both channels with the same phone, and every message of Odo is from March 2024.
- Front Desk writes in the room `r-notice`, where Rin never writes.

One message, `h3`, carries the attachment `trail-map.pdf`.

The fixture gives two pairs. Pair 1 is Mira's `talk` and `sms` accounts, by the phone `+15550111`, since the names
differ. Pair 2 is Tavi's two accounts, by the name `Tavi Orrin`. Kes shares nothing with another account. Odo's
accounts share a phone, but every message of Odo is outside the window. Front Desk never talked, since Rin never
writes in `r-notice`. Rin's accounts are the person's own.

## Not built yet

These come in later issues, in this order:

1. The channel branch of `search`, by channel and by person (lina#1846).
2. LINA Helper's reading of the messenger, then of the Mac's messages (lina#1847).
3. The chat server, mail and the work chat into the same tables (lina#1848).
4. A one-time import, by hand, of what the earlier collector kept in `memory.messages` (lina#1468).
