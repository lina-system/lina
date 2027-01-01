# LINA 0001. LINA is a product built on Psyche

**Accepted, partly built** · 2027-01-01 · [Decision index](README.md) · Builds on [Psyche 0006](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0006-lina-is-built-on-psyche.md), [Psyche 0011](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0011-one-hub-many-workers.md) and [Psyche 0013](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0013-twelve-modules-three-axes-four-layers.md)

## The choice

A person starts LINA on one computer and later adds a server for heavy builds. They expect the same agents, one place to approve and stop work, and one history. A repair shop that builds its own agent needs the same server support and none of LINA's nine agents. Who builds what?

One question decides: **would another product need it unchanged? Then it is Psyche's.** LINA is one product on top.

Psyche is **one kernel, two engines and twelve modules**:

| Group | Modules |
| --- | --- |
| **`PIERIA · KERNEL`** | Core Slot, Icarus, Daedalus |
| **`MOIRAI · AGENT ENGINES`** | Clotho, Lachesis, Atropos |
| **`GAIA · FOUNDATION ENGINES`** | Mnemosyne, Themis, Rhea, Theia, Phoebe, Tethys |

LINA Core fills the Core Slot. An engine proposes and the core commits. The rules of each module are in Psyche's records and are not repeated here.

### What LINA owns

Goals and conversations, which agent takes what, the choice of what to record of a day, to-dos, the personal vault, the apps and push notifications, the signed macOS helper and its consent screen, the Desk, LINA Remote, teams and accounts, and the history of LINA's settings.

### What LINA does not build again

LINA calls Psyche for these, and removes its own copy once the part is connected:

- the stores of originals `session`, `ingest` and `capture`, and the one ledger beside them
- the `directory` of people, teams and organizations, which never merges two entries without the person
- the embedded Git server, and the one store for large files
- the way from a document in Git to what Atropos learned from it, which goes in one direction only
- worker servers, placement, isolation, the delivery ledger, outside messengers, the clock and the model gateway

**LINA takes Psyche through one dependency, `psyche-system`, at one pinned version.** It is tested with that version. Nothing in Psyche depends on LINA.

**Psyche brings an open preset and LINA makes it concrete.** LINA sets only what it needs, such as which outward acts ask first ([LINA 0004](0004-personal-and-team-authority.md)) and the screen where a person rates an answer ([LINA 0007](0007-one-core-many-screens.md)). A stricter LINA setting never becomes Psyche's default.

### 0.1.0 is complete when LINA can be used to develop LINA

The owner notices that a finished goal still shows an open question and describes the bug to LINA. A worker fixes it, but the approval card never appears, so the owner merges and upgrades from a terminal. That is not 0.1.0.

**Version 0.1.0 is complete when the owner can do all their agent work in LINA, including fixing and developing LINA itself.** Bugs may remain if LINA can be used to fix them. The web app, installation, backup, restore, upgrade and [coding tools a person names](0003-conversation-opens-goals.md) belong to it.

### Waits

Five parts have no owner yet. Who owns them is decided when they are taken up:

1. pairing phones and apps
2. automatic checks and repair of devices
3. budgets for paid tools
4. lending a signed-in browser
5. previews of a remote screen

## Alternatives

**Keep the shared backend in LINA.** Nothing would have to move. Every other product would write joining, reassigning and stopping again, and each repair would be made twice.

**Run LINA on Psyche Core.** There would be one core to keep. LINA could then decide only what that core lets a product set.

**Call 0.1.0 complete when its issues are closed.** Progress is easy to count. A closed list does not show that the parts work together.

## Consequences

LINA's release follows Psyche's. `0.0.1` includes connecting the shared backend and removing LINA's copy. Until then the code in `core/`, `services/`, `crates/`, `apps/lina-node` and `apps/lina-telegram` stays, is repaired, and gets no new shared backend features. The new core links `psyche-system` and turns on only the parts that it uses.

A later change must not add a second worker system, message store, directory or Git server to LINA, must not put goals or conversations into Psyche, and must keep the test of use for 0.1.0.
