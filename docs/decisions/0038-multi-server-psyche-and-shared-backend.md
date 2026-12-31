# 0038. Psyche runs across servers and owns the shared backend

**Accepted, not built** · [Decision index](README.md) · Supersedes part of [0035](0035-lina-is-built-on-psyche.md), extends [0034](0034-psyche-proposes-core-commits.md)

## The choice

A person starts on one computer. Later a build needs more memory, so they add a server. They expect the same agents, one place to approve and stop work, and no second system to look after. Another product built on Psyche needs exactly the same thing. Who joins the computers?

Psyche does. [0035](0035-lina-is-built-on-psyche.md) kept Psyche on one computer and gave the node to LINA. That fails its own test: another product would need the node unchanged, so it is Psyche's.

**Psyche is an agent system for several servers.** It starts on one computer, and a person adds worker servers when they need them.

**One central server is in charge.** It keeps the records, takes approvals, stops work and runs RIYA. Workers connect outward to it. On a single computer, that computer is both the central server and the worker. LINA has no worker node of its own and uses Psyche's workers.

**Only a device the person names as a worker takes work.** There is no separate rule for personal computers and servers. A device that nobody named takes none, even when it is idle.

**RIYA serves models to remote workers.** Its proxy is reachable only on the person's own private network. It carries calls on paid API keys and on the person's own subscription accounts. Each worker gets a short-lived token, while rotation and budgets stay on the central server. The core still [chooses the model and the account](0034-psyche-proposes-core-commits.md#psyche-system-v11).

### Moves to Psyche

LINA calls Psyche's contracts for these sixteen parts:

1. Inviting, registering and removing devices, and changing their keys
2. The outward connection of a worker
3. Giving one task to one device, giving it to another, and refusing the old result
4. Keeping results on the worker's disk and sending them again
5. Stopping remote work and confirming its end
6. Reporting what a device can do, and placing work automatically
7. Refusing work under overload and moving it elsewhere
8. An isolated slot for each task, and its cleanup
9. An outbound gate for each task, off by default
10. Carrying code, large files and the state to continue from
11. Syncing with outside Git hosts, their checks and merging
12. The RIYA proxy for remote workers
13. The clock that starts scheduled work
14. The common contract for messengers and mail, and the delivery ledger that prevents a second send
15. The path that carries an approval to and from a remote device
16. The list of devices

### Stays in LINA

1. Goals, standing duties and the review of finished work
2. Which of the nine agents takes a conversation
3. The record of the day, and to-dos taken from it
4. The personal vault
5. The web, glasses and mobile apps, and push notifications
6. The macOS screen helper
7. The Desk and its small tools
8. LINA Remote, the app for a remote screen and its sound
9. Teams and accounts
10. The history of LINA's own settings

### Waits

Five parts are not in the first move: pairing phones and apps, automatic checks and repair of devices, budgets for paid tools, lending a signed-in browser, and previews of a remote screen. Who owns them is decided when they are taken up.

**All of this is part of `0.0.1`.** Once Psyche's part is connected, LINA removes its own copy.

## Alternatives

**Keep the node in LINA, as 0035 did.** Nothing would have to move. Every other product would write joining, reassigning and stopping again, and LINA and Psyche would each keep a copy of the parts they share.

**Let every server be equal.** No single machine would matter most. Two servers could then approve, stop or record the same work differently.

**Keep personal computers out by rule.** A daily device would never slow down by surprise. The rule also refuses a person who wants to use that device, and it has to guess which kind each machine is.

**Copy the model keys to each worker.** There would be no proxy to run. Every worker would hold keys that can spend money, and removing one worker would mean changing them all.

**Move after `0.0.1`.** The first release would come sooner. It would ship a backend that is about to be removed, and people would have to migrate from it.

## Consequences

This replaces three statements of 0035: that holding several computers together is a product's part, that the node stays whole in LINA, and that Psyche alone works on one computer. Its table also gave schedules and messengers to the product. Now the clock, the messenger and mail contract and the delivery ledger are Psyche's, while what is scheduled and what is said stay LINA's. The rest of 0035 holds, including the five duties of a core and the safety rules that no product can leave out.

The central server is a single point of failure for new work. A worker that loses it keeps its results and sends them later, and a result from a replaced assignment is refused.

The outbound gate follows [0037](0037-protect-actions-not-tools.md) and [Psyche's matching record](https://github.com/thisisjun786/psyche/blob/main/docs/decisions/0010-protect-the-act-not-the-tool.md): it is off until the person turns it on. Sending outside, paying and deleting for good are still confirmed once.

Nothing has moved yet. The code in `core/`, `services/`, `crates/`, `apps/lina-node` and `apps/lina-telegram` stays until a later change connects Psyche's part and removes LINA's copy. `0.0.1` grows by this work. A single computer remains a complete installation.

The [architecture](../ARCHITECTURE.md#services) still differs. It gives worker nodes and scheduling to LINA's Services and core, and bars a user computer from running a node, with one exception for a sole computer that hosts the core. It also describes the model gateway as an external service. Only the owner approves its text, so those differences stay open here.

A later change must not add a second worker system to LINA, let a device take work that the person did not name as a worker, open the proxy beyond the person's private network, or put goals and conversations into Psyche.
