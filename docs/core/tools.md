# Tools

Migration `0040_core_tool_calls.sql` adds `memory.tool_calls`.

| Table | What it holds |
| --- | --- |
| `memory.tool_calls` | one tool call of a round, by conversation and call id, with its turn, its tool name, whether it may have an effect (`writes`, migration `0064`) and its state: `staged`, `done` or `unknown`. A call that asked the person also keeps `question`, `asked_at`, `answer` and `answered_at` (migration `0090`, [questions.md](questions.md#in-the-history)). Its result is the call's tool row in `memory.messages` |

## The tool round

Each request offers the core's own tools, one file each under [The tools](#the-tools). A turn of a goal's
conversation is offered only the goal tools ([goal.md](goal.md#the-tools)). A reply that ends with tool calls is a round. A
reply whose arguments are not all JSON (empty arguments count as `{}`) is neither stored nor run, and the model is asked
again; the third such reply in a row is stored with `{}` in place of each invalid call's arguments, and each call gets
an error result without running. Of identical calls, same name and same arguments in any key order, the first is kept.
One transaction then stores the reply's messages as assistant rows, with the kept calls in the last one's `tool_calls`
(an empty row carries them when the reply said nothing), and stages each call in `memory.tool_calls`; this happens
before any tool runs. A call id the conversation already has is not run again: one that is `done` gets its stored
result, any other gets an `outcome_unknown` error. The other calls run, together unless one writes a path another
touches. A call still running at the limit, 60 seconds unless `lina-core serve --tool-limit <seconds>` sets another, is
ended there; its result is an error that says it timed out, with what the call had so far. A question to the person is
asked before the call starts, so its wait is not counted; it has its own limit, `--question-limit`
([questions.md](questions.md#when-nobody-answers)). A form an MCP server sends during its call is the exception
([mcp.md](mcp.md#what-a-server-asks-during-a-call)). A call's `pre_tool_call` hooks run before its question and may
block it or change its arguments, and each call that ran is heard by its `post_tool_call` hooks with its result; the
limit counts neither ([hooks.md](hooks.md)). When a message from the person waits to steer the turn
([talk.md](talk.md#a-message-while-a-turn-runs)), the calls that have started finish under the limit, and each call
that has not started gets an error result that says it was not run, with no question and no tool frame. One transaction stores every result as a row with role
`tool`, its `tool_call_id`, `tool_name` and the result's JSON as content, in the order of the reply, and sets each
staged call `done`. The next request is read from the
store again, so it carries both. A result over its tool's budget, or the largest results of a round over 200,000
characters, are saved under `LINA_HOME/tool-results` and the model reads a preview with the saved path. When the same
call, same tool and arguments, fails or gives the same result five times in a row, the turn ends with a plain reply that
says so, stored and streamed as its final answer. The final answer, a reply with no calls, completes the turn as in
[How a turn is stored](talk.md#how-a-turn-is-stored),
and the turn's usage is that of its last call. A turn that fails mid-round keeps its rows, but no
later request carries them, and its staged calls become `unknown`; the history shows the owner's messages and the
assistant rows with text of complete and interrupted turns, never a tool row.

## Results with images

A result object may have an `images` member, a list of data URLs; the image blocks of an MCP tool's answer become
one. The round takes it out of the object, and the rest is the result's text, shortened by the budget like any other
while each image is kept whole. The row keeps the content parts in `native.parts`, in the chat-completions shape: one
`text` part, then one `image_url` part for each image. Its content is their summary, the text and an `[image]` line for
each image, so no image data reaches the search indexes. A request sends such a result as its parts, the same ones
after a restart.

The core has no list of which models take images; magpie knows. When magpie refuses a request that carries image
parts (a 4xx other than 408 and 429), the same request goes once more with each result's summary in place of its
parts. When magpie takes that one, the model's later requests carry the summaries straight away until the core
restarts. The rows keep their parts.

## The tools

Each tool has its own file under `tools/`. A new tool adds its file and one line here, in name order. The goal tools
are described together in [goal.md](goal.md#the-tools).

- [`checklist`](tools/checklist.md)
- [`clarify`](tools/clarify.md)
- [`goal_open`](goal.md#the-tools)
- [`goal_set`](goal.md#the-tools)
- [`goal_tell`](goal.md#the-tools)
- [`notice`](tools/notice.md)
- [`open`](tools/open.md): opening a person's shared page names the caller's own page about the same person when it exists, and the other way round
- [`patch`](tools/patch.md)
- [`plan`](goal.md#the-tools)
- [`read_file`](tools/read_file.md)
- [`remember`](tools/remember.md): one line about the person, sourced by the core to the person's message of the turn; a similar line comes back unwritten, and `replaces` or `keeps` says what to do with it
- [`report`](tools/report.md)
- [`search`](tools/search.md): a line hit names the page it is on, the shared one or the agent's own
- [`search_files`](tools/search_files.md)
- [`secrets`](tools/secrets.md)
- [`skill_view`](tools/skill_view.md)
- [`skills_list`](tools/skills_list.md)
- [`terminal`](tools/terminal.md)
- [`todo_close`](goal.md#the-tools): `source` is required, `this_turn`, `earlier` or `evidence`; only `this_turn` stores the person's message of the turn as the answer ([work.md](work.md))
- [`todo_open`](goal.md#the-tools): `recommend` is left out when the agent has no real ground for it; with options, it opens nothing while the agent keeps an open to-do with the same set of choices, and answers with `held`, those to-dos with their ids, `what` and place, and an `error`; the agent calls again with `same_as` (a to-do id) or `different: true` ([work.md](work.md)); with the `what` of a to-do the agent keeps open, or closed with no answer, it changes that to-do in place; `own` true, offered only in a conversation with the person, records it as the person's own
- [`verify`](goal.md#the-tools)
- [`work_list`](goal.md#the-tools): the agent's open to-dos and the goals that are not done, one line each, as the work view has them. `closed_days` and `done_days` add closed to-dos and done goals of that many days. Past 20 of either, the rest is a count. A line is cut at 180 characters, keeping the goal id, the state, and a closed mark, so the result stays within what the turn reads, including a goal turn, which has no `read_file`. `every` asks for every agent's goals, and only the agent that watches all goals may ask
- [`write_file`](tools/write_file.md)
