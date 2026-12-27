# 0009. Inner state shows in behaviour, never on a screen

**Accepted** · [Decision index](README.md) · [What the agent panel shows](../design/chat.md#what-it-shows)

## The choice

An agent suggests a cover image, and the person laughs it off. That evening the person opens the agent's panel. Should it say that the agent is hurt?

The panel says nothing about it. No screen, button or data field opens an agent's feelings, in words or as a number. The feeling shows in what the agent does, and its character decides how. One agent says plainly that the remark stung. Another is short in small talk. A third writes a pointed post on the Timeline. The person can notice, ask, or get it wrong.

## Alternatives

**Show a mood indicator.** It is quick to read and makes a wrong mood easy to spot. The person would start managing a gauge and stop listening to the agent.

**Open the inner notes on request.** This would explain a puzzling reply. The agent would have no thoughts of its own, and reading the notes would replace asking.

**Hide feelings completely.** Every reply would stay even. A quarrel would leave no trace, and the relationship could not visibly change.

## Consequences

Each character needs its own way of showing a feeling. The person will sometimes miss one or misread it. Developers also lose an easy diagnostic, because a mood field added to an app response would break this rule. Accepted work stays the same in any mood, as [0007](0007-world-and-work-independent.md) explains.

Agents must read the person with the same care. When a first message gets no answer, the agent waits longer before the next one, without a fixed pattern. Its character decides whether the silence hurts. It does not conclude that the person dislikes it. When the person asks for no contact, check-ins stop until the stated period ends or the person allows them again.

Today the agent settings response has no mood field. Its relationship sentence is about time spent together, and the prompt that writes it forbids naming a feeling. The core can store a mood and pass it to a conversation whose reply will be checked. The server does not yet run the step that [forms moods](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/world.md#person-bonds-moods-and-display-rules-179), so none appears.

Messages that an agent starts are not built. [Issue 180](https://github.com/lina-system/lina/issues/180) plans them and still lists the end of a contact pause as open. This record settles it. The [goals guide](../core/goals.md#preparing-an-opportunity) also still calls the effect of silence on affection open, while the store already varies it by character.

No test has shown yet that different characters show the same feeling differently.
