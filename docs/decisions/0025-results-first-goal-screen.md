# 0025. A goal screen shows the result first

**Accepted** · [Decision index](README.md) · [One item in the center](../design/web-app.md#one-item-in-the-center)

## The choice

An agent has prepared the second draft of a museum leaflet. You open the goal to check one paragraph and want the opening hours moved up. What fills the screen, and where do you type?

The leaflet fills the screen. The conditions for finishing and the evidence stay beside it. You type under the leaflet, and a line above the field names the goal and the draft you are commenting on. Your comment is an instruction. It never counts as approval.

The frame is the same for every goal: progress, the next step, evidence, and what you are speaking about. Only the middle changes with the work. It can compare two versions, show what a condition affects, or hold a reply being drafted. The middle changes when you ask for something different or choose another view. A new draft announces itself and waits.

Long discussions stay in the conversation linked to the goal.

## Alternatives

**Make the goal a chat.** Everyone knows how a chat works, and instructions keep their order. The leaflet would scroll away with each reply, and you would search the messages for the current draft.

**Show the result and send all comments to the conversation.** One text field is simpler. But you would leave the paragraph you are looking at in order to describe it.

**Give each kind of work its own screen.** A contract and a poster could each have the ideal layout. You would have to learn several screens, and every new kind of work would need another one.

## Consequences

The frame must keep the evidence visible while you type. On a narrow window it becomes a tab, and the passage you selected stays above the field. The cost is less room for the result. Add a shared part only when two kinds of work need the same action and existing parts cannot provide it.

The web app differs today. A goal opens on its progress tab, results have [a tab of their own](../../apps/.agents/skills/verify-lina-app/features/item-detail.md), and the goal has no text field. Its button leads to the agent's conversation. That specification must change with the screen.

Drawings of this layout exist. Nobody has used it for real work yet, so its details may change. A later change must preserve three things: the result comes first, the evidence stays within reach, and a comment is never [an approval](0013-approve-the-exact-act.md).

[Record 0026](0026-return-to-the-same-place.md) covers leaving this screen and coming back.
