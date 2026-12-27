# 0036. RIYA connects Psyche to models, and the core decides which model and account

**Accepted, not built** · [Decision index](README.md) · Extends [0034](0034-psyche-proposes-core-commits.md) and [0035](0035-lina-is-built-on-psyche.md)

## The choice

A developer builds an agent for a repair shop on Psyche. The shop pays one model provider, and next year it changes to another. The agent should go on with the same memory and the same rules. Something has to speak to each provider, and something has to decide which one is used. If one part did both, a repair to a connection could quietly change who answers and who pays.

**The model gateway becomes a module of Psyche, and its name is RIYA.** It is a foundation engine beside Mnemosyne and Larnax: it works by fixed rules and serves every agent in the same way.

| | Decides or does |
| --- | --- |
| Core | Which model and which account a run uses, what the run may send, and when it stops |
| Icarus | Runs the agent and asks for each model call |
| RIYA | Carries the call to the chosen model on the chosen account, brings the answer back and reports what was used |

RIYA never picks another model or account by itself. When the chosen one cannot answer, it says so, and the core decides what happens next.

**Until RIYA is built, Psyche connects to Magpie**, a gateway that runs outside it. A person gives its address and a key. That is enough for `0.1.0`.

## Alternatives

**Leave the gateway outside Psyche for good.** There would be less to build. Everyone who starts with Psyche would then have to find and run a gateway before the first agent can speak.

**Put the connections into Icarus.** Each call would take one step less. The runtime would then hold the keys of every provider, next to the tools an agent runs.

**Let the gateway choose the model.** It sees limits and faults first and could change over at once. It does not know what the work is, what the person has allowed or [who pays](0021-service-chooses-models.md).

## Consequences

Psyche has six engines today. RIYA becomes the seventh when its first code exists, and its folder is named after its role then, as [for the others](0033-psyche-system.md).

Every model call goes through one gateway, now and later. The core records the model and the use of each call, because a fault cannot be traced without them. When the gateway is down, [the product stops and says so](0016-required-module-failure-stops-product.md).

Nothing in Psyche may depend on what only Magpie can do. Otherwise RIYA could not take its place without a change to the engines.

Not decided: which providers RIYA connects first, how a person signs in to one, and when the work begins.

A later change must not let the gateway choose a model or an account, and must not give Icarus the keys of a provider.
