# 0001. Keep an agent's identity independent of its assignments

**Accepted** · [Decision index](README.md) · [Agent roles](../AGENT-ROLES.md#identity-assignments-and-sessions-stay-separate)

## The choice

An agent reviewing a release notices that the team checked the draft agreement. The signed copy requires consent for a lyric change. Once the songwriter gives consent, should the agent keep looking for reasons to object? Could the same agent write the first draft of the next release plan?

Treat the habit of checking assumptions as a personality trait. Give the review a specific question and a stopping point. The agent can agree once the evidence settles the question and can take the writing assignment tomorrow. In an ordinary conversation, that same attention to detail might surface as a question about a date that no longer fits.

## Alternatives

**Give one agent a permanent reviewer role.** Everyone knows whom to ask. But a standing duty to challenge every proposal rewards objections after the evidence is clear. It also leaves the team dependent on that agent for a check that the work itself requires.

**Make the assignment the agent's entire identity.** Starting a fresh specialist for each task makes the brief simple. It also makes a change of duties a change of conversation partner. A person who hands scheduling to someone else still expects the colleague who planned years of releases with them to remember that shared history.

## Consequences

The design has to keep track of two things separately. The agent's experience shapes what it notices. The assignment determines which result it owes the user. A careful reviewer can miss a clause, so the release plan must still require a consent check whoever prepares it.

Take the example one step further. The reviewer finds the signed agreement while the distributor's upload receipt is missing. The review can finish. The release goal stays open. The agent responsible for the release still has to verify the upload before trying again. Asking for advice gives the reviewer no authority to submit a second copy.

When changing how agents are selected, try the example with a different reviewer. The first observation may change. The consent requirement stays the same. Responsibility for checking the receipt moves only when another agent accepts a [handoff](../AGENT-ROLES.md#separate-conversation-advice-handoffs-and-workers) of the release goal.

The [handoff tests](../../core/tests/goals_suite/handoff.rs) check that a delegated part opens one linked goal for its intended agent.
