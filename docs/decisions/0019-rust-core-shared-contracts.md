# 0019. Rust at the centre, TypeScript where it earns its place, one shared contract

**Accepted** · [Decision index](README.md) · [Shared contracts](../ARCHITECTURE.md#shared-contracts)

## The choice

A contributor rewrites one part of the agent runtime in Rust. The new part treats a missing time limit as "no limit". The TypeScript part it replaces used a default. Both versions pass their own tests, and a job that used to stop now runs all night.

Three rules prevent this. New shared parts start in Rust. TypeScript stays where there is a written reason, and the reason is reviewed when it no longer holds. The messages between modules are defined once, in the shared contracts, and both languages must read a present, missing or unknown value the same way.

Today's reasons for TypeScript are the web screens, browser control and model providers without an official Rust library.

## Alternatives

**Rewrite the runtime in Rust at once.** This would end the two-language period sooner. It would replace working behaviour in one step, with no small part to compare or undo.

**Keep each part in its current language.** Nothing breaks today. Every new runtime feature would then add to what must move later.

**Let each side define its own messages.** Each team could move quickly. Differences would appear only when the two sides run together.

## Consequences

The runtime moves one part at a time behind the same contract. The old and new parts get the same input and the same interruptions. The new part replaces the old one only if the results match, nothing runs twice, errors and delays are no worse, and the way back works. The old part goes once nothing uses it. Until then, both need maintenance.

The core, the worker node and the existing cognition code are Rust. The runtime's agent loop is TypeScript, and its shell is Rust. A [comparison with synthetic work](../research/2186-runtime-comparison.md#8-reversible-migration-test) switched to a Rust model and back without a duplicate. It did not measure the real runtime, so Rust may not be faster.

The contract is still split. The core and the runtime each keep [their own definition](../../contracts/README.md#ownership-and-boundaries) of the messages between them. A CI check fails when a field name exists on one side only. It does not compare what a missing or unknown value means. Tests on both sides read some of the same example messages, but nobody has given both the full set of such cases. The [protocol page](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md#wire-protocol-v1) also lags behind the code. Its entry for the runtime's first message omits the `build` field that both sides have.

A later change may move the boundary between the languages. It must keep one definition of each message and a tested way back.
