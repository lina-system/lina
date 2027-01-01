# LINA 0003. Conversation opens goals, and a goal answers for its result

**Accepted** · 2027-01-01 · [Decision index](README.md) · [Goals and evidence](../core/goals.md)

## The choice

You ask an agent for a printed festival programme and say, "Let Codex do the layout." While it works, you talk about dinner, and then ask for a blue cover. The agent hands the job to a colleague. A worker reports "sent", but the address had a typo. Who answers for the programme, and is it done?

**Three levels stay apart.** A conversation agrees on direction. A goal has its own session and carries one result to the end. A task is one piece of that work, done by a worker. Conversations open goals, and only goals send tasks to workers. Dinner starts at once, and the blue cover reaches the programme. A quick question needs no goal.

**Responsibility moves only on acceptance.** Every goal has exactly one responsible agent. The first agent answers for the programme until the colleague has seen the current scope and accepted. Helping with a part moves nothing. Approvals do not travel with the goal.

**Done needs evidence and judgment.** The core checks what code can check, such as a file, a test run or a receipt. The responsible agent judges whether the result is what you asked for. Both must hold. A worker's report alone never closes a goal, and making a file is not the same as delivering it. You can close a goal by hand, and it then lists what was not delivered.

**Another coding tool runs only where you named it.** LINA's own worker does the rest. A request can cover a step, a goal or an open session, and the more specific one wins. Being stuck never changes who does the work. The agent may recommend another tool, and you decide.

**LINA's goal is not Daedalus's ledger.** LINA Core holds what a goal means, its priority, who answers for it and the final acceptance. Daedalus holds the steps, their dependencies, their states and the places for evidence. It says at most that a goal can be accepted ([Psyche 0013](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0013-twelve-modules-three-axes-four-layers.md#who-closes-a-goal)). LINA keeps no second state machine for steps.

## Alternatives

**Do everything in one session.** All context is in one place. Work logs fill the conversation, and you wait for the draft before you can talk.

**Move responsibility when the request is sent.** The first agent is free at once. If the colleague refuses or never reads it, nobody looks after the work.

**Trust the worker's report.** It is fast. The worker that made the mistake is also the one reporting success.

**Let the agent pick the best coding tool.** It could use each tool's strengths. You would find out afterwards which one changed your files.

## Consequences

Each new message has to be sorted: it may correct a goal, open another or ask something small. Every task says in advance what will prove it. Work may wait although another installed tool could have finished it.

When a step is blocked by a sign-in or a missing permission, only that step waits. The agent asks you to solve it and tells you once.

When a step that the method calls optional is skipped, its reason stays and the next step goes on. Skipping a required step keeps the steps after it waiting, and the goal cannot be accepted. Psyche holds this rule ([skipped steps](https://github.com/thisisjun786/psyche/blob/f459d0bf72ad1ef65852f3ecb6b1a9727642fb27/crates/harness/README.md#what-always-holds)), and LINA shows the reason on the goal.

An unknown outcome is checked before anything is repeated ([Psyche 0004](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0004-check-before-retry.md)).

The new goal code does this with a scripted model. Checking real deliveries, and naming tools other than `omo`, are not built.

A later change must keep workers out of reach of the conversation, must keep one responsible agent for each goal, and must not let a worker's word or Daedalus close one.
