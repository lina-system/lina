# Information feed

> Architecture: [Cognition engine (Moirai)](../ARCHITECTURE.md#cognition-engine-moirai)

## What the person chooses

The person chooses the topics and sources their agents follow, and says what they think of single items. Migration `0381` keeps both. Every row belongs to the person (`holder`), so the choices stay when the person changes agents.

| Table | Holds |
| --- | --- |
| `memory.feed_settings` | One row for each person: the settings revision, and the lock that every change and publication takes |
| `memory.feed_follows` | A topic or source, the agents that check it, the interval, `active` or `paused`, and a revision. A removed follow keeps its row with `removed_at` |
| `memory.feed_feedback` | Append-only signals on an item, topic or source. An undo is a later row whose `undoes` names the row it takes back |
| `memory.feed_requests` | The answer each client request got, so a retry gets the same answer and changes nothing |

These choices affect the feed alone. They never create a [standing rule](pages.md), a permission, a goal, a to-do, a notice or a message.

Item ids are opaque text until [#818](https://github.com/lina-system/lina/issues/818) defines cards.

### Check interval

A follow with no chosen interval is checked every 6 hours, at any hour. That default is provisional and is set only in `memory.feed_default_check_minutes()`. The shortest interval is 15 minutes, the same spacing as [routines](routines.md). The settings response returns the interval in effect for each follow.

## Signals and how they combine

| Signal | Target | Effect |
| --- | --- | --- |
| `read` | item | Marks it as read. No preference, no permission |
| `save` | item | Keeps it as saved |
| `hide` | item | Keeps this one item out of the feed, after a refresh too |
| `fewer` | item, topic, source | Asks for fewer like it. Blocks nothing |
| `exclude` | topic, source | Keeps everything from it out, whichever agent finds it |

One rule resolves contradictory signals. **A signal stands until it is undone, and among standing signals the most restrictive wins, whatever their order.** Excluding wins over following and over `fewer`. Hiding wins over saving. A signal that already stands is not recorded again, so one undo restores exactly what held before. An explicit signal is never replaced by an inference.

Topics compare without regard to case or repeated spaces. Sources compare without the scheme, a leading `www.`, the fragment and trailing slashes. An excluded source covers every address below it, but not its subdomains.

## What an agent can learn

| Caller | Can read |
| --- | --- |
| The person, outside an agent scope | All their follows, their feedback and what holds for an item |
| An agent | The follows that name it (`feed_follows_readers`), and `memory.feed_checks()` for those to check now |
| Another person, or an agent acting for them | Nothing (`public.lina_apply_holder_rls`) |

An agent cannot read feedback. To respect an exclusion, it asks `memory.feed_excluded(topics, sources)` about a candidate it already holds and gets yes or no. The answer never names the topic or source that matched, or the agent that holds it. An agent that guesses a name can still learn whether that name is excluded. `memory.feed_publish_check` answers `unassigned` for a follow that does not name the agent, whether or not it exists.

## Publishing under changed settings

A check can outlive the settings it started with. The transaction that publishes calls `preferences::publish_check` (`core/src/memory/feed/preferences.rs`) before its write and publishes only on `Allowed`. The call takes a shared lock on the person's settings row, and every change takes that row exclusively:

- A change that commits first is seen, and the answer is `Paused`, `Removed`, `Unassigned` or `Excluded`.
- A change that comes later waits until the publication ends.

The settings revision rises with every change to a follow and with each new or undone exclusion. A check compares it with the revision `checks` gave it at the start to tell that something changed.

## Feed settings API

The routes under `/api/lina/feed` ([memory.yaml](../../contracts/openapi/memory.yaml)) answer an [owner device](README.md#owner-client-gate) only.

- `GET /feed/settings` returns the follows, the feedback in effect, the agents that can check something and `guide`, the words for a person who follows nothing yet.
- Each change returns an `explanation` to show: its effect, which agents check the subject and when.
- Each change carries a `request_id` the client makes once. A retry sends the same one. Another change with that id gets `409 request_reused`.
- A change to a follow carries the `revision` read last. `409 stale` returns the follow as it is now in `current`.
