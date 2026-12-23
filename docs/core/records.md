# Typed records

> Architecture: [Cognition engine (Moirai)](../ARCHITECTURE.md#cognition-engine-moirai)

A typed record is one thing the person logged about their day, such as a meal or a measurement. Records belong to the `memory` domain: the code is `core/src/memory/records.rs` and `core/src/memory/records/contract.rs`, the tables are `memory.record_*` and the reads are under `/api/lina/memory`. No type ships yet ([#1968](https://github.com/lina-system/lina/issues/1968)).

## Types and their contract

`records::declare` puts a contract in force as a row of `memory.record_types`. A version never changes. Declaring a different contract adds the next version, and declaring the same one again returns its version. An entry keeps the version it was written under.

```json
{"title": "Walk", "fields": [
  {"name": "route", "type": "text", "required": true},
  {"name": "distance", "type": "number", "required": true, "unit": "km", "total": true}
]}
```

| Key | Meaning |
| --- | --- |
| `name` | Lower-case letters, digits and `_`, starting with a letter |
| `type` | `text`, `number`, `boolean` or `date` |
| `required` | A required value left out is kept as unknown. An optional one left out is not kept |
| `unit` | The unit of a number, where it has one |
| `total` | Whether the entries of a day add up to a day total. True of a distance, false of a pulse |

The word is `record_type`. A [kind](kinds.md) is how a request is routed.

## Writing an entry

In an app conversation the agent calls `record` with `action: add` in the turn of the person's message. That message is the entry's source, so nothing re-reads the conversation later to fill in entries. The other actions, `types` and `list`, only read.

- **Outside the contract.** An undeclared field, a wrong type or a secret refuses the whole call in one line that names the field. Nothing is written.
- **Unknown.** A null is a value nobody could read or that the person did not say. The entry keeps it, and the answer names it in `unknown`. It is never zero.
- **Totals.** No contract holds a total, so a total the agent sends is refused like any undeclared field.
- **The person's own words.** An entry has the `owner` grade of its message. A message that only passes on text from someone else gives no entry, and a value found only in forwarded or pasted text is refused.
- **Photos.** `photo` counts the message's photos from 0 in the order they were sent: pictures, screen captures and image files. The entry keeps the part of the message that holds the photo and never its bytes. For a file over 8 MiB it also keeps the content hash, size and media type of the [large-file object](storage.md).
- **The day.** An entry belongs to the person's day at the time of the message, which follows their day start, unless `day` names another one.
- **Repeats.** The same values from the same message, for the same day and photo, are one entry. The repeated call returns it with `known`. Two of the same thing in one message are therefore one entry unless a field sets them apart, so the agent gives the count in a field or names which one in a text field.

## Reading

`list` and the owner's API give the entries of an inclusive range of days, at most 366, with the totals of each day. The store adds up exact decimals at every read and keeps no total. A total covers one unit: when a later version of the type declares another unit, each unit has its own total. `unknown` names the entries a total leaves out, including those whose version had no such field. With no known value the total is null. The agent's `list` shows the oldest entries that fit in 16,000 bytes and gives the number it left out in `left_out`; its totals cover them all.

| Route under `/api/lina` | Gives |
| --- | --- |
| `GET /memory/record-types` | The version in force of every type |
| `GET /memory/records?record_type=&from=&to=` | Entries and day totals |
| `GET /memory/records/{id}` | One entry with its revisions and their sources |
| `GET /memory/records/{id}/photo` | The photo, or the address of its large-file object |

These routes take the owner's token like every other read in [talk.yaml](../../contracts/openapi/talk.yaml).

## Tables, holders and forgetting

`memory.record_entries` holds identity only. `memory.record_revisions` is append-only with one current revision for each entry and a unique source key. `memory.record_sources` names the message and part each revision rests on. `lina_app` reads these tables and writes only through `memory.declare_record_type` and `memory.add_record`.

Every agent of the person reads an entry (`agent_id` is `*`). `holder` is the holder of the conversation it came from, so another person reads neither the entry nor its photo ([scopes](pages.md#scopes-rls-and-trust-grades)). The original message stays readable only to the agent it was sent to.

Forgetting or deleting a message removes, in the same transaction, the revisions that rest on it alone and each entry left with none. `memory.add_record` locks the message and refuses one that is forgotten, so neither a write under way nor a repeated call brings the entry back. When the message of a later revision goes, the newest revision left is in force again.

The same transaction scrubs every earlier `record` result that names the entry, in every agent's conversation, through `talk.forget_quoted_results`, as it does for `search` and `open`. The whole result goes, because the day totals in it come from the entry too. A result still on its way is checked against the forget mark before it is delivered. The arguments of the `add` call and the agent's own words stay, as they do for `remember`.

## Why not `memory.milestones`

`memory.milestones` (migration `0325`) already had one current revision, a replay by source key and holder isolation, and records reuse that pattern. They do not reuse its tables: a milestone belongs to a project page and its claims hold only a due date, with memory lines as evidence. A record has no page, holds the values its type declares, and cites a message or a photo in it.
