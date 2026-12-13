# The person's machines: roles, presets, baseline and upkeep

> Architecture: [Device and execution boundaries](../../ARCHITECTURE.md#device-and-execution-boundaries)

A person who runs LINA may own one laptop or a rack of machines. LINA gives every machine one or more of five **roles**. A role says what the machine is for. A **preset** says how much work the machine takes, and LINA computes it from the hardware it measures. A **baseline** says what must be installed, what must not be there, and how to check both. LINA keeps each machine at its baseline. The person does not check machines by hand, and no agent has to remember why a program is there.

Role is the kind of work. Preset is the size. The split follows how cluster schedulers separate them: Kubernetes node pools with taints and `system-reserved`, Nomad node classes, CI runner labels, and cloud instance families (general, compute, GPU, control plane).

This note describes the target. The [build order](#build-order) names the issue for each part.

## Invariant

- **Five roles, stacked by precedence.** Every machine holds one or more of the roles below. When one machine holds several, the higher role reserves its share first and the lower roles use what is left.
- **Presets are computed.** Slot counts and sizes come from measured hardware (CPUs, memory, GPU memory, disk) and measured work (peak memory and parallelism per kind of run). Nobody types a slot count.
- **One baseline per role, three outputs.** Each role's baseline is a declarative list of items. The install path and the conformance check list are rendered from it. The manual is generated from the same list.
- **Same lifecycle for every role.** Prepare, conform, join, drain and retire are one command each.
- **One roster.** One roster per installation records every machine: its roles, add-ons, identity, exceptions and data areas. No other place lists machines by hand. Every other place that needs a machine fact is rendered from the roster or checked against it.
- **Read, never remember.** An agent reads the roster and the machine at the start of every upkeep pass. When the person corrects an agent about a machine, the correction becomes a roster edit in the same turn.
- **Converge what is safe, ask once for the rest.** Upkeep fixes a difference that can be undone without asking. A difference whose fix cannot be undone (deleting data, a reboot, firmware, a disk wipe, an access or permission change, spending money) waits for one approval of the whole plan. Upkeep reports an item that the roster does not name and never removes it.
- **Proven, not claimed.** A capability counts as working only with an end-to-end check that passed after the last change to what it depends on.
- **Originals leave the machine.** Each data area marked original has a copy on another machine, a history of past points in time, and a restore test that passed within the interval the person set.

## Forcing failure

One installation cleaned up its machines by hand over one day ([#1018](https://github.com/lina-system/lina/issues/1018)). Every failure below happened because a fact lived in a person's head, in an agent's memory, or in one of several lists that disagreed.

| What happened | What was missing |
| --- | --- |
| Three test databases from finished work kept running on a build machine for weeks, outside any slot. | Nothing checked that state left outside a slot was gone when the run ended. |
| An agent called two programs removable that every agent on the machine needed. The person stopped it. | Why each program was needed lived only in memory. |
| A new machine was missing from one of several machine lists. Setup skipped its install step, and a status tool failed in every session. | Machines were listed in more than one file. |
| After a new network sign-in, a machine lost its network tag and access rules blocked it. The model gateway still allowed its old address. | Nothing linked an identity change to the places that depend on it. |
| Network boot install was recorded as working. It had never installed a machine. Only the boot menu had been checked. | A claim had no proof level. |
| An identity bundle for reinstall was assembled by hand. Its file modes broke remote login. | The bundle had no check before use. |
| An external GPU hung on attach, and a service opened screen capture before the display was on. | Start order lived in nobody's records. |
| A large data area had only a mirror on the same machine, with no history and no copy elsewhere. | No rule required an off-machine copy and history. |
| A node's token appeared in another session's tool output. No command removed the node, so its row was changed directly in the database. | `nodes::machine_remove` (`crates/lina-core/src/nodes.rs`) has no caller outside tests ([#1019](https://github.com/lina-system/lina/issues/1019)). |

## Roles

| Role | What it is for | What LINA runs there | Node mode | Must not be there |
| --- | --- | --- | --- | --- |
| **User computer** | The computer the person works on | The owner client, the helper, local model access. No worker runs: a daily device never runs `lina-node` ([ARCHITECTURE.md](../../ARCHITECTURE.md#device-and-execution-boundaries)). | Not a node | Services other machines depend on, `lina-node` |
| **Linux build server** | Development, builds and tests | LINA Worker runs: agents, builds, tests, each in a slot | Container slots | State outside slots: databases, services or files left by finished runs |
| **Mac build machine** | Work that needs Apple platforms: building, signing, simulators | LINA Worker runs on the host | Whole device | The same, and the person's personal accounts |
| **GPU server** | Accelerator work, and build work if it has room | GPU runs in GPU slots, plus Linux build runs | Container slots | The same as a Linux build server |
| **Main core** | The one machine that runs the LINA server, its database and the model gateway | The core and its services, then build runs from what the services leave | Container slots, services first | Development tools on the host outside slots |

Exactly one machine holds the main core role.

### Stacking roles on one machine

Precedence, highest first: **main core**, **user computer**, **GPU server**, **Linux build server** or **Mac build machine**. A machine computes its budget in that order.

1. Reserve the operating system and the node daemon.
2. Main core: reserve what the services use (see [The main core](#the-main-core)).
3. User computer: the person's use comes first. It combines only with the main core. There, the node colocated with the server takes build runs from the core's share, and they wait while the person is active.
4. GPU server: reserve each GPU slot's host share (see [GPU and build on one machine](#gpu-and-build-on-one-machine)).
5. Build roles: slots from what is left.

Where two roles' items conflict, the higher role wins. The user computer role does not combine with a build role or the GPU server role, because a daily device never runs `lina-node`.

A laptop that holds the main core and the user computer roles runs the core and serves its person. Its build runs come from the node colocated with the server, only from what the core leaves, and only while the person is away.

### Add-ons

An add-on adds items to one machine without being a role.

| Add-on | What it adds |
| --- | --- |
| Owner window | The person sometimes uses a build machine directly, for example for games. Starting the person's session drains GPU slots or the whole node, as the add-on says. |
| Attachable accelerator | A GPU or other device that moves between machines. It must pass a ready check on attach before its host offers it, and then the GPU proof in [nodes.md](nodes.md#gpu-tools-and-services). |
| Extra service | A long-running service the person runs on the machine for their own reasons, such as a bot for other people. It has a `why`, a resource reservation taken before slots, and a scoped key. |
| Unsteady, slow link | The existing node marks (`facts.steady`, `facts.fast_link` in [nodes.md](nodes.md#what-a-node-offers)). |

A storage appliance or a cloud bucket that LINA does not run on is a backup target, not a machine. A credential lent to someone else's device is a lent access record, not a machine.

## Presets

A preset is computed at join and again when the measured facts change. The owner confirms it, as [nodes.md](nodes.md#join-proposal-and-fixed-limits) describes.

### Inputs

- **Machine facts** measured by `lina-node`: logical CPUs `C`, memory `M`, each GPU's memory, free disk on the work volume `D`, link speed.
- **Run classes** measured by the core from finished runs: for each kind of run, the p95 of its peak anonymous memory (page cache excluded) and the median of its CPU seconds divided by its wall seconds (its parallelism `P`). Until a class has 20 runs, its work kit's declared `needs` stand in.

### Formula

```
R_cpu, R_mem   = host reserve (nodes.md: 2 CPUs, 4 GiB)
W_class        = ceil_to_0.5GiB(1.25 × p95 anon peak)
by_memory      = floor((M − R_mem − reserves of higher roles) / W_class)
C_left         = C − R_cpu − CPU reserves of higher roles
by_cpu         = C_left > 0 ? max(1, ceil(C_left / P_class)) : 0
by_disk        = floor(D / disk per run)
slots_class    = min(by_memory, by_cpu, by_disk)
```

`by_memory` is a hard limit: past it, runs are killed for memory. `by_cpu` is where throughput stops rising: past it, runs share CPUs and each one slows down. Slots of different classes share the same budget. The core places runs by the smallest fitting free share, as [nodes.md](nodes.md#how-the-core-places-a-run) describes.

### Measured example

One installation's runs, measured on build machines in the week before this note:

| Run class | Runs | Peak anon p50 / p95 / max | Parallelism p25 / p50 / p75 | `W_class` |
| --- | ---: | --- | --- | --- |
| Heavy (workspace build and tests) | 39 | 6.0 / 6.8 / 7.1 GiB | 3.7 / 5.6 / 7.6 | 8.5 GiB |
| Light (one crate, app checks) | 23 | 1.8 / 2.0 / 2.5 GiB | | 2.5 GiB |

For a 16-CPU, 30 GiB Linux build server, the heavy class gives `by_memory = floor(26.2 / 8.5) = 3` and `by_cpu = ceil(14 / 5.6) = 3`.

The formula was checked on such a machine (16 CPUs, 30.2 GiB, 2026-12-14) with one run class: change one file in the core crate, then rebuild and run all workspace tests (857). N runs started together, each in its own container with a 16 GiB limit and its own warm build folder. Measured alone, the class peaked at 3.0 GiB anonymous memory with a parallelism of 10.9, so the formula gives `W = 4 GiB`, `by_memory = floor(26.2 / 4) = 6`, `by_cpu = ceil(14 / 10.9) = 2`, and 2 slots.

| Runs together | Wall time of the round | Runs per hour | Lowest free memory | CPU pressure (PSI some, peak) | Test result |
| ---: | ---: | ---: | ---: | ---: | --- |
| 1 | 114 s | 31.6 | 26.4 GiB | 13% | all passed |
| 2 | 210 s | 34.3 | 24.9 GiB | 63% | all passed |
| 3 | 315 s | 34.3 | 22.1 GiB | 80% | all passed |
| 4 | 433 s | 33.3 | 19.8 GiB | 88% | 2 of 857 tests failed on timing |

Throughput stopped rising at 2, where the formula put it. Memory never bound: CPU did. Past the CPU limit each run only waited longer, and at 4 tests began to fail on timing. The heavy class was not part of this run.

### The main core

The core's services come first. The build budget is not a switch. It moves with the services' load.

- **Service reserve.** `R_svc` is 1.25 times the p99 of the services' memory over the last 7 days, read from their own control groups. The build budget is `M − R_mem − R_svc`.
- **Admission follows pressure.** The core admits a build run only while memory pressure (PSI `full avg10`) and CPU pressure (PSI `some avg10`) on the services stay under their thresholds and the core's own request latency stays under its target. When a signal crosses its threshold, the core admits nothing new. When it stays over a higher threshold, the core drains the newest build run back to the queue.
- **Whole cores for the services.** The services get whole physical cores of their own (both hardware threads of each), sized from their CPU use. Build runs are pinned to the other cores and sit in one parent control group with a memory limit equal to the build budget, so a build that grows is killed before a service is.

This was emulated on a 16-CPU build machine, never on a real core (2026-12-14). A stand-in service timed one fixed task (hashing 256 MiB in memory) every second while holding 6 GiB, and two build runs rebuilt and tested the core crate beside it.

| Setup | Task time p50 / p95 | Slower than alone |
| --- | --- | --- |
| Service alone | 146 / 147 ms | |
| Two builds, same CPU weight | 177 / 186 ms | 21% |
| Two builds, lowest CPU weight, joint memory limit 18.7 GiB | 182 / 191 ms | 25% |
| Service on 2 whole cores (4 threads), builds on the other 6 cores, alone | 148 / 149 ms | |
| The same, with two builds | 164 / 166 ms | 11% |

CPU weight alone did not protect the service. Whole cores halved the slowdown. The service was never killed for memory in any setup. The remaining 11% is likely what cores still share (cache and memory bandwidth), which only admission by pressure and latency can bound (inferred, not measured).

### GPU and build on one machine

- Each GPU slot reserves its host share (4 CPUs and 8 GiB, or the GPU's memory if larger) whether or not a GPU run is going. A GPU run never waits for CPU work.
- Build slots come from what remains after every GPU slot's share.
- Each pool keeps its own queue in arrival order, so a stream of GPU runs cannot hold back the oldest build run, and the reverse.

## Baseline per role

Each role's baseline is a declarative list. Each item has an `id`, a `why`, a state (`required`, `optional` or `forbidden`), a `check` that passes or fails, and an optional `after` for start order. The common items apply to every role.

| Role | Required | Forbidden |
| --- | --- | --- |
| Common | Supported OS, time sync, outbound reach to the core, `lina-node` polling, checked after join (not on a user computer, which is not a node), inbound ports closed unless declared, free disk above the floor | Secrets readable by runs (slots start with an empty home) |
| User computer | Owner client, helper with its OS permissions, local model access | Services other machines depend on |
| Linux build server | Container runtime, slot images built from the repository's slot definitions, a work volume separate from the OS disk for caches and build folders | Databases, services or files left by finished runs, outside slots; toolchains installed on the host for runs |
| Mac build machine | Pinned Xcode and command line tools, simulator runtimes, a signing identity usable without a dialog, no sleep while plugged in, a package list file applied | The person's personal accounts, state left by finished runs |
| GPU server | Linux build server items, a driver at the version the GPU kits were proven on, the container GPU runtime, GPU proof per kit | The same as a Linux build server |
| Main core | The core, its database, the model gateway, scheduled database and Forge backups with restore tests ([#587](https://github.com/lina-system/lina/issues/587)), the build parent group with its limits | Development tools on the host outside slots |

### Three outputs from one list

- **Install path.** For Linux, `lina-core machine prepare` renders an unattended install file (autoinstall or cloud-init user data) from the role's baseline: packages, user, disk layout with the work volume, and a first boot that runs `lina-node conform --before-join` (every check that needs no joined node), then `lina-node join` with a single-use code, then the full `lina-node conform`. For a Mac, it renders a package list file and a setup script that applies it.
- **Conformance check list.** Every `check` of the role, run by `lina-node conform`. It prints one line per item, pass or fail, and exits non-zero on any failure, in the manner of goss or InSpec. The upkeep pass runs the same list.
- **Manual.** The page for a role is generated from the list and the install path. Nobody edits it by hand.

## Fixed host, disposable work

This is the central rule of the build roles, and of the main core's build share. The host is fixed: only its baseline runs there. Work can grow to as many runs as the preset allows, but every run lives in a container, and when it ends nothing is left on the host except declared caches. On a Mac, where Apple platform tools need the host, the same level of isolation is a virtual machine or a user account per run whose processes all end with the run, with the confinement [nodes.md](nodes.md#current-worker-tools-confinement-leases-and-files) describes.

"No services" means exactly this: nothing a run starts may outlive it as a long-running process, an open port, a database or a schedule that something else comes to depend on. A test database that starts inside a run's container and ends with it is allowed.

- **Owner labels, written first.** Every object a run creates carries an owner label (run, goal, expiry): containers, volumes, networks, images it builds, and its temporary folder. The node writes the label to a local ledger before it creates the object, so an object created just before a crash is still known.
- **Reclaim after any end.** The node reclaims every labelled object whose run has ended, whose claim the core no longer holds, or whose expiry has passed. It sweeps at start, after every run, and on every poll, so a kill, a node daemon crash, a container runtime restart and a reboot all end the same way. This follows Kubernetes owner references and garbage collection, and ephemeral CI runners.
- **Declared caches with caps.** Build caches, package caches, model files and container images may outlive runs. The role baseline declares each one's path, size cap and eviction rule (oldest first by last use). Images the baseline pins are never evicted.
- **Allowlist drift.** Anything on the host that the baselines do not name and no live run owns is a violation: a service or timer, a listening port, a container, a volume, a cron entry, or a folder over the size floor in the home, the temporary areas or the work volume. A violating service, timer or container is stopped without asking. A violating file or folder is reported, and deleting it needs approval.

### What real build machines held

A read-only sweep of four build machines of one installation (2026-12-14) found, outside the declared base:

- services and timers added by hand that the baseline never listed: hardware tuning, a firewall helper, a thermal log, a cache-size timer;
- an owner-window add-on's desktop, streaming and game services, partly missing from that machine's exceptions;
- a declared build cache at 105 GiB, with nothing that would stop it growing;
- check and copy folders of 7 to 10 GiB on three machines, with nothing that names their owner;
- an anonymous volume and untagged images;
- on one machine, more than 20 home folders from older setups (tool homes, backups, migration copies), about 60 GiB.

A machine reinstalled after weeks of use had 288 GiB of such home folders moved aside. Every item found fell into one class: allowed (base, declared cache under its cap, tool state, live run), reclaim (owned by an ended run, untagged images), stop (unlisted service, timer or running container), or report (unowned folder, cache over its cap, unlisted image). The hand-made services also showed a gap in the baseline itself: stopping without asking is safe only after the baseline lists everything the machine is meant to run.

### What a run leaves behind today

The transition slot tool already runs each job in a labelled container with an empty home. On a 16-CPU build machine (2026-12-14), jobs that ended normally, failed, lost their client with `kill -9`, had their remote shell killed with `kill -9`, or saw the container runtime restart, left these differences on the host: the copy folder of a job that synced its sources (kept by design, with no owner file), the per-run home of the job whose shell was killed, and an exited container that only the next job on that machine removed. A sweep by owner, tried on the same machine with a transition tool, removed the killed shell's home, and a second sweep found nothing left of that run. Owner labels written first and a sweep on every poll close all three ([#1035](https://github.com/lina-system/lina/issues/1035), [#1036](https://github.com/lina-system/lina/issues/1036)).

LINA Worker runs have a larger gap. `lina-node` starts the coding tool on the host under the tool's own sandbox or Landlock, and a run that asked for a preview starts its own server on the host ([nodes.md](nodes.md#current-worker-tools-confinement-leases-and-files), [preview.md](preview.md)). That limits where a run writes, but nothing ends a process that leaves the run's process group. [#1039](https://github.com/lina-system/lina/issues/1039) moves worker runs into container slots.

## Lifecycle

| Step | Command | Done when |
| --- | --- | --- |
| Prepare | `lina-core machine prepare <name> --role <role>...` | The install file or package list exists, and the roster has the machine as `preparing`. |
| Conform | `lina-node conform --before-join` on the machine | Every check that needs no joined node passes. The full `lina-node conform` runs after Join. |
| Join | `lina-node join <url> <code>` | The node polls, the preset is computed, and the owner confirmed it. |
| Drain | `lina-core node drain <name>` | No run is placed there, and running work finished or moved. |
| Retire | `lina-core node remove <name>` | The node and its token are gone ([#1019](https://github.com/lina-system/lina/issues/1019)), the machine is out of every rendered place, and its data is kept as the backup rule says. |

Each command reads the state that exists and does only what is missing, so running it again changes nothing.

## The roster

The roster is one document in the person's storage. Each machine has a name, its roles, its add-ons, its identity (network name, address, tags, host key, gateway key name), its exceptions with reason and date, its data areas (`original` or `rebuildable`), and its capability proofs. The computed preset is shown beside it and is not edited.

### Rendered places

Each roster fact that another system needs has a renderer and a checker. The checker reports a place that names a machine, address or key that is not in the roster. LINA renders the places it owns: the node registry, the person's own hosts for [remote command rules](permissions.md#rules-for-a-terminal-command), and backup targets. The person can register other places with a renderer and a checker, such as a network access list, a gateway allowlist or a terminal's machine list.

## The upkeep pass

1. Read the roster and each machine's role baselines.
2. Run each machine's conformance list. A main core without build runs joins as a node that takes no runs. A user computer reports through its helper. A device that cannot run either is read by a declared read-only check from another machine.
3. Sort each failure into a class and act on it.

| Difference | Class | What happens |
| --- | --- | --- |
| A required item is missing or stopped | Converge | Install or start it, in `after` order. |
| A rendered place is out of date | Converge | Render it again. A change to access rules or an allowlist asks. |
| State left by a finished run, outside a slot | Converge | Stop it. Keep its files until the backup rule allows removal. |
| A forbidden item holds data | Ask | Delete only after approval. |
| An item that the roster does not name | Report | Ask the person once what it is. The answer becomes a roster edit. |
| An identity changed | Ask | One plan with every rendered change. |
| A reboot, firmware update, disk wipe or purchase | Ask | One plan. |
| A backup requirement is not met | To-do | The to-do says what is missing and when the last good copy was made. |

An ask is one card with the whole plan, on the [approval floor](permissions.md#rules-for-a-terminal-command). The approval applies that plan and nothing else.

## Changing a machine

- **Rename.** Change the name. The plan renames the machine in every rendered place at once. The checker then finds any place that still names the old one.
- **Reinstall.** Upkeep captures the identity bundle and checks its owners and modes before the wipe. The install path brings the machine back, `lina-node conform` passes, the bundle is restored and checked, and the machine rejoins under the same name.
- **Token exposed.** One owner command removes a node's token and opens a new join code for the same name. The old token fails on its next request, and the core recovers the node's active runs as `lost`.

## Proof of a capability

| Level | Meaning |
| --- | --- |
| `declared` | Someone said it works. |
| `partial` | A named step passed, such as reaching the boot menu. |
| `proven` | The end-to-end check passed on a date, such as a machine installed from the network with no hands up to a passing `lina-node conform`. |

Only `proven` shows as working. A change to anything the capability depends on drops it to `declared` until the check passes again.

## Backups

- An original area needs a copy on another machine. A mirror on the same machine or disk does not count.
- It keeps past points in time for the retention the person sets, and a restore test passes within the interval the person sets.
- A rebuildable area needs no backup. The identity bundle of a build machine is original.

## Corrections become checks

- When the person corrects an agent about a machine, the agent writes a roster edit with the reason in the same turn.
- When upkeep finds the same difference twice after it was converged or approved, or the person makes the same correction twice, upkeep opens a to-do to turn it into a baseline item or a check.

## Examples

| Setup | Machines |
| --- | --- |
| One laptop | Laptop: main core + user computer. The core's services reserve first, the person comes next, and the node colocated with the server takes build runs from what is left while the person is away. Originals need a copy elsewhere, for example an external disk recorded as a backup target. |
| A Mac and a Linux box | Mac: user computer. Linux box: main core + Linux build server. Build runs on the box take what the core leaves. Apple platform runs need a Mac build machine, which the daily Mac cannot be, so they wait for one to join. |
| A core-and-build server and a GPU server | Server: main core + Linux build server. GPU server: GPU server + Linux build server, with each GPU slot's host share reserved first. |

## Proof

Each row of the build order lands with its own test, named in its issue. A row is done when its test passes on `dev`.

## Build order

The measurements in this note came from the transition tools on real build machines on 2026-12-14. Each issue records which of its checks those runs covered.

| Name | Deliverable | Prerequisites |
| --- | --- | --- |
| Remove | One owner command and route remove a node or replace its token. [#1019](https://github.com/lina-system/lina/issues/1019) | none |
| Roster | One roster of machines with roles, add-ons, identity and data. [#1020](https://github.com/lina-system/lina/issues/1020) | none |
| Baseline | One declarative baseline per role, and the lint. [#1021](https://github.com/lina-system/lina/issues/1021) | Roster |
| Conformance | `lina-node conform` and the upkeep pass run the role's checks. [#1022](https://github.com/lina-system/lina/issues/1022) | Baseline |
| Converge | Safe differences converge. Others wait for one approval of the plan. [#1023](https://github.com/lina-system/lina/issues/1023) | Conformance |
| Identity | Rendered places, and rename and reinstall from one roster edit. [#1024](https://github.com/lina-system/lina/issues/1024) | Converge, Remove |
| Backups | Originals need an off-machine copy, history and a recent restore. [#1025](https://github.com/lina-system/lina/issues/1025) | Conformance |
| Proofs | Capability levels that drop on change. [#1026](https://github.com/lina-system/lina/issues/1026) | Roster |
| Lessons | Corrections become roster edits. A repeated difference asks for a check. [#1027](https://github.com/lina-system/lina/issues/1027) | Converge |
| Owner labels | Every object a run creates carries an owner label, written first. [#1035](https://github.com/lina-system/lina/issues/1035) | none |
| Reclaim | The node reclaims what an ended run left, however it ended. [#1036](https://github.com/lina-system/lina/issues/1036) | Owner labels |
| Caches | Declared caches with caps, oldest first. [#1037](https://github.com/lina-system/lina/issues/1037) | Baseline |
| Allowlist drift | Unlisted services stop, unlisted files are reported. [#1038](https://github.com/lina-system/lina/issues/1038) | Owner labels, Baseline |
| Contained runs | Worker runs and their preview servers live in container slots. [#1039](https://github.com/lina-system/lina/issues/1039) | Owner labels |
| Presets | Slots computed from measured hardware and runs. [#1040](https://github.com/lina-system/lina/issues/1040) | none |
| Stacking | Roles reserve in order; the core's build share follows pressure. [#1041](https://github.com/lina-system/lina/issues/1041) | Presets |
| Install path | Install file and role manual rendered from the baseline. [#1042](https://github.com/lina-system/lina/issues/1042) | Baseline, Conformance |
| Lifecycle | Prepare, conform, join, drain and retire, one command each. [#1043](https://github.com/lina-system/lina/issues/1043) | Remove, Roster |
