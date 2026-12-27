# 0002. Agents share the person's day but remember it individually

**Accepted** · [Decision index](README.md) · [Memory scopes](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/pages.md#scopes-rls-and-trust-grades)

## The choice

A person tells one agent that they moved a recording session because of a family matter. The next morning they ask the agent that keeps the schedule what is planned for the day. Does that agent know about the move? Does it mention the reason?

In personal use, every agent knows what the person did and said that day, whichever agent heard it. Each agent keeps its own memory of what the day meant. The scheduling agent gives the new time and may leave the family matter alone. The first agent may ask how things went. Both give the same time, because what happened is one shared fact.

Asking one agent to keep a secret does not hide it from the others. Whether an agent brings it up depends on its character and its relationship with the person.

## Alternatives

**Give each agent only what it heard.** This is easy to explain and keeps a confidence contained. The person then has to repeat every change to every agent, and two agents can plan the same day from different facts.

**Give all agents one shared memory, opinions included.** Nothing gets lost between them. But one agent's guess soon reads like a fact to the rest, and every agent ends up with the same relationship with the person.

**Let the person mark secrets for one agent.** This gives precise control. It also makes the person track who knows what, and an agent that hits a gap cannot explain it.

## Consequences

Facts and interpretations need separate records. A shared fact names its source. An interpretation names the agent that holds it. When one agent changes its mind, it keeps its earlier view as its own past view and leaves every other agent's memory alone. A remark from a colleague counts as something heard.

Shared knowledge gives no reason to browse. An agent opens a colleague's conversation when its work needs the decision made there. Curiosity is no reason. Team use has [different rules](0028-personal-and-team-one-product.md).

The code does not do all of this yet. Facts on shared pages reach every agent, but an agent's [search](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/pages.md#search) does not return what the person told a colleague. [Agent roles](../AGENT-ROLES.md#separate-conversation-advice-handoffs-and-workers) still keeps a summary of a private conversation private. Both are narrower than this decision and the [manifesto](../MANIFESTO.md#one-conversation-room-for-a-life). No [capture source](../core/capture.md#what-exists-today) records the rest of the day. How an agent keeps its former views is [open research](https://github.com/lina-system/lina/issues/2163). Whether agents in conversation keep what they saw apart from what they were told is unverified.
