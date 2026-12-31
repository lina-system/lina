# The person's machines: roles, live capacity, baseline and upkeep

> Architecture: [Services](../ARCHITECTURE.md#services)

> **Changing.** [Decision 0038](../decisions/0038-multi-server-psyche-and-shared-backend.md) moves worker nodes to Psyche and lets any device the person names as a worker take work. The user computer rules below describe the current code and architecture until that part is connected.

A person who runs LINA may own one laptop or a rack of machines. LINA gives every machine one or more of five **roles**. A role says what the machine is for. **Live capacity** says how much more work the machine can take right now, and its node measures it on every poll. A **baseline** says what must be installed, what must not be there, and how to check both. LINA keeps each machine at its baseline. The person does not check machines by hand, and no agent has to remember why a program is there.

Role is the kind of work. Live capacity is how much of it fits now. The split follows how cluster schedulers separate them: Kubernetes node pools with taints and `system-reserved`, Nomad node classes, CI runner labels, and cloud instance families (general, compute, GPU, control plane). How much fits follows the Kubernetes and Borg pattern: each node reports what it can allocate, each run carries a reservation measured from earlier runs, and the core matches the two.

This note describes the target. The [build order](#build-order) names the issue for each part.

## Invariant

- **Five roles, stacked by precedence.** Every machine holds one or more of the roles below. When one machine holds several, the higher role reserves its share first and the lower roles use what is left.
- **Capacity is live and measured.** On every poll each node reports the memory, CPUs and GPUs it can give to new work and its pressure level. Each run's reservation comes from measured finished runs of its class. No machine is cut into fixed slots, and nobody types a slot count.
- **Eviction is not failure.** A run pushed off a machine by pressure or by a drain goes back to the queue and starts again elsewhere. It does not count as a failed run.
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
| A node's token appeared in another session's tool output. No command removed the node, so its row was changed directly in the database. | At the time, only tests called `nodes::machine_remove` ([#1019](https://github.com/lina-system/lina/issues/1019)). The [CLI](../../core/src/main.rs) now calls it in the [node registry](../../core/src/platform/nodes.rs) for `node remove` and `node renew`. |

## Roles

| Role | What it is for | What LINA runs there | Node mode | Must not be there |
| --- | --- | --- | --- | --- |
| **User computer** | The computer the person works on | Owner-initiated local work, client access, optional local inference and permission-scoped screen assistance through the helper. No worker capacity, even when idle: a daily device never runs `lina-node` ([ARCHITECTURE.md](../ARCHITECTURE.md#services)). | Not a node | Services other machines depend on, `lina-node` |
| **Linux build server** | Development, builds and tests | LINA Worker runs: agents, builds, tests, each in its own container slot | Container slots | State outside slots: databases, services or files left by finished runs |
| **Mac build machine** | Work that needs Apple platforms: building, signing, simulators | LINA Worker runs on the host | Whole device | The same, and the person's personal accounts |
| **GPU server** | Accelerator work, and build work if it has room | GPU runs, each holding one whole physical GPU, plus Linux build runs | Container slots | The same as a Linux build server |
| **Main core** | The one machine that runs the LINA server, its database and the model gateway | The core and its services, then build runs from what the services leave | Container slots, services first | Development tools on the host outside slots |

Exactly one machine holds the main core role.

### Stacking roles on one machine

Precedence, highest first: **main core**, **user computer**, **GPU server**, **Linux build server** or **Mac build machine**. A machine computes its build capacity in that order, on every poll.

1. Reserve the operating system and the node daemon.
2. Main core: reserve what the services use (see [The main core](#the-main-core)).
3. User computer: the person's use comes first. It combines only with the main core. There, the node colocated with the server takes build runs from the core's share, and only while the person is away.
4. GPU server: reserve each GPU's host share (see [GPUs](#gpus)).
5. Extra reserve: subtract the memory the person set aside for their own local work (`extra_reserve_mib`, default 0).
6. Build roles: live capacity from what is left.

Where two roles' items conflict, the higher role wins. A user computer cannot take a build or GPU server role. It runs no worker node and offers no worker capacity, even when idle. The one exception is the owner's sole computer when it also hosts the main core: its colocated node may use spare core capacity for builds, but only while the owner is away. The GPU server's baseline is Linux only, so the roster refuses it together with the Mac build machine.

A person who is recording is not away. They can record for minutes without touching the keyboard, so neither a quiet keyboard nor a charging battery shows that the person left. An active recording keeps new builds off the machine, and missing or unclear evidence counts as present. On macOS the node counts any audio input in use as a recording; the check on a real Mac is still open ([#2324](https://github.com/lina-system/lina/issues/2324)). The recording rule applies only to the sole computer that hosts the core. Any other user computer takes no queued work at any time.

A laptop that is the owner's sole computer and holds the main core and the user computer roles runs the core and serves its person. Its build runs come from the node colocated with the server, only from what the core leaves, and only while the person is away.

### Where a step runs

The boundary is who starts the work and who owns its stop, retry and cleanup, not how heavy the work is. Work that LINA takes on and must finish on its own goes to a node. An app or command that the owner opens is the owner's, even a long transcode or a local model. For each step (collect, transform or check, publish), the first matching row decides.

| Order | The step | Where it runs |
| ---: | --- | --- |
| 1 | Has an outside effect: a payment, a send, a publication or a production change | Draft anywhere. Execute only after confirmation on an authenticated owner device. Never retry automatically. |
| 2 | Needs the owner's apps, accounts or screen | The owner's computer directly, or the helper within its grant. The helper yields on owner input. It never runs arbitrary commands or hands over browser profiles. A run that was granted a site account goes to an approved host instead ([signed-in runs](browser.md#signed-in-runs-accounts-leases-and-runtime)). |
| 3 | Is short work the owner is doing now | The owner's computer |
| 4 | Reads large inputs | A node, when the inputs are in the canonical store. When they exist only on the owner's computer, the [interim rule](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/storage.md#until-originals-move) applies. |
| 5 | Is independent work that LINA owns end to end | A node of the matching kind, in a container or in the Mac isolation described [below](#fixed-host-disposable-work) |

When a step that goes to a node needs a GPU, and no owned card fits it or can finish it by its deadline, it may run on a rented GPU instead, only with the export, the spending and the teardown approved.

A shortage of nodes never changes the role of an owner's computer.

These checks accept the boundary. Each needs its own test where the behavior is built.

- With a full queue, an idle user computer that does not host the core takes nothing.
- Owner input during screen assistance stops the assistance.
- The [large input checks](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/storage.md#acceptance-checks) pass.

### Add-ons

An add-on adds items to one machine without being a role. The roster refuses one without a `reason` and the `date` it was added, as it does an exception. Every add-on brings an item that needs a joined node, so the roster refuses all four on a user computer that is not also the main core. Two extra services or two attachable accelerators on one machine need different names of 1 to 64 characters, with no space around them.

| Add-on | What it adds |
| --- | --- |
| Owner window | The person sometimes uses a build machine directly, for example for games. Starting the person's session drains the GPUs or the whole node, as the add-on says. |
| Attachable accelerator | A GPU or other device that moves between machines. It must pass a ready check on attach before its host offers it, and then the GPU proof in [nodes.md](nodes.md#gpu-tools-and-services). |
| Extra service | A long-running service the person runs on the machine for their own reasons, such as a bot for other people. It has a resource reservation taken before build capacity, and a scoped key. |
| Unsteady, slow link | The existing node marks (`facts.steady`, `facts.fast_link` in [nodes.md](nodes.md#what-a-node-offers)). |

A storage appliance or a cloud bucket that LINA does not run on is a backup target, not a machine. A credential lent to someone else's device is a lent access record, not a machine.

## Live capacity and placement

No machine is cut into fixed slots. Each run gets a container slot sized for that run, and a node takes as many runs as its live capacity allows. Nobody picks a slot count at join or later.

### What a node reports

A node polls the core every third of its lease. Each regular poll carries two separate objects.

| Object | What it holds | How often it changes | What the core does with it |
| --- | --- | --- | --- |
| `facts` | Static hardware and setup: OS, architecture, logical CPUs, total memory, each GPU's memory and vendor, granted permissions, node marks | On a hardware, OS or permission change | Stores it and emits a machine event only when it changes |
| `live` | What the node can give to new work right now, and its pressure | On almost every poll | Keeps it in memory for placement and the **Nodes** screen. The node's row gets a copy with its time with every contact the core stores and at most every five minutes in between, so `lastReport` in `GET /api/lina/nodes` survives a core restart. |

`facts.memory` is always the machine's physical memory. Reserves never lower it. They come off `live` only, so the **Nodes** screen shows both the hardware and what is free.

`live` has these fields.

| Field | Meaning |
| --- | --- |
| `avail_memory_mib` | The smaller of two bounds, never below 0. The budget bound is physical memory minus the host reserve, the reserves of higher roles, the extra reserve and the `W` of every build run on the node. The live bound is the memory the OS reports as available, minus the host reserve and `unrealized_memory_mib`. |
| `avail_cpus` | CPUs left for build runs, minus the parallelism `P` of every run already on the node. Never below 0. |
| `free_gpus` | Indexes of physical GPUs that no run holds. |
| `pressure` | `ok`, `backpressure` or `drain`. See [Pressure, eviction and requeue](#pressure-eviction-and-requeue). |
| `build_runs` | Number of build runs on the node now. |
| `unrealized_memory_mib` | Reservations of runs that started recently and have not yet grown to their measured size. Counting them stops two placements in a row from using the same free memory. |
| `disk_mib` | Free space above the work volume floor, bounded by the managed folder budget. Subtract reserved growth that has not yet appeared on disk. An unknown reading closes admission. |
| `idle_memory_mib` | The build budget before charging active runs. The queue only holds space for a run that could fit when idle. |
| `cap` | Optional owner limit on simultaneous runs. |

A node with `pressure` other than `ok`, or with the person active on a machine that is also their user computer, reports `avail_memory_mib = 0` and `avail_cpus = 0`. The core then places nothing new there.

A node from an earlier release sends only its integer `room`. The core places on it as before, one run per unit of `room`, until the node is upgraded.

### How big a run is

The core records what every finished run used: its class, peak anonymous memory (page cache excluded), CPU seconds and wall seconds. A class is the tool and the kind of command it ran. A wrapper (a shell, an encoded script) never names the class: the node records the command inside it.

```
W = ceil_to_0.5GiB(1.25 × p95 of peak anonymous memory)
P = median of (CPU seconds / wall seconds)
```

Until a class has 20 finished runs, its work kit's declared `needs` stand in. The run's container gets a hard memory limit of the larger of `2 × W` and 4 GiB, and a CPU weight from `P`. A run that outgrows its limit is the only one killed.

The class key matters more than the formula. In one installation, 18 of 27 recorded runs were filed under the name of the shell wrapper that started them. Every one of them reserved 9 GiB, including runs that peaked near 2 GiB. Recording the command inside the wrapper fixed it.

Measured classes in that installation, from build machines in the week before this note:

| Run class | Runs | Peak anon p50 / p95 / max | Parallelism p25 / p50 / p75 | `W` |
| --- | ---: | --- | --- | --- |
| Heavy (workspace build and tests) | 39 | 6.0 / 6.8 / 7.1 GiB | 3.7 / 5.6 / 7.6 | 8.5 GiB |
| Light (one crate, app checks) | 23 | 1.8 / 2.0 / 2.5 GiB | | 2.5 GiB |

On 2026-12-19, one installation ran an agent session in one container on a build node and ran builds and tests inside it. The session itself is light; the builds set the size. A session container therefore takes `W` from its peak anonymous memory plus shmem, builds inside it included. Until there are 20 session records, build measurements from the same nodes stand in.

| What | Value |
| --- | --- |
| Idle agent session (anonymous + shmem) | 218 MiB |
| Build runs on the same nodes, p95 of the last 1000 (anonymous) | 6,734 MiB → W 8.5 GiB, limit 17 GiB |

### When a run fits

A node can take a build run when all of these hold:

- the run's `needs` match the node's `facts` (OS, tools, permissions, marks);
- `avail_memory_mib ≥ W`;
- `avail_cpus > 0`;
- `pressure` is `ok`;
- free disk on the work volume is above the floor;
- the node is under the cap on concurrent runs that the owner approved, if the owner set one.

A GPU run instead needs a whole free GPU in `free_gpus` that meets its GPU memory. It draws on that GPU's host share, which is reserved for it and never counted in `avail_memory_mib` or `avail_cpus`, so an idle GPU always admits a GPU run. Only the part of `W` above the host share comes from build capacity.

Memory is a hard limit: past it, runs are killed. CPU is where throughput stops rising: past it, runs share CPUs and each one slows down. A node admits a run while any build CPU is still unreserved, so the last run may overshoot by part of its `P`.

The CPU rule was checked on a 16-CPU, 30 GiB Linux build machine (2026-12-14) with one class: change one file in the core crate, then rebuild and run all workspace tests (857). N runs started together, each in its own container with a 16 GiB limit and its own warm build folder. Alone, the class peaked at 3.0 GiB with a parallelism of 10.9. With 14 build CPUs, the rule admits a second run (10.9 of 14 CPUs reserved) and stops at the third.

| Runs together | Wall time of the round | Runs per hour | Lowest free memory | CPU pressure (PSI some, peak) | Test result |
| ---: | ---: | ---: | ---: | ---: | --- |
| 1 | 114 s | 31.6 | 26.4 GiB | 13% | all passed |
| 2 | 210 s | 34.3 | 24.9 GiB | 63% | all passed |
| 3 | 315 s | 34.3 | 22.1 GiB | 80% | all passed |
| 4 | 433 s | 33.3 | 19.8 GiB | 88% | 2 of 857 tests failed on timing |

Throughput stopped rising at 2, where the rule stops. Memory never bound: CPU did. A heavier class (anonymous p95 7 GiB, `P` 7.6, `W` 9 GiB) on the same machine also peaked at 2 runs together (227 runs per hour against 207 for one, 224 for three, 219 for four), with no failures and no out-of-memory kills.

On four build machines a transition placer used the same checks with a CPU pressure limit of 5 (PSI `some avg10`). With a limit of 50, one machine reached pressure 8.5 and answered five times slower. With a limit of 5, a burst of 12 heavy and 12 light runs finished with no failures, no out-of-memory kills and no swap.

### Where a run goes

Eligibility comes before node preference. A node is a candidate only when it satisfies the run's required tool, OS, `os_only`, GPU, memory, and permission requirements. Any node preference or pin (such as an intake slot preference or a limit-resume pin) holds a run only while the preferred node is active and eligible for that run; when the preferred node cannot run it, any eligible node claims it immediately without waiting for the pin hold to expire.

Among the nodes where the run fits, the core picks in this order.

1. **Warm work tree first.** A node that already holds this run's work tree, or the build cache for it, goes first. Reusing a warm build folder saves more time than any balance of CPU and memory.
2. **Bounded stickiness.** If the warm node is full for the moment, the run waits for it up to 20 seconds before it goes to a cold node.
3. **Spread with balance.** Among the rest, the core picks the node whose free memory and free CPUs stay most even after the run lands, and spreads runs across nodes instead of packing one. A node with a GPU is used for a non-GPU run only when no other node fits.

The queue has two tiers. **Ops** runs are work a person is waiting on: a conversation's tool run, an owner check. **Batch** runs are everything else. Ops runs are placed first. Inside a tier, the oldest run goes first. A large run that has waited long enough holds the next free share it fits, so a stream of small runs cannot pass it forever.

The core places one run per poll and records its reservation at once. The claim locks the queued row (`FOR UPDATE SKIP LOCKED`), so two nodes that poll together never take the same run. The node subtracts the new run as `unrealized_memory_mib` until the run reaches its measured size, so one node never takes the same free memory twice.

The core compares reports received within one poll interval. A matching repository and base in `live.warm`, a previous attempt on the same task or work on the same repository and base in the last 24 hours counts as warm. A build waiting 20 seconds holds its place within its tier. Until a class has enough measurements, a missing memory request defaults to 4096 MiB and parallelism defaults to four.

Each preparation reserves 16 GiB for workspace growth. The node rechecks the budget under the disk gate before writing. If space has disappeared, `disk_refused` returns that same claim to the queue only while it is current and unstarted. A missing reply leaves the reservation in force until lease recovery.

Evidence, from one installation (2026-12-14):

- A replay simulator fed the installation's real run records (27 runs on 5 build machines) and seven scenarios, 20 seeds each, comparing placement rules. Warm work tree first, then spread with balance, two tiers and early eviction, ranked first: total time 4.2% shorter, wait p95 14.2% shorter, ops wait p95 41% to 55% shorter than the earlier rule, with no failures. Packing instead of spreading ranked lower (total time 2.9% shorter, wait p95 7.2%). Twenty seconds of stickiness raised cache hits on reruns of the same work tree from 32% to 43.6% (the ceiling was 50%). Backfill and longest-first ordering both made wait p95 worse and were dropped.
- On four build machines, 12 real jobs ran twice on the same work tree (24 runs), wrapped in a shell as they are in practice, twice per rule. Wait p95 was 18.9 s and 18.6 s with one reservation for every wrapped job, 2.0 s and 3.0 s with measured classes, warm work tree first and balance, and 0.7 s and 0.9 s with stickiness, tiers and early eviction added. Rerun cache hits rose from 4 and 5 of 12 to 6 of 12. Failures, out-of-memory kills, swap and dropped connections were 0 in every round. Total time did not separate the rules in two rounds. It depended on whether the longest job landed on a machine that still held its build output.

### GPUs

- **One physical GPU per run.** A run that needs a GPU holds one whole card until its processes exit. Consumer cards offer no hardware partitioning. Sharing by time or by a multi-process service gives weak memory and fault isolation, and consumer AMD cards have no enforced memory partition on a standard kernel. A machine with cards from two vendors reports each card, and each card takes one run.
- **Host share first.** Each GPU reserves up to 4 CPUs even when idle. The host and GPU reserves together leave the last CPU for builds. Each discrete GPU also reserves 8 GiB of host memory or the GPU's memory, whichever is larger.
- **Separate order.** GPU runs and build runs each keep their own order, so a stream of GPU runs cannot hold back the oldest build run, and the reverse.
- **Any vendor.** The node reads NVIDIA, AMD and Apple GPUs. On Apple Silicon, GPU and host memory are one pool, and a GPU run is charged against the same `avail_memory_mib`.

### The main core

The core's services come first. The build capacity is not a switch. It moves with the services' load.

- **Service reserve.** `R_svc` is 1.25 times the p99 of the services' memory over the last 7 days, read from their own control groups. It comes off the budget bound of `avail_memory_mib`, not the live bound. The OS's available memory already excludes what the services use now, so subtracting `R_svc` there would count that memory twice.
- **Admission follows pressure.** The node reports `backpressure` while the core's request latency is over its target, available memory is under its floor, or pressure on the services is over its threshold. It reports `drain` when a signal stays over its higher threshold, and the newest batch run goes back to the queue.
- **Whole cores for the services.** The services get whole physical cores of their own (both hardware threads of each), sized from their CPU use. Build runs are pinned to the other cores and sit in one parent control group. Its memory limit is the build budget, which is physical memory minus the host reserve and the reserves of higher roles, before running builds are subtracted. A build that grows is killed before a service is. `avail_memory_mib` decides admission, and the parent limit only bounds all builds together.

This was emulated on a 16-CPU build machine, never on a real core (2026-12-14). A stand-in service timed one fixed task (hashing 256 MiB in memory) every second while holding 6 GiB, and two build runs rebuilt and tested the core crate beside it.

| Setup | Task time p50 / p95 | Slower than alone |
| --- | --- | --- |
| Service alone | 146 / 147 ms | |
| Two builds, same CPU weight | 177 / 186 ms | 21% |
| Two builds, lowest CPU weight, joint memory limit 18.7 GiB | 182 / 191 ms | 25% |
| Service on 2 whole cores (4 threads), builds on the other 6 cores, alone | 148 / 149 ms | |
| The same, with two builds | 164 / 166 ms | 11% |

CPU weight alone did not protect the service. Whole cores halved the slowdown. The service was never killed for memory in any setup. The remaining 11% is likely what cores still share (cache and memory bandwidth), which only admission by pressure and latency can bound (inferred, not measured).

Admission by pressure was emulated on the same kind of machine, with the same stand-in service on 2 whole cores and three build runs of 2 GiB each on the rest. A transition controller read the service latency (median of the last 5 tasks), the services' pressure and available memory every second. Two runs gave the same result:

- Alone, the task took 113 ms. With three builds it took 118 ms, and every build was admitted.
- CPU contention on the service's cores raised the task to 226 to 230 ms. Admission closed 3.2 to 3.4 seconds later, and the builds were gone 1 second after that.
- Under memory pressure, admission closed 18 to 19 seconds after the pressure began, when available memory fell to 2.6 to 4.0 GiB. The builds were gone within 1 second.
- Admission opened again after 30 seconds within the recovery limits. It closed once per pressure episode, and nothing swapped.
- While the task time doubled, the services' CPU pressure peaked at 6.2 and their memory pressure stayed at 0, under both thresholds. Latency and available memory caught the contention, and pressure alone would have missed it.
- An earlier version averaged the last 3 tasks. One slow task while three builds started closed admission, and every reopening closed it again. The median of the last 5 fixed it.

### Pressure, eviction and requeue

Pressure has three levels. The protocol carries only the level, never an OS-specific value.

| Level | Meaning | What happens |
| --- | --- | --- |
| `ok` | Every signal is inside its limits. | The node reports its live capacity. |
| `backpressure` | A signal crossed its admit limit. | The node reports no capacity. Running work continues. |
| `drain` | A signal stayed over its drain limit for its hold time. | The newest run of the lowest tier goes back to the queue. If the signal stays over, the next newest follows. |

Each OS computes the level from its own signals, and enforces it with its own means.

| | Signals | Enforcement |
| --- | --- | --- |
| Linux | Latency of the core's services (on the main core), available memory, CPU and memory pressure stall information (PSI) | All build runs under one cgroup v2 slice with a joint memory limit. Services on their own cpuset. Stopping the slice stops every running build. |
| macOS | The system's memory pressure level, and whether the person is active (input idle time, or any audio input in use) on a machine that is also their user computer | No new admission, then eviction of the newest run. |

The node recovers to `ok` only after every signal stays inside its recovery limit for 30 seconds. If a signal crosses again within the hold, the hold doubles, up to 240 seconds. On a single machine, a run that the node just evicted cannot land on the same node again until that node reports `ok`.

An evicted run is requeued, not failed. The core moves it from `running` back to `queued` with `requeue_reason` set to `pressure` or `drain`, and the goal shows the reason. A requeued run waits 5 seconds and skips the node it left. It moves at most twice automatically. After a second eviction it stays queued until a node has reported `ok` for its whole hold, and it never ends as failed because it was evicted. A worker engine run that comes back to a node it left [starts apart from the evicted claim's session](nodes.md#worker-engine-protocol). [Lifecycle](#lifecycle) drain uses the same path, with `requeue_reason = drain`. The requeue removes the evicted assignment's files that were not yet committed and clears its record of delivered rules. It keeps committed files and the last confirmed resume point.

This was emulated on a 16-CPU build machine, never on a real core (2026-12-14). Three build runs held the machine when a memory-pressure generator started.

| Step | Result |
| --- | --- |
| Drain decided | 17.5 s after the pressure began, at 3878 MiB available against a floor of 4096 MiB |
| Builds stopped | 0.1 s after the decision |
| Requeued | All three ended as moved, and 5 s later all three passed on another machine |
| Service task time | Median 113 ms (alone 113 ms), p95 142 ms, maximum 146 ms against a limit of 169 ms |
| Admission | Closed once for one pressure episode, then open for the 88 s that remained |
| Swap | 5 pages out, 10 s after the last build had stopped, while the generator pushed available memory to 3056 MiB. The builds did not cause it, but the run missed the zero-swap bar. |

## Baseline per role

Each role's baseline is a declarative list. Each item has an `id`, a `why`, a state (`required`, `optional` or `forbidden`), a `check` that passes or fails, and an optional `after` for start order. The common items apply to every role.

The lists ship as data in `core/src/platform/nodes/baseline/`: `common.json`, one file per role under `roles/` and one per [add-on](#add-ons) under `add_ons/`. `core/src/platform/nodes/baseline.rs` reads them and defines the kinds of check. Each check says whether it needs a joined node (`needs_join`). A forbidden item says whether it can hold data (`holds_data`), because removing data needs approval. An item may name the systems it applies to (`os`). On another system its check does not apply, and that is never shown as a pass. An `after` target for another system counts as in place. `scripts/ci/check_role_baselines.py` refuses an item without a reason or a check, an unknown `after` target and a circle in the start order. Only a role may include another role, and only one that includes none itself. No two add-ons share an item.

The core's service, container runtime and build parent group are checked on Linux only, and the helper on macOS only. A main core on macOS has no service check yet, because LINA ships no macOS service definition for the core.

`baseline::merged` makes the one list of a machine from its roles and add-ons, and names the role, the add-on or the common list each item comes from. When several lists hold the same `id`, the item of the highest role stays as a whole, by the [precedence of roles](#stacking-roles-on-one-machine), and any role's item replaces the common one. The items a GPU server takes from the Linux build server count as the GPU server's. Each add-on brings its own items, so two extra services are checked one by one. An exception in the roster keeps the item it names in the list and marks it excused, with the exception's reason and date. Items of an extra service or an attachable accelerator are named `<id>:<add-on name>`, such as `extra-service-key:bot`, so an exception never covers a second one. The roster refuses an exception that leaves the name out or gives one the machine does not have, and lists the valid ones. The start order in the merged list uses the same names.

| Role | Required | Forbidden |
| --- | --- | --- |
| Common | Supported OS, time sync, outbound reach to the core, `lina-node` polling, checked after join (not on a user computer, which is not a node), inbound ports closed unless declared (ports of programs shipped with the operating system do not count; on a user computer, ports of the person's own apps are listed by program and port without a verdict, a port LINA or an add-on opened undeclared still fails, and a process whose program cannot be named is reported as unknown), free disk above the floor | Secrets readable by runs (slots start with an empty home) |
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

This is the central rule of the build roles, and of the main core's build share. The host is fixed: only its baseline runs there. Work can grow to as many runs as live capacity allows, but every run lives in a container, and when it ends nothing is left on the host except declared caches. On a Mac, where Apple platform tools need the host, the same level of isolation is a virtual machine or a user account per run whose processes all end with the run, with the confinement [nodes.md](nodes.md#current-worker-tools-confinement-leases-and-files) describes.

"No services" means exactly this: nothing a run starts may outlive it as a long-running process, an open port, a database or a schedule that something else comes to depend on. A test database that starts inside a run's container and ends with it is allowed.

- **Owner labels, written first.** Every object a run creates carries an owner label (run, goal, expiry): containers, volumes, networks, images it builds, and its temporary folder. The node writes the label to a local ledger before it creates the object, so an object created just before a crash is still known. For a container, volume, network or image, the entry also names the container runtime (Docker or Podman) that creates it. The node also keeps the names of the runtimes its runs have used, in `container-runtimes` beside the ledger. The sweep of a node without container slots runs only those. It runs every installed runtime when an entry of one of these four kinds names none, or when either file cannot be read.
- **Reclaim after any end.** The node reclaims every labelled object it can reach through these records whose run has ended, whose claim the core no longer holds, or whose expiry has passed. It sweeps at start, after every run, and on every poll, so a kill, a node daemon crash, a container runtime restart and a reboot all end the same way. This follows Kubernetes owner references and garbage collection, and ephemeral CI runners. Each entry is checked and removed in the runtime it names. When that runtime is no longer installed or does not answer, the entry stays and keeps its capacity until the runtime can be asked again. An entry written before entries named a runtime is looked up in every installed runtime, by its labels when there are several, and the object is removed wherever it is found. If none holds it, the entry is cleared only when all of them answer. On Linux, before the sweep signals a leftover host process from the ledger, the node compares the recorded boot id, PID, start time and executable with the live process, and sends no signal when any of them differs or when one of the first three cannot be read. Those three name one process instance. The executable cannot be read of a process that is not dumpable, as the [engine](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md) is, and then does not count. A macOS account slot is cleaned by account instead: the node ends every process of the run's own account, then removes the account.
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
| Join | `lina-node join <url> <code>` | The node polls with its `facts` and `live` capacity, and the owner confirmed its mode and fixed limits (host reserve, extra reserve, an optional cap on concurrent runs, marks). No slot count or slot size is part of the confirmation. |
| Drain | `lina-core node drain <name>` | No run is placed there, and running work finished or went back to the queue through the same requeue as a pressure eviction. |
| Retire | `lina-core node remove <name>` | The node and its token are gone ([#1019](https://github.com/lina-system/lina/issues/1019)), the machine is out of every rendered place, and its data is kept as the backup rule says. |

Each command reads the state that exists and does only what is missing, so running it again changes nothing.

## The roster

The roster is one document in the person's storage. Each machine has a name, its roles, its add-ons with reason and date, its identity (network name, address, tags, host key, gateway key name), its exceptions with reason and date, its data areas (`original` or `rebuildable`), and its capability proofs. Its live capacity and pressure level are shown beside it and are not edited.

`public.machine_roster` keeps the document as revisions. Each records who made the edit, the reason, the time, the changes and the revision it was made on. An edit made on an older revision is refused. An undo adds a revision that brings back an earlier one, and never rewrites history. When nothing would change, it adds none. An invalid edit is refused with the path of each offending field, such as `machines[1].roles[0]`. At most one machine holds `main_core`. An upgraded installation has none until the person names it.

| Do | On the server | From an owner device |
| --- | --- | --- |
| See every machine with what it reports | `lina-core machine list` (without live capacity, which only the running server knows) | `GET /api/lina/machines` |
| Read the entries, or those of a revision | `lina-core machine show [<revision>]` | `GET /api/lina/machines/history/{rev}` |
| Replace the list | `lina-core machine edit <file> --base <revision> --reason <text>` | `PUT /api/lina/machines` |
| Review the edits | `lina-core machine history [<count>]` | `GET /api/lina/machines/history` |
| Undo | `lina-core machine undo --base <revision> --reason <text> [--restore <revision>]` | `POST /api/lina/machines/undo` |

The file of an edit is the JSON list under `machines` in the output of `machine show`.

**Entries of nodes.** An invite creates the entry of its name or reuses it, and the caller can give the roles. Without them `linux_build_server` is assumed, the entry says `roles_assumed`, and the owner's edit or the node's first report settles it. Joining, renaming, renewing and removing a node add their own revisions when they change its entry. An invited or joined node cannot lose its entry through an edit or an undo. An undo brings back the roles that entry had in the earlier revision, unless it was retired there: then the newest entry stays. An undo does not withdraw an invite; removing the node does. An undo past a rename gives the node its old name back, in the node registry too. It is refused when another entry has that name now. A new token does not end a drain. A user computer stays in use when its node is removed, because the person still works on it. The upgrade gave each existing node an entry from what it had reported.

**Who takes runs.** A machine with a build or GPU role takes runs and Forge checks. A machine that is only a user computer or only the main core reports and takes none, and neither does one that is draining or retired. On a computer that is both, only the node that finds the server beside it (`facts.beside_server`) takes runs, and its [pressure](#pressure-eviction-and-requeue) closes admission while the person is active. A run that needs `screen_recording` or `accessibility` never goes to a user computer. Its node's grants are not offered to runs, because only the helper controls that screen.

**Who reports.** A work machine reports through its node's polls. A user computer reports for itself through the helper, at start and every 10 minutes (`PUT /api/lina/machines/reports/{name}`). The report is `ok` while the helper holds the OS permissions its policy needs. The helper must run under the entry's name (`LINA_HELPER_MACHINE`), on an owner device whose name is the entry's name or network name.

For a device with neither a node nor the helper, the entry names in `read_by` the machine whose node checks it. The node asks for its list at start and every 10 minutes (`GET /api/lina/node/machine-reports`). It opens one TCP connection to port 22 of the entry's address, network name or name, sends nothing, and hands in the result (`PUT /api/lina/node/machine-reports/{name}`). A refused connection counts as an answer. The check says that the machine is reachable and nothing about its state.

Either report changes only the shown status. The server keeps the last one in memory until it restarts.

### Rendered places

Each roster fact that another system needs has a renderer and a checker. The checker reports a place that names a machine, address or key that is not in the roster. LINA renders the places it owns: the node registry, the person's own hosts for [remote command rules](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/permissions.md#rules-for-a-terminal-command), and backup targets. The person can register other places with a renderer and a checker, such as a network access list, a gateway allowlist or a terminal's machine list.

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

An ask is one card with the whole plan, on the [approval floor](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/permissions.md#rules-for-a-terminal-command). The approval applies that plan and nothing else.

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
| One laptop | Laptop: main core + user computer, on macOS or Linux. The core's services reserve first, the person comes next, and the node colocated with the server takes build runs from what is left while the person is away. When the person returns or the OS reports memory pressure, the node stops admitting and then requeues the newest build run. With no other node, the run waits until the laptop reports `ok` again. Originals need a copy elsewhere, for example an external disk recorded as a backup target. |
| A Mac and a Linux box | Mac: user computer. Linux box: main core + Linux build server. The services hold whole cores of their own, and build runs share the rest under one memory limit. Build capacity grows and shrinks with the services' load, so a quiet core runs more builds and a busy one runs fewer. Apple platform runs need a Mac build machine, which the daily Mac cannot be, so they wait for one to join. |
| A core-and-build server and a GPU server | Server: main core + Linux build server. GPU server: GPU server + Linux build server, with each GPU's host share reserved first. Build runs use both machines. A run evicted by pressure on the core lands on the GPU server on its next placement. |

None of the three needs a slot count, a size per machine or a manual confirmation of capacity. Each node measures itself, and the core matches runs to what the nodes report.

## Proof

Each row of the build order lands with its own test, named in its issue. A row is done when its test passes on `main`.

## Build order

The measurements in this note came from the transition tools on real build machines on 2026-12-14. Each issue records which of its checks those runs covered.

| Name | Deliverable | Prerequisites |
| --- | --- | --- |
| Remove | One owner command and route remove a node or replace its token. [#1019](https://github.com/lina-system/lina/issues/1019) | none |
| Roster | One roster of machines with roles, add-ons, identity and data. Done in [#1020](https://github.com/lina-system/lina/issues/1020). | none |
| Baseline | One declarative baseline per role, and the lint. Done in [#1021](https://github.com/lina-system/lina/issues/1021). | Roster |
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
| Live capacity | Nodes report `facts` and `live` capacity. Runs are sized from measured runs and placed warm work tree first, then by balance. [#1040](https://github.com/lina-system/lina/issues/1040) | none |
| Stacking | Higher roles and the extra reserve come off first. Pressure stops admission and requeues the newest batch run. [#1041](https://github.com/lina-system/lina/issues/1041) | Live capacity |
| Install path | Install file and role manual rendered from the baseline. [#1042](https://github.com/lina-system/lina/issues/1042) | Baseline, Conformance |
| Lifecycle | Prepare, conform, join, drain and retire, one command each. [#1043](https://github.com/lina-system/lina/issues/1043) | Remove, Roster |
