# Notices

A notice is one line an agent tells the person (lina#1655): a choice it made that is easy to undo, or something that
happened. It is never a to-do and never a card. It writes no row of `work.todos` and no pointing message, it is not in
`work.items`, and it changes no goal. `crates/lina-core/src/work/notice.rs` holds its functions.

## The table

Migration `0153_work_notices.sql` adds `work.notices`. A row is one notice:

| Column | Holds |
| --- | --- |
| `notice_id` | its id |
| `at` | when it was written, `clock_timestamp()`, so two notices of one transaction read in the order they were written |
| `agent` | the agent that tells it, a row of `memory.agents` |
| `kind` | `word`, `secret_write` or `tool_failing` |
| `data` | what a core event wrote; null for `word`, and never null for the others |
| `sentence` | the agent's sentence: null while it is owed, `''` once it was asked for and none was kept |
| `item_id` | the goal it is about, or null; it has no foreign key, since an item is a goal, a task or a to-do |
| `read_at` | when the person marked it read, or null |

A `word` always has a sentence. The partial index `notices_owed` on `agent`, for the rows whose sentence is null, is
the claim's, which runs after every pass of the driver. The table has no `agent_id` and no row-level security, as the
work record has none ([work.md](work.md)). `lina_app` can read, add and change rows but not delete them.

## Who writes one

`notice_add` is the one writer. It writes the row and appends its event in the caller's transaction.

| Kind | Written by | `data` | `item_id` |
| --- | --- | --- | --- |
| `word` | the [`notice`](tools/notice.md) tool, or an agent's tier-2 decision `plan` records ([work.md](work.md)), in a goal's session | null; the agent's line or the decision's sentence is the sentence | the session's goal |
| `secret_write` | a write of the [`secrets`](tools/secrets.md) tool in a goal's session, in the transaction of its decision | the write's data, as the goal's decision holds it: `{action, title, vault}` with `fields` for `add` and `change`, or `restorable` for `archive` | the session's goal |
| `tool_failing` | a runner's poll that names tools which were not failing before on that machine ([runner.md](runner.md)), as a notice of the machine's keeper | `{machine, tools}`: the machine's name and each tool that began to fail, `{tool, kind, exit_code}`, by tool name, with no `tail` | null |

A secrets write in a conversation writes no notice: the agent's reply tells the person. A tool that stays failing
writes none, and a poll whose tools only stopped failing writes none.

## The agent's sentence

A core event's notice holds its data at once and has no sentence. The core writes no sentence of its own for the
person: the agent writes it, in one request after the row has committed. The request is not a turn. It runs on the
goal driver's loop ([goal.md](goal.md#the-driver)). After each pass, `notices_owed` claims the owed notices of each
agent in that agent's own transaction, the only one that sees its turns and messages, and sets their sentence to
`''`. A notice about a goal whose conversation has a turn queued or running stays owed until that turn ends, so the
session's own requests come first. Each claimed notice is asked for once, on its own task, off the pass.

The request is in the agent's voice: a conversation's system prompt for the agent, with no briefing, then
`Write one sentence for the person about what the data says happened, in the language of the goal's title, or of the
person's last words when there is no goal. Reply with that sentence alone.` Its one message is the reference, then
the kind and the data:

```
goal: <title>            (or: the person's last words: <text>)
kind: <kind>
data: <json>
```

The reference is the title of the goal the notice is about, else the newest message of the person (speaker `owner`)
in any app conversation of the agent, cut to 300 characters, empty when they have said none. The request offers no tools and names the
notice's id as its conversation. The reply is kept only when it is one line and one sentence and the same language
check as a reply's ([voice.md](voice.md)) says it is in the reference's language; an empty reference passes any
language. `notice_say` writes a kept sentence over the `''`. A failed request, an agent the core does not serve, or
any other reply leaves `''`, and nothing asks again, also after a restart.

So a notice's `sentence` is in one of three states: null, owed and not yet asked; `''`, asked once and nothing kept,
or the one request still running; and the sentence. With `lina-core serve --goal-driver off` nothing claims a notice,
so no sentence is asked for and every core event's notice stays owed. The read shows null and `''` alike, as `""`:
the app then shows the notice from its `kind` and `data`.

## The read

`lina-core serve` serves the notice paths of [`docs/api/work-client.yaml`](../api/work-client.yaml). They take the
session token and do not pass the owner-device gate.

- `GET /api/lina/notices` answers `{notices, unread}`: the newest 100 notices, newest first (`at`, then the id), read
  and unread together, and `unread`, the count of every unread notice, not only of those 100. A notice is `{id, agent,
  kind, sentence, data, item_id, at, read}`, `at` in epoch seconds. `before=<notice id>` answers the 100 notices older
  than that one, in the same order. Two notices written at the same time stay in id order, so a page neither skips nor
  repeats one. Without `before` the read is the newest 100. An id that is not a uuid, or that no notice has, is
  `404 unknown_notice`.
- `POST /api/lina/notices/{id}/read` marks the notice read (`notice_read`) and answers it. A notice read already is
  answered the same and nothing is written. An id that is not a uuid, or that no notice has, is
  `404 unknown_notice`.
- `POST /api/lina/notices/read` with `{"through": "<notice id>"}` marks read every unread notice whose `at` is at or
  before that notice's (`notices_read_through`) and answers `{"unread": <the new count>}`. A notice written after it
  stays unread. A notice with the same `at` is marked too. An id that is not a uuid, a body with no `through`, or an
  id no notice has, is `404 unknown_notice` and writes nothing.

## Events

A new notice, a kept sentence written, and a read mark each append one event `{source: "work", kind: "notice", id:
<the notice>}` in their transaction ([events.md](events.md)). A mark through one notice appends one event, whose id
is that notice, not one event per notice it marks. The claim appends none, and neither does a sentence that was not
kept, a second read mark, or a through mark that changes nothing. The app reads the list again on such an event.
