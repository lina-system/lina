# 0010. Conversation, goal and task are three separate levels

**Accepted** · [Decision index](README.md) · [Behavior engine in the architecture](../ARCHITECTURE.md#behavior-engine-pieria)

## The choice

You ask an agent for a printed festival programme. While it works, you want to talk about dinner. An hour later you say that the cover should be blue. Must dinner wait for the draft? Where does the blue cover go?

Dinner starts at once, and the cover reaches the programme. LINA works on three levels. The conversation agrees on direction across everything you do together. A goal has its own session and carries one result to the end. A task is one piece of that work. A worker carries it out and returns the result with evidence. Conversations open goals, and only goals send tasks to workers.

## Alternatives

**Do everything in one session.** Nothing has to be passed on, because all the context is in one place. But work logs fill the conversation, and you wait for the draft before you can talk.

**Let the conversation send workers directly.** One step fewer makes small jobs quicker. When the conversation moves on, though, nobody is left to check the result or continue after a failure.

**Open a goal for every request.** One path is easy to build and explain. It also buries the work that matters under quick questions.

## Consequences

You keep talking with the same agent while its goals run, and you can write to a goal directly. Workers need the material and the criteria. They do not need the agent's voice. The cost is routing. Each new message may correct a goal, open another, add a task or set a [routine](../core/routines.md). Nobody has tested whether LINA sorts these four well.

A later change must keep workers out of reach of the conversation. Today the [tool list](../../core/src/adapters/tools.rs) gives planning to goal sessions only. Quick lookups go to subagents. The [workflow guide](../WORKFLOWS.md#when-conversation-becomes-a-goal-subagent-or-routine) says that a subagent ends with the reply that started it, but the [core can already run one in the background](../../core/src/talk/background.rs).

Two parts of the design are missing. A goal that cannot be met should end with its evidence, apart from both success and a pause. Today it is saved as `stopped`, like a goal you paused, and only the written reason tells them apart. The next goal in a project should inherit what the last one tried and why. Today a goal can only [follow a finished one to correct its result](../core/goals.md#held-judgements-and-linked-goals).

[Record 0011](0011-acceptance-moves-responsibility.md) covers who answers for a goal.
