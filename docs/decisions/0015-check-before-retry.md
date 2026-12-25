# 0015. An unknown outcome is checked before it is repeated

**Accepted** · [Decision index](README.md) · [Outward acts](../core/goals.md#outward-acts-goalsacts)

## The choice

An agent orders 200 printed programmes. The connection drops just after it submits the order, and no confirmation arrives. Ordering again could bring 400 programmes. Giving up could leave the audience with none.

The agent first checks whether the printer has the order. If it does, the work continues from there. If it does not, the agent may order again. Until one of these is known, nothing is sent a second time. If nobody can find out, LINA tells the person that the outcome could not be confirmed.

## Alternatives

**Retry automatically.** This suits reading a page or repeating a calculation, where a second attempt does no harm. An order, a payment or an email can take effect twice.

**Treat a lost reply as a failure.** The record stays simple, with only success and failure. But the next run would see a failed order and place it again.

**Rely on the receiver to drop duplicates.** Some services accept a key that identifies a repeated request. LINA should send one where it can. Many services offer no such key, so this cannot be the only protection.

## Consequences

The core needs a third state beside done and failed. It records an act before the act starts. If the run ends without a report, the act becomes `outcome_unknown`, and a later run of the same task cannot repeat it on its own. The cost is waiting, sometimes for a person, when a retry might have been harmless.

The core cannot read any receiving service yet, so it cannot make the check itself. For acts that need approval, it asks the person whether the act was done or should be done again. Choosing to do it again is not an approval. The new attempt gets [its own card](0013-approve-the-exact-act.md), which warns about a duplicate.

When work moves to another machine, only the new run's result counts. A late result from the first machine should still be compared with it. Today the core [rejects the late result](../core/nodes.md#long-runs-and-stops) without comparing them.

Nobody has yet cut the connection to a real service just before and just after it accepts a request, or restarted the core between the two. Such a test must count what the service received, because LINA's own completion mark can be wrong.

A later change may add ways to check a receiver. It must keep the unknown state visible and must never turn a restart into a second send.
