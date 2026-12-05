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
| `kind` | `word`, `secret_write`, `tool_failing`, `channel_failing` or `channel_silent` |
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
| `tool_failing` | a runner's poll that names a tool which was working on that machine and is failing now ([runner.md](runner.md)), one notice for the poll, of the machine's keeper | `{machine, tools}`: the machine's name and each tool that stopped, `{tool, kind, exit_code, since}`, by tool name, with no `tail`. `since` is the epoch second it began to fail | null |
| `channel_failing` | the goal driver's pass for `lina_agent`, from `channel.notices_due` ([channels.md](channels.md#passes)), one notice for one failed pass of a channel and machine | `{channel, machine, code, held}`; `held` is true when the channel refused the reader and reading stops until the person lifts the hold ([channels.md](channels.md#the-hold)) | null |
| `channel_silent` | the goal driver's pass for `lina_agent`, from `channel.notices_due`, one notice for one silence of a channel | `{channel, since}`: the channel's name and the epoch second its silence began | null |

A secrets write in a conversation writes no notice: the agent's reply tells the person. A tool that was never
proven on that machine writes none. A tool that stays failing writes none, and a poll whose tools only stopped
failing writes none. With `lina_agent` unset the driver writes no channel notice and marks nothing told. A quiet
channel, one that was read with nothing new, writes none.

## The agent's sentence

A core event's notice holds its data at once and has no sentence. One request after the row has committed asks for
it. The request is not a turn. It runs on the
goal driver's loop ([goal.md](goal.md#the-driver)). After each pass, `notices_owed` claims the owed notices of each
agent in that agent's own transaction, the only one that sees its turns and messages, and sets their sentence to
`''`. A notice about a goal whose conversation has a turn queued or running stays owed until that turn ends, so the
session's own requests come first. Each claimed notice is asked for once, on its own task, off the pass.

A `secret_write` notice is asked in the agent's voice: a conversation's system prompt for the agent, with no
briefing, then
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

A `tool_failing` notice is asked with the core's own prompt, not the agent's system prompt. The message is the
reference, the machine, each tool with the UTC day of its `since`, and `sign in again` when that tool's `kind` is
`no_token`. It carries no exit code, no tail, and no other kind. The same check keeps the reply.

A `channel_failing` or `channel_silent` notice is asked and built like a `tool_failing` notice. It has the core's own
prompt, which asks for one sentence naming the channel, the machine when there is one, and what happened. The message is
the reference, the channel, the machine and the code with its `_` as spaces for `channel_failing` (and the line `on
hold: until the person lifts it` when `held`), or the UTC day the channel was last read for `channel_silent`. The same
check keeps the reply.

So a notice's `sentence` is in one of three states: null, owed and not yet asked; `''`, asked once and nothing kept,
or the one request still running; and the sentence. With `lina-core serve --goal-driver off` nothing claims a notice,
so no sentence is asked for and every core event's notice stays owed. What the read returns for null and `''` is
below.

## The read

`lina-core serve` serves the notice paths of [`docs/api/work-client.yaml`](../api/work-client.yaml). They take the
session token and do not pass the owner-device gate.

- `GET /api/lina/notices` answers `{notices, unread}`: the newest 100 notices, newest first (`at`, then the id), read
  and unread together, and `unread`, the count of every unread notice, not only of those 100. A notice is `{id, agent,
  kind, sentence, data, item_id, at, read}`, `at` in epoch seconds. `before=<notice id>` answers the 100 notices older
  than that one, in the same order. Two notices written at the same time stay in id order, so a page neither skips nor
  repeats one. Without `before` the read is the newest 100. An id that is not a uuid, or that no notice has, is
  `404 unknown_notice`.

A `word` or a `secret_write` whose sentence is null or `''` reads with `sentence` `""`. A `tool_failing` notice
whose sentence is null or `''` reads with the sentence the core builds from its data, in the language of the same
reference. The read loads that reference in the agent's own transaction, which is what can see the person's words.
An empty reference is English. The tools are named in order, joined by `, `. The day is the earliest
`since`, as UTC `YYYY-MM-DD`, and it is left out when no tool has `since`. A sign-in is named only for a tool whose
`kind` is `no_token`, for every such tool, or by name when only some of them are.

| Language | No day, no sign-in | Day, no sign-in | Day, sign in to all |
| --- | --- | --- | --- |
| English | `{tools} on {machine} stopped working.` | `{tools} on {machine} stopped working on {day}.` | `{tools} on {machine} stopped working on {day}, so sign in again.` |
| Korean | `{machine}에서 {tools} 작동이 멈췄습니다.` | `{machine}에서 {day}부터 {tools} 작동이 멈췄습니다.` | `{machine}에서 {day}부터 {tools} 작동이 멈췄으니 다시 로그인하세요.` |
| Spanish | `{tools} en {machine} dejó de funcionar.` | `{tools} en {machine} dejó de funcionar el {day}.` | `{tools} en {machine} dejó de funcionar el {day}, así que inicia sesión de nuevo.` |
| Russian | `{tools} на {machine} перестал работать.` | `С {day} {tools} на {machine} перестал работать.` | `С {day} {tools} на {machine} перестал работать, войдите снова.` |
| Japanese | `{machine}の{tools}は動いていません。` | `{machine}の{tools}は{day}から動いていません。` | `{machine}の{tools}は{day}から動いていないので、もう一度サインインしてください。` |

Two or more tools use `dejaron` and `перестали`. A sign-in for only some tools names them: English
`so sign in to {those} again`, Korean `{those}에 다시 로그인하세요`, Spanish `inicia sesión en {those} de nuevo`,
Russian `войдите в {those} снова`, Japanese `{those}にもう一度サインインしてください`. A notice that names no tool
reads `A tool stopped working.`, `도구 작동이 멈췄습니다.`, `Una herramienta dejó de funcionar.`,
`Инструмент перестал работать.`, or `ツールが動いていません。`

A `channel_failing` or `channel_silent` notice whose sentence is null or `''` reads with the sentence the core builds
from its data, in the language of the same reference:

| Language | `channel_failing` | `channel_silent` |
| --- | --- | --- |
| English | `{channel} on {machine} could not be read: {code}.` | `{channel} has not been read since {day}.` |
| Korean | `{machine}에서 {channel} 채널을 읽지 못했습니다: {code}.` | `{day}부터 {channel} 채널을 읽지 못했습니다.` |

A `channel_failing` notice with `held` true reads that the channel refused the reader and reading stops until the person
lifts the hold, for example English `{channel} on {machine} refused the reader: {code}. Reading stops until you lift the
hold.` and Korean `{machine}에서 {channel} 채널이 읽기를 거부했습니다: {code}. 보류를 풀 때까지 읽지 않습니다.` The prompt
asks the model to say so when a line says so.

The code is spoken with `_` as spaces, and `{day}` is the UTC `YYYY-MM-DD` of `since`. The other three languages read the
same sentences in their own words, the held one included.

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
