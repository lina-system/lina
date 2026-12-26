# 0032. The core is the server, and apps and LINA OS are its clients

**Accepted** · [Decision index](README.md) · [Apps](../ARCHITECTURE.md#apps)

## The choice

A person reads a goal in the web app at work. At home they open the same goal on a computer that runs LINA OS. A week later the server is upgraded while that computer is switched off. Both screens must show the same goal, and the computer must still know what to do when it comes back with an older client.

The core does the server's work: it keeps the records, checks permissions and commits results. It draws no screens. Everything a person sees belongs to a client, and there are two kinds, developed separately:

- **Apps** open LINA on a device the person already uses.
- **LINA OS** makes LINA the computer's own interface.

Both reach the core only through the [client protocol](../../contracts/README.md).

The core and the apps stay in this repository. LINA OS stays in [its own](https://github.com/lina-system/lina-os). In `0.1.0` the core and the web app ship together as one version.

## Alternatives

**Move the apps to their own repository.** They lived in one until December 2026. A feature that touched both sides then needed two pull requests in the right order, and the app kept a copy of the protocol that fell behind. A published protocol package would reduce the second problem but not the first. Small app changes would no longer wait behind core changes in the merge queue.

**Move LINA OS into this repository.** One change could cover everything. But an operating system follows its Linux base, and testing it means building and starting an image.

**Release the apps separately now.** The core serves the web app itself, so the two are upgraded together anyway. Separate releases would add versions to support without helping anyone yet.

## Consequences

A client never keeps its own version of a fact or a permission. The core never depends on which client is asking.

Today the web app [tells the person which side to update](../development/versioning.md#the-upgrade-promise) when the releases differ. That is enough while both come in one archive. Installed apps and LINA OS will not be upgraded at the same moment as the server. Before the first of them ships, clients need releases of their own, and the core must accept older clients for a stated period. That period is not decided, and none of this is built.

LINA OS comes much later than `0.1.0` and has no date. How its screens are built is also open.

Look at the repository split again if another team takes over the apps, if their licence or visibility changes, or if a change rarely touches both sides any more.
