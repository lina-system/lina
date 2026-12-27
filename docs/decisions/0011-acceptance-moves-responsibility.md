# 0011. Responsibility moves only on acceptance

**Accepted** · [Decision index](README.md) · [Agent roles](../AGENT-ROLES.md#separate-conversation-advice-handoffs-and-workers)

## The choice

One agent is preparing a trade fair stand and hands the whole job to a colleague. Before the colleague replies, you raise the team from four people to six. Who changes the hotel booking?

The first agent does. It stays responsible until the colleague has seen the current scope, including the six people, and accepts. If the colleague refuses, nothing moves. A change that arrives after acceptance belongs to the colleague. Helping with one part, such as comparing hotels, never moves responsibility for the stand.

## Alternatives

**Move responsibility when the request is sent.** The first agent is free at once. But the colleague may refuse, or may never read the request, and then nobody looks after the stand.

**Let both agents share it during the change.** Someone is always watching. Each can also assume that the other made the booking, or both can make it.

**Ask the person to confirm every goal that moves.** The person sees each step. After a change of duties, they would have to approve the same decision many times.

## Consequences

Every goal has exactly one responsible agent at any moment. The cost is a review before each transfer, and a late change means another review. Permissions do not travel with the goal. The core closes open approval cards for outside actions, so the new agent [asks again](0013-approve-the-exact-act.md).

The [transfer tests](../../core/tests/transfer_general.rs) cover acceptance, refusal, a correction before acceptance and two competing requests. In each case one agent keeps the goal. A later change must preserve that result.

The current core is narrower than this decision in three ways:

- Only a message from the person in a fixed format can start a transfer. An agent cannot offer one.
- A correction cancels the pending request. The colleague cannot review the new scope until someone sends a new request.
- When the person gives an area to another agent, its open goals should follow once that agent accepts. Today [assigning an area](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/core/src/world/responsibilities.rs) leaves goals where they are.

A late answer also needs work. Suppose the first agent asked a third agent about fire rules before the transfer. That answer should reach the new agent once. Today the core [refuses it](../../core/src/talk/consult.rs) because the goal has moved. Nobody has yet compared short help, a change of area, a full transfer and a refusal in one run.
