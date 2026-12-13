# The person's machines and their upkeep

> Architecture: [Device and execution boundaries](../../ARCHITECTURE.md#device-and-execution-boundaries)

A person who runs LINA often owns more than the machines that work as [nodes](nodes.md): their own computers, an always-on computer for agents, a service host with the core and its databases, a storage appliance, a host for bots that serve other people, and parts that move between machines. LINA keeps each machine in the state the person declared. The person does not check machines by hand, and no agent has to remember why a program is there.

This note describes the target. The [build order](#build-order) names the issue for each part.

## Invariant

- **One roster.** One roster per installation names every machine the person owns or lends access to: its kind, its identity, its exceptions and its data. It lives in the person's storage, not in the built-in library, and changes only by an edit with a reason that the person can review and undo. No other place lists machines by hand. Every other place that needs a machine fact is rendered from the roster or checked against it.
- **Read, never remember.** An agent reads the roster and the machine at the start of every upkeep pass. It acts on no fact that exists only in a conversation or in its memory. When the person corrects an agent about a machine, the correction becomes a roster edit in the same turn.
- **Converge what is safe, ask once for the rest.** Upkeep fixes a difference that can be undone without asking, and a second pass changes nothing. A difference whose fix cannot be undone (deleting data, a reboot, firmware, a disk wipe, an access or permission change, spending money) waits for one approval of the whole plan. Upkeep reports a program or service that the roster does not name and never removes it.
- **Proven, not claimed.** A capability counts as working only with an end-to-end check that passed after the last change to what it depends on.
- **Originals leave the machine.** Each data area marked original has a copy on another machine, a history of past points in time, and a restore test that passed within the interval the person set.

## Forcing failure

One installation cleaned up its machines by hand over one day ([#1018](https://github.com/lina-system/lina/issues/1018)). Every failure below happened because a fact lived in a person's head, in an agent's memory, or in one of several lists that disagreed.

| What happened | What was missing |
| --- | --- |
| A build node ran a conversation runner and three test databases for weeks. | The rule "a build node only builds and tests" was prose. Nothing checked it. |
| An agent called the model gateway client and the terminal layer removable. The person stopped it. | Why each program was needed lived only in memory. |
| A new node was missing from one of several machine lists. Setup skipped its install step, and a status tool failed in every session. | Machines were listed in more than one file. |
| After a new network sign-in, a node lost its network tag and access rules blocked it. The gateway still allowed the machine's old address, so the node could not reach models. | Nothing linked an identity change to the places that depend on it. |
| Network boot install was recorded as working. It had never installed a machine, because a file test in the boot menu always failed. Only the menu had been checked. | A claim had no proof level. |
| An identity bundle for reinstall was assembled by hand. Its file modes broke remote login. | The bundle had no check before use. |
| An external GPU hung on attach, and a streaming server opened capture before the display was on. | Start order lived in nobody's records. |
| A 197 GB data area had only a mirror on the same machine, with no history and no copy elsewhere. Twenty archive folders got an off-machine copy only during the cleanup. | No rule required an off-machine copy and history. |
| A gateway key kept a machine's old name after a rename. Old names stayed in several places. | A rename had no single starting point. |
| A node's token appeared in another session's tool output. No command removed the node, so its row was changed directly in the database. | `nodes::machine_remove` (`crates/lina-core/src/nodes.rs`) has no caller outside tests. No command or route removes a node or replaces its token ([#1019](https://github.com/lina-system/lina/issues/1019)). |

## Machine kinds

A kind says what a machine is for. The roster gives each machine one kind. The person can add items for one machine, and each addition carries a reason.

| Kind | Kept by | Must run | Must not run | When it stops |
| --- | --- | --- | --- | --- |
| Personal computer | The person | Owner client, helper, local model gateway client, terminal layer | Services other machines need, service databases, unattended heavy work | Nothing else stops. Checked only while it is on. |
| Agent computer | An agent | Agent host, local model gateway client, terminal layer, a whole-device node | The person's own apps and accounts | Agent capacity drops. |
| Build node, with or without GPU | An agent | `lina-node`, container runtime, toolchains. Test databases only inside a slot, gone with it. | Conversation runners, service databases, agents outside a slot, original data | Build and test capacity drops. |
| Shared node | An agent, with a window for the person | A build node's items, plus declared extras such as a display session and a streaming server | The same as a build node, apart from the declared extras | Build capacity, and the person's use of that machine. |
| Service host | A service account | The core, its databases, the model gateway, the network router, the origin of backups | Development, builds, agent work | Everything stops. |
| Outside bot host | A service account | Bots that serve other people, each with a scoped gateway key | Development, the person's own credentials | Those bots stop. |
| Storage | A service account | Backup targets, original Desk files and media | Compute work | Backups and the files it holds. |
| Attachable accelerator | The host it is attached to | A ready check on attach, then the GPU proof of [nodes.md](nodes.md#gpu-tools-and-services) | Being offered before the ready check passes | GPU work on that host. |
| Guest access | The person who lent it | A scoped gateway key: who holds it, which models, how to revoke it | Anything installed by LINA | That guest loses access. |

A shared node drains its runs before the person's session starts. An accelerator is a part, not a machine. Its record moves with it, and the host's GPU list changes when it moves.

## The roster

The roster is one document in the person's storage. A built-in kind template supplies the default items. The roster holds the person's machines and their additions.

```json
{
  "machines": [
    {
      "name": "build-a",
      "kind": "build-node",
      "status": "active",
      "identity": {
        "network_name": "build-a",
        "address": "100.64.0.12",
        "tags": ["build"],
        "host_key": "SHA256:...",
        "gateway_key": "build-a"
      },
      "items": [],
      "exceptions": [
        { "item": "display-session", "why": "The person plays games on this machine", "decided": "2026-12-13" }
      ],
      "data": [
        { "area": "/cache", "class": "rebuildable" },
        { "area": "identity-bundle", "class": "original", "copies": ["service-host"] }
      ],
      "proofs": [
        { "capability": "network-install", "level": "partial", "reached": "boot menu", "at": "2026-12-13" }
      ]
    }
  ]
}
```

A kind template lists items. Each item has an `id`, a `why`, a state (`required`, `optional` or `forbidden`), a `probe` that reads whether the item is present and running, and an optional `after` that names items which must be up first. A lint rejects an item without `why` or `probe`, a forbidden item that does not say whether it can hold data, and an exception without a reason and a date.

## Rendered places

Each roster fact that another system needs has a renderer and a checker. The renderer writes the fact into that place. The checker reports a place that names a machine, address or key that is not in the roster.

| Roster fact | Places rendered from it |
| --- | --- |
| `name` | Node list, slot tools, network boot host table, backup target names, gateway key name, terminal layer list, remote login names |
| `identity.address` | Gateway allowlist, terminal layer list, remote login names |
| `identity.tags` | Network access rules |
| `identity.host_key` | Identity bundle, known hosts on the other machines |
| `kind` | Which probes run, which backup rule applies |
| `status: retired` | Removal from each place above, node and token removal |

The person's own machines for the [rules over a remote command](permissions.md#rules-for-a-terminal-command) are the active roster entries. Today they are the joined nodes.

## The upkeep pass

1. Read the roster and the kind templates.
2. Probe each machine. A machine that runs `lina-node` reports through it. A machine that only needs upkeep joins as a node that takes no runs. An appliance that cannot run `lina-node` is read by a declared read-only probe from another machine.
3. Compare what the probes found with what the roster requires.
4. Sort each difference into a class and act on it.

| Difference | Class | What happens |
| --- | --- | --- |
| A required item is missing or stopped | Converge | Install or start it, in `after` order. |
| A rendered place is out of date | Converge | Render it again. A change to access rules or an allowlist asks. |
| A forbidden service runs and holds no original data | Converge | Stop and disable it. Keep its files. |
| A forbidden item holds data | Ask | Delete only after approval. |
| An item that neither the roster nor the kind names | Report | Ask the person once what it is. The answer becomes a roster edit. |
| An identity changed (new address, lost tag, new host key) | Ask | One plan with every rendered change. |
| A reboot, firmware update, disk wipe or purchase | Ask | One plan. |
| A backup requirement is not met | To-do | The to-do says what is missing and when the last good copy was made. |

An ask is one card with the whole plan, on the [approval floor](permissions.md#rules-for-a-terminal-command). The approval applies that plan and nothing else. A difference that is not in the plan waits for the next pass.

Each step reads the state that exists and applies only the difference. A pass that stops partway leaves nothing the next pass cannot recognize. The next pass starts again from what the probes find.

## Changing a machine

Every change starts from one roster edit. Upkeep plans the rest.

- **Add.** Write the entry. Open an invite. After the join, the plan lists every rendered place and every access change, and the person approves it once.
- **Rename.** Change `name`. The plan renames the machine in every rendered place at once, so no two machines share a name in between. The checker then finds any place that still names the old one.
- **Reinstall.** Upkeep captures the identity bundle and checks its owners and modes before the wipe. After the install it restores the bundle, checks it again, and the node rejoins under the same name.
- **Retire.** Set `status` to `retired`. The plan drains the node, recovers its runs, removes the node and its token, removes the machine from allowlists and access rules, and keeps its data as the backup rule says. The person approves it once.
- **Token exposed.** One owner command removes a node's token and opens a new join code for the same name. The old token fails on its next request, and the core recovers the node's active runs as `lost`. The same command, without the new code, removes the node.

## Proof of a capability

A capability has one of three levels.

| Level | Meaning |
| --- | --- |
| `declared` | Someone said it works. |
| `partial` | A named step passed, such as reaching the boot menu. |
| `proven` | The end-to-end check passed on a date, such as a machine installed from the network with no hands. |

Only `proven` shows as working. A change to anything the capability depends on (firmware, a driver, a boot file, a tool version) drops it to `declared` until the check passes again. GPU proofs in [nodes.md](nodes.md#gpu-tools-and-services) follow the same rule.

## Backups

The roster marks each data area `original` or `rebuildable`.

- An original area needs a copy on another machine. A mirror on the same machine or the same disk does not count. Receiving other machines' backups does not count for the storage machine's own originals.
- An original area keeps past points in time for the retention the person sets.
- A restore test passes within the interval the person sets.
- A rebuildable area needs no backup. The identity bundle of a rebuildable machine is original.

Upkeep reads the last good copy and the last restore test of each area and opens a to-do when one is late. The person chooses targets, retention and intervals. The server's own database, Forge and large-file store follow [#587](https://github.com/lina-system/lina/issues/587).

## Corrections become checks

- When the person corrects an agent about a machine, for example "that program is required", the agent writes a roster edit with the reason in the same turn.
- When upkeep finds the same difference twice after it was converged or approved, or the person makes the same correction twice, upkeep opens a to-do to turn it into a probe, a kind item or a rendered place. More prose is not a fix.
- Start order is data. An item names the items it starts `after`, such as a streaming server after the display, or an accelerator's offer after its ready check.

## Proof

Each row of the build order lands with its own test, named in its issue. A row is done when its test passes on `dev`.

## Build order

| Name | Deliverable | Prerequisites |
| --- | --- | --- |
| Remove | One owner command and route remove a node or replace its token. [#1019](https://github.com/lina-system/lina/issues/1019) | none |
| Roster | One roster of the person's machines. Nodes are roster entries. [#1020](https://github.com/lina-system/lina/issues/1020) | none |
| Kinds | Built-in kind templates with `why`, `probe` and `after`, and the lint. [#1021](https://github.com/lina-system/lina/issues/1021) | Roster |
| Probe | A read-only upkeep pass that reports differences. [#1022](https://github.com/lina-system/lina/issues/1022) | Kinds |
| Converge | Safe differences converge. Others wait for one approval of the plan. [#1023](https://github.com/lina-system/lina/issues/1023) | Probe |
| Identity | Rendered places, and add, rename, reinstall and retire from one roster edit. [#1024](https://github.com/lina-system/lina/issues/1024) | Converge, Remove |
| Backups | Originals need an off-machine copy, history and a recent restore. [#1025](https://github.com/lina-system/lina/issues/1025) | Probe |
| Proofs | Capability levels that drop on change. [#1026](https://github.com/lina-system/lina/issues/1026) | Roster |
| Lessons | Corrections become roster edits. A repeated difference asks for a check. [#1027](https://github.com/lina-system/lina/issues/1027) | Converge |
