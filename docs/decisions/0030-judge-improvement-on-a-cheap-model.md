# 0030. An improvement counts when it shows on a cheap model in a paired comparison

**Accepted** · [Decision index](README.md) · [Before accepting an entry](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/LIBRARY-GUIDE.md#before-accepting-an-entry)

## The choice

A new instruction tells workers to recount every box before they write a packing list. On a cheap model, wrong lists drop from nine in forty to three. On an expensive model, they rise from one to two. Should LINA adopt the instruction?

It should, for every model. A new way of working is adopted when it gives better results on a cheap model. It does not also have to help an expensive one, and LINA keeps no second method for the model that got worse.

The comparison must be paired. Both sides get the same requests, the same starting state and the same model. Only the method changes. If the tools or permissions also differ, the report says so. If nobody can tell which change helped, nobody claims an improvement.

## Alternatives

**Use the new method only on models it helps.** Each model would get its best result. Every method would then need several versions, and each model change would raise the question again.

**Require an improvement on every model.** This protects results that are already good. An expensive model makes few of these mistakes, so a useful change could fail for lack of room to improve.

**Compare the new setup with last month's results.** This needs no extra runs. A new model or an easier set of requests could take the credit.

## Consequences

LINA accepts that an expensive model may do worse. In return, there is one method to maintain.

The grader needs testing too. Grade the same results again in a different order and wording. If the verdict flips, discard that grading. Check it against run records and human judgments as well. Count ungradable results and retries apart from passes and failures.

Today [`goals grade`](../core/grade.md#the-verdict-and-the-table) reviews results blind and in random order. It compares runs for two switches only and asks whether the second is "not worse". It does not check that both runs used the same model, and it does not repeat a review in another order.

One difference between models already exists. Workers on some models get [another file edit tool](../core/nodes.md#worker-package). Whether this rule covers tool formats is undecided.

A [study with invented tasks](../research/2188-worker-task-context.md) paired different worker briefs on one low-cost model. Nobody has yet compared an old and a new method on full worker runs under this rule, or tested a grader this way. A [live comparison of judge decisions](https://github.com/lina-system/lina/issues/1785) is open.

A later change may replace the cheap model. It must keep the pairing and the single method.
