# 0016. A required module that does not come back stops the product

**Accepted** · [Decision index](README.md) · [Shared core platform](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/README.md#shared-core-platform)

## The choice

On Monday a person tells an agent that a guest is allergic to nuts. On Friday the memory module breaks and stays broken. The person asks for a dinner menu. An agent without its memory can still write a good menu, and it may contain walnuts.

LINA stops instead. If a module the product needs fails and does not come back after a limited number of tries, the whole product stops and the app says why. After the repair, work continues from the last committed record.

Some failures are smaller. LINA repeats a memory search that was late once. When a worker node or a personal device drops out, only its own work waits or moves elsewhere. The graph database may stay down because PostgreSQL holds the facts and gives the same answer, a rule that [Psyche now keeps](README.md#moved-to-psyche).

## Alternatives

**Keep the healthy parts running.** The person could still read a schedule while memory is down. But nothing in an answer shows what is missing from it. Every combination of broken parts would also need its own tests.

**Stop at the first error.** This is the simplest rule. A connection lost for two seconds would interrupt everyone's work.

**Switch to a substitute.** Another model could keep the conversation going. The person would get answers from a model nobody chose.

## Consequences

A small fault can now make everything unavailable, so recovery has to be quick and automatic. The model gateway follows the same rule. Without it no agent can speak, so the app shows a fixed text of its own and never presents it as an agent's reply. When work resumes, an act that may already have happened is [checked before it is repeated](0015-check-before-retry.md).

Today only part of this works. A panic or a lost database lock ends the core, and the service starts it again. Other failures leave the product running. A memory refiner that hits an error logs it and waits for its next pass. A rejected embedding model leaves [search on words alone](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/pages.md#vector-index). When the gateway is down, a routine that needs a model [is recorded as failed](../core/routines.md#built-in-read-only-checks) and the core carries on. [Issue 2712](https://github.com/lina-system/lina/issues/2712) tracks the shared stop, and [issue 2292](https://github.com/lina-system/lina/issues/2292) covers the gateway.

The tests that break each module in turn and check the work after recovery are part of that open work.

World switched off is a setting and [stops nothing else](0007-world-and-work-independent.md). A later change may add a module to the exceptions only if every answer stays the same without it.
