# 0013. Approval covers one exact act, and preparation needs none

**Accepted** · [Decision index](README.md) · [Outward acts of a run](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/permissions.md#outward-acts-of-a-run)

## The choice

A person approves payments to a printer, a photographer and a caterer. Before the money moves, the photographer sends a new bank account. Which payments may go out?

The printer and the caterer get paid. The photographer's payment returns for a new approval, because the person never saw that account. An approval covers the act as the person saw it, including its recipient, amount and content.

Preparation needs no approval. The agent may compare the invoices, work out the difference and draft the messages with access it already has. A [guessed interest](../WORKFLOWS.md#when-an-interest-meets-an-opportunity) justifies only a light check and a suggestion. Paying, booking and contacting someone are separate acts. Anything sent in the person's name needs their approval of the final draft every time.

## Alternatives

**Approve the whole plan once.** One tap is quick, and the work never waits again. But the approval would also cover an account number that arrived later.

**Ask again for everything after any change.** This is easy to reason about. It also delays two payments that did not change, and repeated cards teach people to approve without reading.

**Ask before preparing.** The person controls every step. They also have to decide before there is anything to judge.

## Consequences

Each act needs its own card, tied to its full content. Taking back an approval stops that act and the work that depends on it. Other work keeps its deadlines. When the link is unclear, only the outward step waits. The cost is one more card whenever a detail changes.

The core already ties a card to the act's content and lets each approval start it once. Three things differ from this choice today:

- The approval also belongs to one claim of one run. When the work moves to another machine, it must ask again even if nothing changed.
- An agent should be able to send agreed material to an agreed recipient in its own name under a standing assignment. The [architecture](../ARCHITECTURE.md#authority-and-recovery) allows this, but the core has no such assignment yet and asks with a card for every outward delivery.
- A terminal command can send data written in the command itself [without a card](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/permissions.md#rules-for-a-terminal-command).

One permission is given for a site and not for an act. To measure a design, the browser of a run needs the site's styles and fonts, and asking for them can carry a short text out in an address. The person is asked for each new site and allows only that one. It never covers a message, a payment or a sign-in. This is [planned](https://github.com/lina-system/lina/issues/3000) and not in the product yet.

Nobody has yet tested whether unrelated work continues after an approval is taken back. [Issue 607](https://github.com/lina-system/lina/issues/607) tracks the wider approval rules. A later change may reduce the number of cards. It must never let an approval cover something the person did not see.
