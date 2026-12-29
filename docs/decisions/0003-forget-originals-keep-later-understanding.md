# 0003. Forgetting removes the original and its direct copies, and does not rewind what followed

**Accepted, amended 2026-12-29** · [Decision index](README.md) · [Originals and forgetting](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/world.md#originals-correction-forgetting-and-excluded-rooms)

> **Amended 2026-12-29.** The owner relaxed how completely a forget must reach other records, across the whole product. A forced cascade through every derived to-do, ledger entry and note is no longer a P0 requirement. It is now P1: LINA trusts the model to find and clear the related memories and items. Where the text below requires every direct copy to go, read it as the aim of that work, not as a guarantee or a release condition. What the person settled separately still stays, and LINA must not say it removed something it did not. The [design map](../../.design-map/decisions.json) records the decision as `forget-cascade-priority`, and its `core/correction-and-forget` card holds the current criteria. The original reasoning is kept below.

## The choice

In spring a person tells an agent about a failed audition. The conversation is summarized, and another answer quotes it. In summer the person separately asks for no calls before ten. In autumn they say, "Forget what I told you about the audition." Should the quiet mornings go too?

The message goes, together with everything taken directly from it, such as copies, quotes, summaries and search entries. The quiet mornings stay, because the person settled them later in their own words. Events in the agents' World stay as well. On its next turn, an agent works from the records that remain.

A request to stop keeping a kind of detail from now on is [a different request](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/pages.md#forgetting-the-past-and-excluding-the-future). It leaves older records in place.

## Alternatives

**Hide the message and keep the data.** This is quick and can be undone. The words can still return through a summary, a search or a restored backup, so the person's request has not been met.

**Undo everything the message influenced.** This follows the request as far as it could go. No system can trace every influence on a later choice, and trying would remove settings the person still wants.

**Delete only the message.** This is simple to build. The summary would keep repeating what the person asked LINA to forget.

## Consequences

Every direct copy needs a link to its original, so that a forget can find it. A restored backup must apply later requests before anyone can read it. LINA has to say what it removed, which copies await deletion and what lies outside its control. It cannot promise to recognize every paraphrase.

[Restore](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/storage.md#recovery-and-forgetting-design) applies a list of later withdrawals and stops if the list is missing. An operator can override that stop and is warned that forgotten material may return. Repository tests cover restoring after a forget. A check on a real installation is still due.

Current behavior differs in three places. A memory line goes when any one of its sources is forgotten, even if another source supports it. A [habit](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/pages.md#habits-from-repeated-corrections-memoryhabits) ends when fewer than two of its corrections remain. The [architecture](../ARCHITECTURE.md#authority-and-recovery) removes all derivatives and lets only general temperament persist, while this decision also keeps settings and understanding settled later. The [forgetting matrix](https://github.com/lina-system/lina/issues/1933) tracks what each store must do.

A later change may find more direct copies to remove. It must leave what the person settled separately.
