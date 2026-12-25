# 0014. A result is done when the core has checked its evidence

**Accepted** · [Decision index](README.md) · [Run verification](../core/goals.md#run-verification-resultmd)

## The choice

A worker emails a stage plan to a venue and reports "sent". The address has a typo, and the message bounces an hour later. Is the delivery done?

It is still open. The worker's report describes what it tried. The goal was for the venue to have the plan, so the evidence must show that the message left and did not come back.

Three parties share the work. The worker carries it out. The core checks the evidence that code can check, such as a file, a test run or a receipt. The responsible agent compares the result with what the person asked for. The core records the goal as done only when both checks hold. The person can still close a goal by hand, and the goal then lists what was never delivered.

## Alternatives

**Trust the worker's report.** This is fast and works for any kind of task. But the worker that made a mistake is also the one reporting success, and the bounced message would count as delivered.

**Let the responsible agent decide alone.** The agent knows the request and can judge quality. It can also accept a convincing report without opening the file behind it.

**Let the core decide alone.** Code gives the same answer every time. It cannot tell whether a cover suits an album.

## Consequences

Every task has to say in advance what will prove it. That takes effort when planning, and a finished result may wait for its check. Judgments of quality stay with the agent, and the core records them [separately from its own checks](../ARCHITECTURE.md#from-request-to-verification). When a report and the stored record disagree, the record wins. A source that cannot be read leaves the result unconfirmed. It proves neither success nor failure.

Making a file and delivering it need separate evidence. A finished stage plan says nothing about whether the venue received it.

Today the core checks uploaded files and named proofs, and it refuses to accept a run whose proof is missing. Outward acts fall short of this choice. The core records a send as done [on the worker's report](../core/goals.md#outward-acts-goalsacts), and it cannot yet read the receiving service or notice a bounce. How long to wait for a bounce is undecided. Nobody has yet run a full delivery with changed dates and compared the messages, files, bookings and forbidden actions one by one.

A later change may add new kinds of evidence. It must keep the worker's own word from closing a goal. [Record 0015](0015-check-before-retry.md) covers a send whose result is unknown.
