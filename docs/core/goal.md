# The goal session

A goal has its own conversation, of kind `goal`, and a session in it that drives the goal's tasks through runs
(lina#1080, build 3 design on lina#1306). The session plans and verifies; it never does the work itself. A task is done
only by facts the core checked ([verify.md](verify.md)), or, for a handed task, by the end of its linked goal
([A handed part](#a-handed-part)). Every decision is read from rows of the work record ([work.md](work.md)) and of
`memory.messages`. `crates/lina-core/src/goal.rs` joins the record to the turns, and `crates/lina-core/src/drive.rs`
holds the rules. The rules call no model. The sentence of a to-do from rule 3 or rule 7 is one request after that
to-do is committed.

## Opening a goal

The agent opens a goal from its app conversation with `goal_open`. One transaction inserts the goal's conversation,
whose system prompt is the one an app conversation gets ([talk.md](talk.md#how-a-turn-is-stored)), then the fixed goal
section (`crates/lina-core/src/goal.md`, the same for every agent), the goal row, and the goal's one card in the turn's
conversation ([What the person sees](#what-the-person-sees)). The goal then reads `running` with the detail `plan`, and the
driver wakes its session. While the person's open judgement to-dos are at the ceiling, a goal with no task and no wake
reads `not_started` instead, and its detail is `judgement to-dos are at the ceiling`. The driver does not wake that
goal. When the count falls below the ceiling it reads `running` with `plan`, and the next pass wakes its session. A
goal that already has a task or a wake is read and driven as before. `purpose` is why the person wants it, stored on
the goal, and the item read returns it.

Opening with one of the person's areas, by its exact name, puts the goal there. Any other name is refused, and
nothing is written; the refusal names the areas. An area stays after its last goal leaves. Naming no area leaves the
goal in the inbox. `goal_set` sets or changes an open goal's area the same way, and does not create one.

## A turn stands alone

A request of a goal turn is the system prompt and the rows of that turn only, so its conversation is never compressed
([compress.md](compress.md)). The stored prompt carries the briefing ([talk.md](talk.md#the-briefing)) as it read when
the goal was opened. When a goal turn starts, the core renders the fixed rules the agent may read; when the stored
prompt does not hold them as rendered, it renders the whole prompt again, cards and persona too, and stores it before
the turn's first request. A card that changed alone renders nothing: the session looks up what is new. The turn's first
message, labelled
`[LINA goal]` with speaker `gateway`, is the digest the core renders from the rows when it admits the turn: the title
and direction; the reading of `work.goal_stand` with its detail lines; the goal's decisions in order, each once with
who made it and the tier of a choice that has one, and a decision that holds a write's data as that data; the tasks in order with their done condition, state and runs (a run with a verdict on one line, a live run or
one that waits for a verdict with its whole result, and a queued run no joined machine can take with `no machine can take it` on its line); the proven tools of each joined machine, with `reads the web` on a tool that reads it there; the open to-dos with their ids, then the agent's other open to-dos and what the person answered of them since the session's last turn; the runs and wakes used; the last
eight messages the conversation's history shows; and what the person said about the goal that was not yet told. It
ends with `Why you are woken: <why>`. So everything the session must keep goes into the record through its tools, and
a request only appends to the one before it within the turn.

The digest names the person's messages a decision of theirs can cite (lina#1858). `goal_open` adds the goal's id to
`native.opened`, the list of goals the person's latest message of its turn opened, so the direction line reads `Direction, the person's from
message <id>: <direction>`; a goal opened with no message of the person, and a handed part, read `Direction:
<direction>`. Each of the person's words under `The person said about this goal:`, in the digest and in the note,
reads `message <id>: <words>`.

When a planned task names a tool that fails its proof on a machine the goal's agent keeps, the digest lists it under
`Failing tools this plan needs:`, one line
`- <tool> on <machine>: <kind>, exit <code or none>, since <YYYY-MM-DDTHH:MMZ>`. A tool the plan does not name is left
out, and so is a tool of a done or dropped task.

Under each proven or accepted run the digest names the files it handed in, one line each, `open file:<run>/<name>`.
The session reads one with [`open`](tools/open.md), and so does the agent that keeps the goal from its app
conversation.

A message the person writes in the goal's conversation (`POST /api/lina/work/items/{item_id}/talk` on the goal or one
of its items) opens a turn there: the digest first, woken because the person wrote, then the person's message, which
points at the item. The history of that conversation (`GET` on the same path) never shows a digest or a note row.

## What the person said elsewhere

A message of the person in the app conversation points at a goal when it carries `native.ref = {kind: item, id:
<goal>}`: the item talk path stores it so, and `goal_tell` sets it on the person's latest message of the turn. Such
words reach the goal's session through the digest or the note that renders them, which sets `native.told` on the row in
the same transaction to the id of the goal turn that carries them, so no later turn reads them again while that turn
is queued, running or complete. When that turn failed or was interrupted (the person stopped it, or a restart of the
core cut it off), the session may never have read them, so the next digest or note carries them again and names its
own turn. When the person's words are a decision they already made, the session records it with `plan` as decided by
the person, citing their message, and opens no to-do for it.

The driver wakes the session (rule 2) for words never told, and for words whose turn failed at most `tries` times in a
row: once the goal conversation's last `tries` turns all failed or were interrupted, it wakes no more for them. Words
of an interrupted turn wake nothing, since the person's stop and a restart leave the same state and a stop must not
start the session again. The session's next turn for any other reason (new words of the person, an answer, a rule 6
wake, the person's message in the goal's conversation) carries them. For a stopped goal, such words wait for that turn,
and nothing tells the person their words did not get through; they see their own turns fail on the same model.

## The one appended note

Right before each request of a turn, after the steering messages are taken ([talk.md](talk.md)), the core may store
one `user` row in the running turn, labelled `[LINA note]` with speaker `gateway` and `native.note` set:

- In a goal turn, the person's untold words about the goal.
- In an app turn, the line of each goal of the agent whose line changed since the conversation's last note:
  `<title> (goal <id>): <state> - <detail>`, then the goal's own line. The note keeps the lines it showed in
  `native.note.goals`, and the next step compares with them. A goal that is done drops out after one last line. The
  note also carries the agent's open to-dos, goals' included, as `<id> <what>. Choices: a / b. Where: <where>`, kept in
  `native.note.todos` and shown in full under `Your open to-dos:` when they differ from the last note's (`none` when
  there are none), and what the person answered of a goal's to-dos since the conversation's last note, or with no note
  since its latest earlier turn, as `<what> -> <answer>. Where: <where>` under `The person answered:`. A to-do of no
  goal is not listed there as answered: its answer is its own turn.
- In an app turn of the agent that watches all goals (lina#1416), the same for every agent's goals. That agent is the
  person's `watch_agent` ([settings.md](settings.md)). Any other agent, the `lina_agent` included, is told only its
  own goals, and with `watch_agent` unset no agent is told another agent's goal. The watcher's note covers every
  agent's goals:
  each line names its keeper, `<title> (goal <id>, kept by <agent>): <state> - <detail>`, and the note ends with
  `Now: <count> <reading>, ... Stuck now: <title> (goal <id>, kept by <agent>); ...` (or `none`) over the goals open
  now. A goal held at the ceiling counts as `not_started`. The work tables carry no agent scope, so the watcher's own transaction reads every goal's row and stand; the
  views read only `work.*`, and the agent policy still hides every other agent's conversations and messages.

No change, no row. A note is a stored row
of the turn, so a later request carries it unchanged and the cached prefix stays. The history does not show it.

## The driver

`drive::pass` runs when `lina-core serve` starts, after each commit that appended an event, and at least every 10
seconds. It first verifies every `checking` run ([verify.md](verify.md)), then shows the held to-dos that are due or
whose goal has no other work ([Held judgements](#held-judgements)). Then it reads each goal that is `open` or
`stopped`, oldest first, and applies the rules in order in one transaction of the goal's agent. Every action is
guarded by state, so a second pass over the same rows changes nothing. The rules call no model. The sentence of a
to-do from rule 3 or 7 is one request after that to-do is committed, in the goal's agent's voice. That request runs
on its own task, outside the pass's lock and off the tick, so one slow reply does not hold the next pass. The to-do
is already open, with an empty line, while the request runs. The sentence goes through the same language check as a
reply ([voice.md](voice.md)). The check sets aside codes, names and quotations. Hangul is Korean, Cyrillic is
Russian, kana is Japanese, and Latin is English unless the words are Spanish. A Korean sentence that names something
in Latin, such as `API 개선 완료`, passes. A Spanish sentence does not pass for an English title. The reply is kept
only when it is one line and one sentence. A failed request, an empty reply, a reply of another shape, or a reply
in another language leaves the line empty, and the next pass does not ask again. An error
in one goal's transaction is reported and the pass goes on with the next goal. After each pass the same loop asks
for the sentence of each notice a core event wrote ([notices.md](notices.md#the-agents-sentence)).
`serve --goal-driver off` is for tests: a core started with it drives no goal and asks for no notice's sentence.

| Rule | When | Action |
| --- | --- | --- |
| 1. Agent | the core does not serve the goal's agent | skip the goal |
| 2. Words | no turn of the goal's conversation is queued or running, and the person's words about it are untold, or a turn that carried them failed and the conversation's last `tries` turns did not all fail or end interrupted, or a to-do of it was answered since its session last read the record | admit a wake that counts no wake; it is the only rule a stopped goal gets, so the person's word can resume it |
| 3. Limits | the goal's runs since it last opened reach `runs`, or its wakes reach `wakes` | stop the goal (the reason is the cause `runs` or `wakes`) and open one to-do (`limit:<goal>`) carrying state `stopped`, that cause, and the options `continue` and `stop` with `continue` recommended. The card has no text. The goal's agent then writes the sentence in one request; a failed request, an empty reply, a reply that is not one line and one sentence, or a reply in another language leaves it empty |
| 4. Follow-up | a planned task's latest run was rejected by the core for a cause other than `lost`, and no open to-do names the task | queue one follow-up run whose brief adds the rejection's cause and the run's result, within `follow_ups` and `attempts` |
| 5. Start | a task is ready: planned, not handed, never run, every `after` task done, no open to-do names it | queue its first run, in task order, while the goal has fewer than `live` runs queued or running |
| 6. Wake | the goal reads `running` and no turn of its conversation is queued or running | count a wake and admit a turn whose why is the reading's detail. A goal that reads `not_started` is not woken. When the open judgement count falls below the ceiling, that goal reads `running` with `plan` and the next pass wakes it |
| 7. Stuck | the goal reads `stuck` and no turn of its conversation is queued or running | open one to-do (`stuck:<goal>`) carrying state `stuck`, the cause `no_progress` or the latest failed turn's error as it was recorded, and the options `change` and `stop` with `change` recommended. The card has no text. The sentence is the same one request as rule 3 |

In rule 2 a to-do is answered when it is `done` and the person ended it through the record after the session's last
turn was admitted, or an agent ended it with `todo_close`, as the conversation session does on the person's answer in
the chat, after that turn ended. The person's answer during a turn came after that turn's digest, so it wakes the
session again; a to-do the session closes itself is older than its own turn's end, so it wakes nothing. A to-do the
core ended never counts. One answer is missed: an agent's close from the chat while a turn of the goal's session is
queued or running, since that turn's digest was written when it was admitted.

| Limit | Value | Counts |
| --- | --- | --- |
| `live` | 3 | runs of one goal queued or running at once; rules 4 and 5 and a retry through `verify` start none past it |
| `attempts` | 3 | runs of one task whose cause is not `lost` |
| `follow_ups` | 1 | runs the core queues by itself after its own rejection, since the last run it did not queue |
| `runs` | 40 | runs of one goal since it last opened |
| `wakes` | 60 | wakes of one goal's session; resuming the goal starts a fresh count |
| `tries` | 3 | wakes in a row for the person's words that did not complete, before the driver stops waking for them |

A run's brief is the task's brief, or a retry's, then the person's answers on the task, then the skills the task
names, then for a follow-up the rejection's cause and the run's result. When the core gives the run to a runner, it
ends the brief with the rules of the task's kind (`crate::guidance`): every kind gets the folder rule, the RESULT.md
rule and the stop-for-approval rule, code gets the commit rule and other the artifacts rule. After the rules it names
the files of the tasks in the task's `after`, one line each, `after/<task>/<name>: from task <n>, <title>`, the files of
the last proven or accepted run of each such task, which the runner writes read-only into the run's folder
([runner.md](runner.md)). The stored brief does not hold them, and the plain subagent reads its own in its system prompt. `plan` refuses a skill name that
[`skills_list`](tools/skills_list.md) does not return, so that name never becomes a task and no run is made. It also
refuses skills on a subagent task, which does not load them. A silent machine's run is held, and a run that is taken or
cancelled is followed by the next attempt there ([runner.md](runner.md)), not here. A wake is admitted in the same transaction as its count.

An approval is for an act on the person's ground, and the session asks with `todo_open` only then. A tool the machine's
settings refused is not one: `verify` with `retry` and a brief that does not need it. A retry keeps the task's tool.
To run the work with another tool, the session drops the task and adds it again with that tool. If the work cannot be
done without it, `verify` with `reject`, then `goal_set` with `stopped` and `why` set to what stopped it, and the
session says so in its reply. With no machine joined a queued run waits, and its line says so. The session does not ask
the person about it and does not plan again because of it.

Workers read the public web on their own, and the session never asks the person to allow it. A run whose cause ends
`needs web` could not reach the web with its tool on its machine ([runner.md](runner.md)). A task that needs the web
names a tool that reads it. The digest says which proven tool reads the web on which joined machine, and says nothing
for a tool that does not. The session drops that task and adds it again with a tool that reads the web. When no
joined machine offers one, it stops the goal with that as `why`.

A task `plan` adds may carry `needs`, what the machine that runs it must have: `os` (`linux` or `macos`), `memory`, the
least in MiB, `gpu_memory`, the least memory in MiB of the one GPU the run holds, `permissions`
(`screen_recording`, `accessibility`), `steady` and `fast_link`
([work.md](work.md)). A task with `gpu_memory` is a batch GPU run ([runner.md](runner.md)). Left out, any machine does.
`plan` refuses a need or a value it does not know, naming the task.
It also refuses needs on a subagent task, which the core runs, and on a handed part.

A skill may say the same keys as `needs:` in its frontmatter. `plan`
joins a task's own needs with those of the row of its tool ([runner.md](runner.md)), of its skills and of the skills
they call. It refuses the plan on a need or a value it does not know in a skill, and on two different `os` values, as
`the needs of '<title>': ...`, which names the tool or the skill.
When the core cannot give the skills, the task is planned unjoined, and the poll joins it before the match
([runner.md](runner.md)).

## Held judgements

At most a set number of new judgement to-dos reach the person in a day, at set times (lina#1540). `todo_open` holds a
to-do when all of these are true:

- it is a judgement;
- the turn is in a goal's conversation;
- the turn holds no message of the person, and none was told to it with `goal_tell`;
- it is not due today: it has no `due`, or `due` is after today in the person's zone;
- the goal has other work with the named task left out.

A judgement is held only while its goal has other work, since holding it otherwise stops the goal without a word. The
goal has other work when one of its runs is `queued`, `running` or `checking`, another of its tasks is ready to start
(rule 5), or one of its handed tasks is planned and its linked goal is open.

A held to-do is open with `shown_at` empty ([work.md](work.md)). The call writes no card and streams none, and its
result is `{"todo": <id>, "shown": "at the next set time, or sooner when the goal has no other work"}`. An open to-do
parks the task it names, held or not, so rules 4 and 5 leave that task and the goal's other tasks go on. Approvals,
questions that outlived their turn and to-dos that are no judgement are never held. A repeat call that would show at
once (due today, the person's message in the turn, no judgement, the person's conversation, or a goal with no other
work) shows a held to-do at once, and it does not count toward the ceiling.

A pass shows held to-dos by rows alone. First it shows at once, outside the set times and the count, each held to-do
whose goal has come to have no other work. Then it takes the latest set time of today that has passed; before the
first one it shows nothing. It shows the open held to-dos opened by that time, oldest first, while fewer than the
ceiling were shown this way today. A to-do shown at once does not count. The day and the set times are read in the
person's zone: `memory.agents.timezone` of the person's `lina_agent`, or UTC when `lina_agent` is unset. The ceiling
and the set times are work settings ([settings.md](settings.md#to-dos)). Each to-do's `shown_at`, its `todo` event and
its card in the keeper's app conversation are one commit. A to-do whose keeper the core does not serve is shown with
no card. The pass keeps no state of its own, so a second pass or a restart loses no to-do and shows none twice.

## A handed part

One agent hands a part of its goal to another agent as a linked goal (lina#1321). The part is a task of the first goal,
of kind `other`, whose `doer` is the other agent. The linked goal is that agent's own goal, with its own conversation
and session, and `work.goals.task_id` names the task it carries. It plans, runs and verifies like any goal. Its work
that is not code is a task with tool `subagent` ([verify.md](verify.md#the-plain-subagent)).

- `plan` takes `agent` on a task it adds. It refuses the goal's own agent, an agent the core does not serve, a task of
  kind `code`, and a task with `tool` or `after`: a part is handed when it can start.
- The same commit adds the task, opens the linked goal and writes its card in the first agent's app conversation. The
  linked goal's title is the task's title, its direction the task's brief, its purpose null, and its first decision, of origin `agent`
  with no tier, the task's `done_when`. The call returns the task's number, title and linked goal.
- The handed task never gets a run. While it is planned and the linked goal is open, the first goal reads `waiting`
  with the line `<doer>: <title>`, and the digest says `handed to <doer>`.
- When the linked goal is done, the same commit makes the task done with the linked goal's line. The first goal's agent
  then has the move, so rule 6 wakes it, and its digest shows that line after `handed to <doer>`.
- Dropping the handed task stops the linked goal with the drop's reason, in the same commit.
- A linked goal that stops, by its session or at a limit, leaves the handed task planned and no longer pending. The
  stop changes the first goal in the same commit, so rule 6 wakes its agent, and the digest says
  `handed to <doer>, whose goal stopped: <why>`. The session can drop the task or ask the person with `todo_open`.

The core writes no words about the handoff. The first goal's session says it in its own reply. Each agent's turns stay
in its own conversations, so only the first agent answers the person in its chat.

Stopping the first goal stops the open linked goal of each planned handed task with the same reason, and theirs in
turn, in the same commit. Resuming the first goal resumes none of them: the linked goal's session or the person does.

## What reads stuck

`work.goal_stand` reads `stuck` when the goal's agent has the move and the session was woken three times with no
change to the goal. A failed turn checks nothing and changes nothing, so it counts. The third wake reads `stuck` while
its turn runs, and only its end shows whether it changed nothing, so rule 7 waits for that end. It then asks the
person. The to-do's cause is the error of the latest failed turn of the goal's conversation, as it was recorded, or
`no_progress` when that error is empty. The goal's agent writes the sentence; the core writes none of its own. A to-do
the core raises does not reset the count, and neither does that sentence. While it is open the goal reads `waiting`
on the person, or still `stuck` when a run waits for the session's verdict, and it is not woken. The answer changes
the goal, which resets the count, and rule 2 wakes the session.

## A usage limit

A runner whose tool stopped on its usage limit ends the run with `limit_until` ([runner.md](runner.md)). The same run
goes back to `queued` with no claim, not before that time, with the cause `usage limit`. It is not verified, and no new
attempt is made. It still counts toward `live`, and the goal reads `waiting`.

## The tools

Which tools a turn is offered depends on its conversation's kind, decided when the turn starts.

| Kind | Tools |
| --- | --- |
| `app` | every tool of [tools.md](tools.md), and `goal_open`, `goal_tell`, `todo_close`, `todo_open` and `work_list` |
| `goal` | `goal_set`, `notice`, `open`, `plan`, `report`, `run_note`, `search`, `secrets`, `skills_list`, `todo_close`, `todo_open`, `verify` and `work_list`: no file, terminal, MCP, routine or `skill_view` |

With `serve --engine` a turn's tables are those of [engine.md](engine.md#a-turn-on-the-engine): a goal's is without
`skills_list`, and its note holds that list.

Each runs in one transaction of its agent, so the record's change and the one card or report it writes commit
together. A refusal is an `{"error": ...}` result the model can act on. Tasks are named by their number `n` in the
goal, never by id.

| Tool | Takes | Does |
| --- | --- | --- |
| `goal_open` | `title`, `purpose`, `direction`, `area` | opens a goal with its conversation and its one card, as above |
| `goal_tell` | `goal` | points the person's latest message of the turn at a goal of this agent that is not done; when those words are a decision the person already made, the session records it and opens no to-do; writes no message |
| `search` | `query`, `limit` | the same search a conversation turn has, over this agent's own rows, the shared rows, and every agent's goals, to-dos and decisions in the work record ([tools/search.md](tools/search.md)) |
| `open` | `ref`, `at` | the text behind a search hit, the same read a conversation turn has ([tools/open.md](tools/open.md)) |
| `secrets` | `action` (`list`, `add`, `change` or `archive`), `title`, `fields`, `field` | the same tool a conversation turn has; a write's data is also a decision of the goal, the agent's with tier 2 ([work.md](work.md)), and a notice ([notices.md](notices.md)) |
| `notice` | `line` | tells the person one sentence they need not act on, as a notice about the goal; writes no to-do, card or message ([tools/notice.md](tools/notice.md)) |
| `skills_list` | nothing | the library skills a worker of this agent's role is given, each as its folder name and one line ([tools/skills_list.md](tools/skills_list.md)) |
| `plan` | `add` tasks (`title`, `purpose`, `done_when`, `kind`, `repo`, `base`, `brief`, `skills`, `tool`, `agent`, `after`, `needs`, `secrets`), `drop` (`task`, `why`), `decided` (`said`, `tier` 1, 2 or 3, `why` on the agent's tier 3, `by` `agent` or `person`, `message`), `line` | changes the plan and the goal's line, records each `decided` entry as the agent's decision or, with `by` `person`, the person's, citing their message ([work.md](work.md)), an agent's tier-3 one with `why`, what it rests on and what changes if it is wrong in one or two sentences, an agent's tier-2 one also as its notice, and returns the tasks it added; an agent's tier-3 entry without `why` and a person's entry with no message of theirs to cite are refused and nothing of that call is written; a skill name that is not in the index, any skill or need on a subagent task, any need on a handed part, an unknown need or value, and `secrets` the vault does not answer for or that a subagent task or a handed part names ([work.md](work.md#a-tasks-secrets)) are refused and no task of that call is added; writes no message but the card of a linked goal it opens ([A handed part](#a-handed-part)) |
| `verify` | `task`, `verdict` (`accept`, `reject` or `retry`), `note`, `brief`, `line` | gives the verdict on the task's run that waits for one: an accept makes the task done, a reject leaves it planned; a retry queues a new run within `attempts` and `live`; writes no message |
| `run_note` | `task`, `words` | leaves a note for the task's running run, which its tool takes at its next step while the run goes on ([runner.md](runner.md)); a run whose tool cannot take a message while it runs is refused, and the session drops the task and adds it again; writes no message |
| `report` | `title`, `summary`, `body`, `line` | writes the session's own report, which belongs to the goal ([tools/report.md](tools/report.md)) |
| `goal_set` | `title`, `area`, `state` (`stopped`, `open` or `done`), `why`, `line`, `worked`, `failed` | renames the goal and keeps the earlier title, sets or changes its area, or stops, resumes or ends it |
| `todo_open` | `what`, `why`, `recommend` (optional: only with real ground for it), `options`, `due`, `material`, `judgement`, `same_as`, `different`, and `task` in a goal turn | opens a to-do for the person, kept by this agent, and its card in the agent's app conversation, or holds a judgement for a set time with no card yet ([Held judgements](#held-judgements)) |
| `todo_close` | `todo`, `answer`, `source` (`this_turn`, `earlier` or `evidence`) | ends an open to-do kept by this agent; `answer` is the note. Only with `this_turn`, the person's message of this turn answers the to-do, are their words the stored answer, and the call is refused in a turn with no message of theirs; `earlier` (they said or chose it before) and `evidence` (no word of theirs) store no answer. A judgement ends only with `this_turn`: `earlier` and `evidence` on an open judgement are refused in words, since on the person's ground the agent's reading of earlier talk is not an answer (lina#1858). On a goal the agent's line is a decision, with the person's words beside it when stored: the person's with `this_turn`, else the agent's ([work.md](work.md)) |
| `work_list` | `closed_days`, `done_days`, `every` | lists this agent's open to-dos (id, what, choices, where, due, who opened it) and the goals that are not done (id, title, state, detail, line), one line each, as the work view has them. `closed_days` and `done_days` add closed to-dos and done goals of that many days; none of them otherwise. Past 20 lines of either, the rest is a count. A line is cut at 180 characters, keeping the goal id, the state, and a closed mark, so the result stays within what the turn reads. `every` lists every agent's goals, and only the agent that watches all goals may ask |

A to-do needs `what` and `why`; `recommend` may be left out, and one given outside non-empty `options` is refused. `judgement`,
false unless set, marks a decision on the person's ground ([work.md](work.md)). `own` is offered only in a conversation with the person, false unless set, and records the to-do as
the person's own. It needs no reason and takes no choices, no recommendation and no judgement. A goal's conversation refuses a call that sets it. A named goal is refused.
A due day the person said as tomorrow is taken from the day line of the prompt. With options, a call opens nothing while the
agent keeps an open to-do with the same set of choices, and answers with those to-dos instead; the agent calls again with
`same_as` set to the one that is this decision, or `different: true`. A merged call makes no card unless it shows a held
to-do at once ([work.md](work.md)). [`clarify`](tools/clarify.md) takes it too, for the to-do its question becomes when
nobody answers.

The reading's detail for a run with no verdict is `verify: <task>`, a word of the view; the session answers such a wake
with `verify`. A result that says it could not do the work as asked is not accepted: for example it had no web, it was written
from memory, or it leaves most of its values still to be confirmed. Call verify with retry and a brief that can do the work.
When the task's tool is what kept it from the work, drop the task and add it again with a tool that can. If the work cannot
be done, call verify with reject, then goal_set with stopped and why set to what kept it from the work. Never end the goal
as done on such a result. A retry first takes
the events lock, as the driver does, then counts the goal's runs queued or running with the driver's own count
(`drive::live`). At `live` it changes nothing and is refused: the refusal says to retry the task when one of those
runs has ended, and to reject now a run that waits for a verdict.

## Done

`goal_set` with `done` takes `line`, one sentence for the person on what now stands. It is refused while a task is
planned or a run has no verdict, and the refusal names each. When it is taken, one transaction ends the goal with its
retro, `worked` and `failed`, and sets the goal's line to that sentence. It then opens one judgement to-do for each
decision of that goal with origin `agent`, tier 3 and a sentence, quoting that sentence, with its `why`, what the
decision rests on and what changes if it is wrong, as its reason. A tier-3 decision recorded before lina#1836 rests on nothing, and its to-do has no reason. A
decision below tier 3 opens none. The to-do's `once_key` is `decision:<decision_id>`, so a second `goal_set` or a restart opens no second
to-do for the same decision. It offers `keep` and `change`, with `keep` first and recommended. `keep` ends it.
`change`, or the person's own words, starts one turn in the agent's conversation that carries the answer. The goal is
already done, so the driver wakes nobody for that answer. Each new to-do gets one card in the agent's app
conversation, and the call writes no other message. The goal's item reads `done` with the agent's sentence, the note
of the agent's app conversation carries the line at its next step, and the driver has the agent tell the person
([Telling the end](#telling-the-end)).

## Telling the end

When a goal ends, done or stopped with its reason, the agent that keeps it tells the person in its app conversation, in
its own words, as new messages at the bottom of the thread. Three ends are not told: a linked goal's, which the first
goal's session learns of ([A handed part](#a-handed-part)); a goal the person marked done, which keeps `state_why`
`person`, where the agent's own end leaves it empty; and an end more than a day old, so a core that starts does not
tell every goal that ever ended, and a restart catches up on one day at most.

After its rules over the goals, `drive::pass` admits a turn in the app conversation for each end still to be told. It
waits while a turn of the goal's own conversation is queued or running, since the session's last turn holds the finish
report, and it skips a goal whose agent the core does not serve. There is one turn per end: its id is made from the
goal's id and the time of its end, so a second pass or a restart finds it and adds none, even when it failed or was
interrupted. A goal that resumes and ends again has a new time, so that end is told too.

The turn's first message, labelled `[LINA goal]` with speaker `gateway` and `native.ended.goal` set to the goal's id,
is for the model alone, and the history hides it as it hides a digest. Its material lines are:

- `<title> (goal <id>) ended: done`, or `<title> (goal <id>) ended: stopped - <state_why>`.
- `Line:` and the goal's line, when it has one.
- `Files:`, the files of the goal's proven and accepted runs, each as `<name>: open file:<run_id>/<name>`.
- `Reports:`, the goal's reports in their newest version, each as `<title> (report <id>): <summary>` with its body
  under it.
- `Finish report:`, what the agent said in the last complete turn of the goal's conversation.
- `Why you are woken:`, that this goal ended and the person is to be told.

A part with nothing to list is left out. The last line asks the agent to tell the person in its own words, in at most a
few sentences, to point to the goal's files and reports, to write no result, comparison or table of its own
(lina#1698), and to say nothing of earlier replies the chat does not hold.

## What the person sees

The core writes no words of its own into a conversation. What the person sees of a goal is its one item, which the app
draws from the item read ([work.md](work.md)); the record changes, and the item changes in place.

- The goal's one card, written by `goal_open` in the conversation the goal was opened from, or, for a linked goal, by
  `plan` in the app conversation of the agent that handed the part. No task gets a card.
- While the open judgement to-dos are at the ceiling, a goal with no task and no wake has state `not_started` and one
  detail line, `judgement to-dos are at the ceiling`.
- The goal's counts: the item's `goal.tasks_verified` of `goal.tasks_planned`, its tasks `done` of its tasks not
  `dropped`, read from the rows, both null while no task is left that is not dropped. A task is done when the core
  proved its run ([verify.md](verify.md)), the session accepted it with `verify`, or, for a handed task, its linked goal
  is done. A proven run moves the counts and `since` in its own commit.
- The goal's line, the sentence the session wrote last through `plan`, `verify` or `goal_set`.
- The finish report, which is the session's own turn. At the goal's end it writes the report in its own words, with
  `report` when it is longer than a few chat messages, else as its reply, then calls `goal_set` with `done`. What it
  planned it says in its own reply too.
- At the goal's end, what the agent says in its app conversation ([Telling the end](#telling-the-end)).

The digest, the note and the first message of an end's turn are rows the core writes into a turn for the model, hidden
from every history. The to-dos the driver raises (stuck, limit) are rows of the work record, shown by their cards. A
sentence the goal's agent wrote for one of them is that to-do's line. When the line is empty, the to-do still shows its
state and its cause.
