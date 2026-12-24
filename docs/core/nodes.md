# Nodes and worker runs (`lina-node`)

> Architecture: [Services](../ARCHITECTURE.md#services)

The core places work, [storage](storage.md) keeps the results, and **nodes** run the work. Each work machine runs one `lina-node` daemon. A **worker** lasts for one task run. A replacement machine joins with its own capacity. No default, brief, or placement rule names a host.

## Placement design (#127)

This section describes the target. For the current host tools and slot counts, see [Current implementation](#current-implementation).

### What a node offers

| Source | Report |
| --- | --- |
| `lina-node` measures at join and refreshes on polls | `os` (`linux` or `macos`), `arch`, logical `cpus`, `memory` in MiB, and each GPU's `index`, `memory` in MiB, and `vendor` (`nvidia`, `amd`, or `apple`). Linux in a virtual machine reports Linux. Windows is outside the supported set. |
| The person grants rights in the OS | `permissions` lists the grants the daemon actually holds. On a Mac, `screen_recording` and `accessibility` belong to `lina-node` on the work machine. On a [user computer](machines.md#the-roster) the core offers neither to runs. |
| The person sets marks at join | **Unsteady** sets `facts.steady` to false. **Slow link** sets `facts.fast_link` to false. Both facts default to true. |
| The node checks tools and capacity | `tools` lists tools that passed proof. `failing` lists failed proofs. A separate `live` object reports free memory, free CPUs, free GPUs and the pressure level on every poll ([Live capacity and placement](machines.md#live-capacity-and-placement)). |

The **Nodes** screen shows the last report, when it arrived, the hardware in `facts`, and the free capacity and pressure in `live`. A poll replaces the previous facts. A withdrawn grant or missing GPU immediately rules out new claims that need it. The node checks again before launch. An added GPU appears for review and takes no run until the owner selects it.

### What a task requires

The planning agent sets the task's `needs`. Each skill can supply `needs` in its front matter, and the tool declares the same fields. For example, a planner can request `{"needs":{"memory":12288,"fast_link":true}}` for a large build with large inputs.

For `memory` (RAM) and `gpu_memory` (one GPU), the core takes the highest minimum in MiB across all sources. It combines all named `permissions`, requires each of `steady` and `fast_link` requested by any source, and rejects conflicting `os` or `gpu_vendor` (`nvidia`, `amd`, or `apple`) values. A batch GPU tool always requires `steady`. Use `steady` for work that takes hours and `fast_link` for large transfers. These are hard requirements. A short task without them can start on an unsteady machine with a slow link without waiting for a better one.

If no joined node that takes new work offers both the proven tool and a matching allocation, the run stays queued. The [item read](../../contracts/openapi/goals.yaml) sets `no_node` and the goal shows `no machine can take this run`. Recheck on each change. Once a node qualifies, the message clears even if its matching slot is busy.

### Join proposal and fixed limits

`lina-node` measures the machine at join. On Linux the initial proposal is **Container slots**. Selecting native builds, screen use, or dedicated hardware as the intended workload changes the proposal to **Whole device**. A Mac always uses **Whole device**.

The proposal holds fixed limits only, never a slot count or a slot size.

| Limit | Default |
| --- | --- |
| Host reserve | 2 CPUs and 4 GiB |
| Extra reserve (`extra_reserve_mib`) | 0 |
| Cap on concurrent runs | None |
| GPUs offered | Every detected GPU. Each reserves up to 4 CPUs. A discrete GPU also reserves 8 GiB of host memory or the GPU's memory, whichever is larger. |

The host and GPU reserves together leave at least one CPU for runs that need no GPU whenever the node has a CPU. Running work can use that last CPU. On Apple Silicon, the integrated GPU remains available for GPU runs as device `0`. It shares host memory, so the node reserves no separate memory for it.

After the join code is accepted (#93), **Nodes** shows the measured totals, marks, proposed mode and limits. On Linux the owner can switch between **Container slots** and **Whole device**. Show editable marks, GPU selection and the limits in both modes, and the load and exclusivity rules for a whole device. Disable **Confirm** if the reserves leave no room for one run. Until the owner confirms on an authenticated owner device, the node accepts no runs. A changed limit applies from the next poll. Runs already going keep their slots.

### How the core places a run

The core filters by tool proof, needs and allowed mode. The work kit declares whether the task needs a native build, screen use or dedicated host access. Each requires a whole device. Portable work can use either mode. Third-party plugins require containers. Reject incompatible requirements before queueing. The node pulls the assignment on a poll.

- **Containers.** The core sizes each run from measured runs of its class and places it on a node whose live capacity covers it, warm work tree first, then by balance ([Live capacity and placement](machines.md#live-capacity-and-placement)). A batch run needs one whole free GPU meeting `gpu_memory`. Choose the smallest fitting free GPU. Each slot caps CPU time, RAM and device access. An out-of-memory kill ends only that run.
- **Whole device.** Take eligible runs in queue order. A screen, native build, batch GPU or other heavy run (above 2 CPUs or 4 GiB) waits for the machine to empty and runs alone. Once it reaches the front, no light run can pass it. For light work, charge 2 CPUs and 4 GiB per active run. For an exclusive run, check its full requirements against capacity after the reserve. Admit the next only if both the uncommitted budget and current free CPU and RAM still cover it after the reserve. On unified memory, charge GPU and host memory against the same pool.
- **Batch order.** In either mode, the oldest queued batch that fits a free GPU goes first. Hold that GPU for one run until its processes exit. A job too large for that GPU keeps its place for a larger one.

### Long runs and stops

Poll at least every third of the lease even when full. A live node with work checks pressure every second between polls and renews with each report. While the cleanup after a run takes long, the node keeps polling for the runs it holds, including the one that ended, until that run's report is delivered. These polls offer no room until the cleanup has ended. The [hold](storage.md#run-ownership-and-cleanup) depends on whether the node still polls.

- If the node stops polling, the core recovers the run once more than `--hold` seconds have passed since both the last poll and lease expiry. The default is 1,800 seconds, regardless of how long the run lasted.
- If the node keeps polling but omits a claim, another eligible node can take over after a wait measured from lease expiry. The wait is the longer of `--hold` and the time from claim to lease expiry, capped at 12 hours.

While disconnected, finish only the work already held and keep the result locally. Reconnect within the hold to renew the claim or submit the result. In either case, once the core reassigns the work, it marks the old run `lost` and invalidates its claim. It rejects late results and uploads with `409 stale_claim` and sends `stop` on the next poll that includes the old claim.

An explicit stop cancels the queued work or revokes the active claim immediately, without a retry. On the next successful poll the node stops the worker and its child processes, discards pending output and releases the allocation after exit. A disconnected node can keep computing until it hears the stop, but its result cannot count.

For a cancelled worker, `exit_confirmed` in the task's run record stays false until the assigned node reports that the worker and its process group have exited. Lease expiry, a missing claim and a poll from an older node leave it false. A queued run that never started has a null value.

The node advertises support by including `exited` on every regular poll, even when empty. For these assignments the core holds the occupied slots and GPU across disconnects. Older nodes continue to report their own free capacity.

The node stops renewing the claim while it keeps the allocation reserved. After exit it saves the run ID and claim digest in `worker-exits.json` and sends them in `exited` on the next regular poll. It retries across disconnects and restarts until a poll succeeds. The core matches the node, run and revoked claim digest before freeing capacity. Duplicate receipts leave the run cancelled and cannot release another assignment.

Under pressure, runs yield in this order (accepted design, [#2118](https://github.com/lina-system/lina/issues/2118)): a [standing duty](goals.md#standing-duties)'s routine work first, then a duty's repair already under way, then work the person started. A run that yields goes [back to the queue](machines.md#pressure-eviction-and-requeue) and does not count as failed.

### End report receipts

When the assignment advertises `supports_end_report`, the node retains the final serialized end report in an encrypted file before cleanup. It sends those exact bytes to `/end-report` under the claim. A 202 response means the core has committed the encrypted bytes and pending record together. The node then sends the same bytes to `/end`. A 422 or a lost acknowledgement keeps delivery pending. The node retries the same registration without rerunning the tool. Older cores keep the original end protocol.

The core identifies the registration by run, node, claim generation and digest. Delivery finishes only with a matching digest and final outcome. A 200 response returns the pending check with its original deadline. A 204 response confirms the outcome in `x-lina-end-outcome`, either `recorded` or `unknown`. A changed body conflicts. A stale claim cannot change the current run. Explicit cancellation still discards pending output.

Before registration, normal lease recovery applies. An expired lease alone does not lose a result: while the claim stands, the core still takes result files, pushes and the report of a clean end that is not a code run. Any other late report is refused with `409 stale_claim`. The node keeps a refused report and sends it again after its next poll has renewed the lease, until the core takes it or stops the run. Once registered, the core resumes the report instead of reassigning the work.

During background recovery, the core first opens the key and decrypts the stored report. If either step fails, the receipt stays `pending` for a later retry.

When the node resends the registered body or the core recovers it, the core tries to parse it as an end report. If parsing fails for the current claim, the core records `unknown` and retains the encrypted report and the reason separately from usable checkpoints. It blocks acceptance of that run and prevents a rejection follow-up. A matching node request receives `unknown` in `x-lina-end-outcome`.

If the core has already processed the report, the receipt stays `recorded`. Until a check starts, the node keeps the original report. After a restart it resends the report and runs the check only if the core still requests it. If the node restarts with a check marked as started but no saved result, it reports `unavailable` without repeating the command. The run remains `unverified` pending review. The core does not approve it automatically. Reviewers must still check the required proof and any unread answers.

No raw report is copied to activity, logs or the Forge. Protect the private end report key with the corresponding home directory during backup and restore.

### GPU tools and services

Batch generation and transcription are LINA Worker runs. `lina-node` starts `lina-agent-runtime` with the pinned worker bundle and work kit in the assigned slot or whole-device environment. The kit runs the tool. The core schedules the run and verifies the result. Both modes use the same node outbound gate (#619).

A version check and the general upkeep proof cannot establish GPU use. Before offering a kit on a GPU, run its short synthetic fixture with the pinned model in that execution environment. Require a successful exit, actual execution on the assigned GPU, peak device memory within the declared requirement, and an output file that passes the kit's content check. CPU fallback fails. Repeat after a device, driver, tool, kit or model change. Until it passes, withhold only that combination and show the failure under **Nodes**.

Always-on services such as speech recognition, speech synthesis and embeddings have addresses behind the model transport. Only that transport needs the service addresses. The installation chooses where the services run. They consume no batch slot.

### Addresses and files

Each machine uses its configured address for the core and each storage service it may access. Machines on the same network can use a nearby endpoint for the same store. Only the core accesses the database and writes to the Forge. For large files the core signs a temporary URL for the reachable endpoint. The node transfers bytes directly to or from the external store. With the built-in store, the core's signed storage endpoint streams the bytes (#126). The run API carries a hash pointer and never relays the payload. Only the core commits verified results.

### Build order

Each row names a small follow-up. Names in the last column refer to earlier rows. Issue numbers refer to existing work.

| Name | Deliverable | Prerequisites |
| --- | --- | --- |
| Proposal | Measure resources and propose a supported mode and fixed limits. | Depends on: #127 |
| Confirmation | Extend the join flow from #93 with owner review and save the approved allocation. | Depends on: Proposal |
| Availability | Report live capacity on every poll and show it on Nodes ([#1040](https://github.com/lina-system/lina/issues/1040)). | Depends on: Confirmation |
| Slots | Enforce container limits and release only the affected slot after overrun. | Depends on: Confirmation, #111 |
| Placement | Match measured run size to live capacity and distinguish a busy node from `no_node` ([#1040](https://github.com/lina-system/lina/issues/1040)). | Depends on: Availability, Slots |
| Queue | Admit light work by load and drain for exclusive whole-device runs. | Depends on: Availability, #111 |
| Proof | Run the kit fixture per GPU and report eligibility for that version. | Depends on: Slots, Queue, #163 |
| Batch | Dispatch GPU runs in queue order and hold each device until exit. | Depends on: Placement, Proof |
| Recovery | Exercise stop, reconnect and lost claims in both modes. | Depends on: Placement, Queue, #580, #126 |

## Current implementation

`lina-node` runs `lina-agent-runtime` on the host for new code, research, report and browser tasks. It contacts [`/api/lina/node`](../../contracts/openapi/platform-node.yaml) with its node token. The core stores only the SHA-256 hash of that token. The worker receives a separate credential valid for its current claim.

A joined node can save a completed [undo copy](permissions.md#decision-rows) with `PUT /api/lina/node/kept/{id}`. Send the node token and the lowercase SHA-256 of the body in `x-lina-sha256`. The server records the snapshot ID, digest and size in the decision journal. Keep the local copy until the server returns 204. Retry with identical bytes. The server rejects a replacement and refuses to reopen a pruned copy.

The body fits in 32 MiB including metadata. It starts with one compact JSON line containing the settled `handle`, the `snapshot` and the `after` states, followed by LF and each distinct file's bytes in ascending SHA-256 order. Include the objects for `.git`. Each object's length comes from the snapshot. The server verifies the hashes and stores the whole file under `kept/nodes/<node ID>/<snapshot ID>`. The [daily sweep](permissions.md#decision-rows) counts its full size against `LINA_KEEP_STORE_BYTES` alongside local copies, applies `LINA_KEEP_DAYS` from the first save and records each removal.

After losing its local store, the same authenticated node can call `GET /api/lina/node/kept` to find its unspent copies. The server returns up to 100 decisions, newest first. Pass the last decision number as `?before=<decision>` for older entries. Choose a decision, download `GET /api/lina/node/kept/{id}` using its snapshot ID and verify the bytes against the digest in that decision before rebuilding the local copy. A newly registered node cannot retrieve the old node's copies. Undo checks for later edits on the original work node. The server never runs the node's file paths. This transfer does not back up the server.

### SSH undo

For a plain SSH command, the joined node waits on `POST /api/lina/node/snapshots/next` with its node token (lina#720). The core sends literal paths for a simple `rm`, `cp`, `mv` or redirected `echo` or `printf`. The node resolves relative paths from its home directory and keeps the files under `kept` in its own node folder. It reports the snapshot ID before the command runs and fingerprints when the command ends. Only that node receives a request to undo the snapshot. This exchange carries neither file contents nor shell commands.

If the core missed the command-end fingerprints, undo requests them from the same node with `read_finish`. The node returns only the fingerprints it saved at command completion. If those are missing, undo stops without changing the files. If the node does not answer that request, undo returns `409`, leaves the files alone and can be tried again.

Before sending an undo request, the core marks the decision as pending so offline expiry cannot record a removal while the outcome is unknown. After restoring the files, the node keeps a receipt and reports its snapshot ID in `restored` on the next retention check. The core links the original decision to one `undone` row even if the reply or commit failed. A `fit` response lets the node discard the reported receipts. Replaying a receipt never touches the restored files.

If a removal depends on a copy with a pending undo, the core returns `recheck` with the pending attempt IDs. The node reads the store again and echoes those IDs in `rechecked`. This prevents an inventory sent before the undo from authorizing a removal afterward.

The node checks its SSH copies at startup, on reconnect, daily while idle and before accepting a new copy. It reports snapshot IDs, their ages in seconds, locally expired IDs, stored bytes and the storage limit to `POST /api/lina/node/snapshots/retention`. The core uses the reported age when a copy has no decision timestamp. The shorter retention period and smaller storage limit set on the core and node apply. The defaults are 30 days and 20 GiB per store. See [retention settings](permissions.md#decision-rows).

The core records each removal before the node deletes the copy. Expired copies go first. If the store is still over its limit, the node removes the oldest completed copy and measures again. Files shared with a remaining copy stay available. Undo stops at expiry even if cleanup is pending. While the node is offline, the core can record expiry but the files remain on the node. On reconnect the node can retrieve the same removal decision even if a previous reply was lost.

If a snapshot finishes after the core times out or the core cannot commit the initial decision, the command still needs approval. The node keeps the unregistered copy until its retention period expires. The core then records its removal under the node and snapshot IDs. Cleanup retries if the initial decision is still being written.

## Linux command checks and private loopback

Upgrade the core first so it accepts `offline_command` observations. On the work machine, stop
the node and unpack the verified Linux server archive into a directory only the administrator
can change. As administrator, run `./install-node.sh install` there to install or replace
`/usr/local/bin/lina-node`. Run the node as its ordinary user from that exact path. The server's
`install.sh` and user service do not install a node or change host policy.

When `kernel.apparmor_restrict_unprivileged_userns` is `1`, the node installer checks and
loads `/etc/apparmor.d/lina-node`. This [Ubuntu user namespace exception](https://ubuntu.com/blog/ubuntu-23-10-restricted-unprivileged-user-namespaces)
allows `userns` for the installed executable. It leaves the system restriction in place and
grants no host network capability. Copies in a home directory do not match. Reinstall after
changing the restriction. To remove the profile and executable, stop the node and run
`./install-node.sh uninstall` from the same release as administrator. The node folder is kept.
To move a node that runs from another path, follow
[Move a node onto the installed layout](../operations/install.md#move-a-node-onto-the-installed-layout).

Each command, including each `then` step, gets a fresh user and network namespace with only
loopback. Use TCP on `127.0.0.1` or `::1` and request port zero for a kernel-assigned listener.
Landlock ABI 4 or newer is required for this bind rule. The child maps only the node user's
IDs, drops capabilities before exec and cannot create another user namespace. File restrictions
stay in force. Host listeners, Unix service sockets and external networks remain unavailable.

A node that runs its checks on the host tries this setup when it starts and in each
[probe](#proving-a-node). If the setup fails, the node still starts and logs `result checks
cannot get their private network` with the reason. The probe fails with `check_network`. The proof of
each tool does not cover this setup, so the node still offers its tools and takes runs. A node with a
container image runs its checks in containers and skips this test.

If setup fails during a check, the command runs with socket creation denied. Its verdict retains
the exit or output check, says that the node could not create the private user and network
namespace, and names the failed step and errno. For `unshare` check container policy.
For `lo SIOCSIFFLAGS` check the running executable path and AppArmor audit log. If the node
cannot enforce the sandbox, it does not start the command. A later `did not start on the core`
in the same verdict is a separate failure of the check the core reruns on its own machine.

## macOS command checks and leased loopback ports

macOS has no private loopback, and `sandbox-exec` can filter a loopback address only by its port. For each command,
including each `then` step, the node leases 16 random TCP ports from 32768 to 49151 that nothing on the machine uses.
It holds them until the command ends, and the sandbox profile allows TCP on those ports only. Unix service sockets, UDP
and outside addresses stay unreachable. So do other host listeners, with two exceptions: a process of the node's own user,
or of root, that joins a leased port during the check, and a process the command leaves running after its end (see the
limits below). This is weaker than the private loopback of a Linux check. The owner accepted both exceptions on
2026-12-24.

A TCP socket that binds `127.0.0.1` or `::1` with port zero gets a free leased port. A library the node loads into the
command through `DYLD_INSERT_LIBRARIES` picks it. The library confines nothing: without it, the sandbox refuses the bind.
macOS removes that variable when it starts a system program, such as `/bin/sh`, `/usr/bin/env` or `/usr/bin/python3`,
and everything started from one lacks the library. Name the runtime itself (`node --test`, not `npm test` or a shell
script), or bind a port listed in `LINA_LOOPBACK_PORTS` with `SO_REUSEADDR` set. Every command gets that list. The node
does not load the library into a system program or a script whose first line names one, which includes `#!/usr/bin/env node`.

Limits:

- A listener on all addresses (`0.0.0.0` or `::`), a fixed port outside the lease, an IPv4 address written as IPv6
  (`::ffff:127.0.0.1`) and a 17th open listener on one address are refused. Listeners on `127.0.0.1` and `::1` can have
  the same port number.
- The port is the whole boundary. A process of the node's own user, or of root, can still join a leased port if it binds
  that exact number on one address with `SO_REUSEADDR` or `SO_REUSEPORT` during the check. macOS never assigns such a
  port by itself and refuses it to other users.
- The node ends the command's process group. A process that left the group keeps running with access to the 16 ports,
  which the node no longer holds. It can reach any listener that takes one of them later, of any user or of a later check.
- Host processes can connect to the check's listeners while they are open.
- A connection to a leased port without a listener gets no answer and times out, where Linux refuses it at once.
- A script without a `#!` line gets the library, although `/bin/sh` runs it. Give it that line.
- With System Integrity Protection off, macOS may leave the variable in place. A system program that the command starts
  itself then inherits the library and can abort.

## Joining and polling

1. Create a 10-minute single-use invite code, in either of two ways. Both mint the code and open the invite through the same function, and both keep the node under an agent.
   - The nodes screen's join button calls `POST /api/lina/nodes/invites` with `{"name": "<name>"}` and shows `lina-node join <app origin> <code>` for the person to run on the work machine. Only the owner's device may call it (`403 not_owner_device` otherwise). The node is kept by [the agent that keeps the person's to-dos](world.md#the-persons-assignments), whoever leads, so the call answers `409 no_keeper` when none is set. The answer is `{name, code, expires_in}`.
   - On `lina-server`, run:
     ```sh
     lina-core node invite <name> --keeper <agent> --core <url>
     ```
   Asking again for a name that never joined replaces its unused code, so a code that ran out leaves nothing to clean up. A name in use by a joined node is refused (`409 node_exists` from the route, an error from the command). The node shows in `GET /nodes` with `joined: false` from the moment the invite opens.
2. On the work machine, join and start the daemon:
   ```sh
   lina-node join <url> <code> [--cap <n>] [--gpu <indexes>|none] [--unsteady] [--slow-link] [--unconfined] [--os-only] [--folder <path>] [--agent <name>]...
   lina-node run [<folder>] [--os-only]
   ```
   `join` writes `state.json` (`0600`) under `~/.lina-node` (an older `~/.lina-runner` folder is moved to `~/.lina-node` on first start). Edit `state.json` and restart to adjust flags without re-joining. `lina-node run` polls every third of the lease (5m timeout on poll, 30s on other requests). `join` creates a private temporary file before it redeems the code, then replaces `state.json` atomically, so a failed save leaves the earlier file intact. The code is already spent by then, so ask the owner to renew the node.

A node polls when it starts, again as soon as a proof changes the tools it offers, and otherwise every third of the lease while idle. With work on a live node the interval is capped at one second.

### Versions a core works with

A node sends its version as `build` when it joins and on every regular poll. One rule (`core/src/platform/nodes/window.rs`) decides for joining, polling and handing out work, Forge checks included ([the upgrade promise](../development/versioning.md#the-upgrade-promise)). It counts releases by the notes in `docs/releases` that the core was built with.

| Release of the node | Joins and polls | New runs and Forge checks |
| --- | --- | --- |
| The core's own | Yes | Yes |
| The one before the core's | Yes | None until the node is upgraded |
| Older, or ahead of the core | Refused with `426 node_version` | None |

A node of the previous release finishes the runs and the check it has, and the core accepts its reports. It takes over no silent run. The owner's tool probe and sign-in still work on it.

A started run resumes only on a node of the version it started on, not necessarily the same node. So a run that waits for a usage limit can still continue on a node of the previous release, but no longer once every node of that version is upgraded. The run then stays queued, without a reason shown, until a node of its version returns or a person stops it. A node two or more releases behind can no longer resume such a run either.

A new run that only such nodes fit shows `no_node`. A run with an approved write waits for the one node the approval names, so it starts after that node's upgrade.

A refused node that is two or more releases behind is told to upgrade the node, a node ahead of the core to upgrade the core.

- **At the node.** `lina-node join` ends with the reason, and its code stays unused for a retry within its ten minutes. `lina-node run` prints the reason and asks again every five seconds, so it works again once the core is upgraded. Releases up to `0.1.0-alpha.2` print only `the core answered 426 Upgrade Required`. They join without sending a version, so their first poll decides.
- **At the core.** The node's row in `GET /nodes` carries the reason as `refused`, and the core logs it once each time it changes. A node of the previous release has a reason there too, although its polls are answered as usual, so `lina-node` prints nothing about it.
- **After a core restart.** The core knows a node's version again from its first poll. Until then it gives the node no Forge check.
- **Runs it holds.** A node that falls out of the window while it works keeps its claims until those runs end. It gets no new work and no new Forge check, and the refusal follows on its first poll without a claim.

### Early polls

That schedule is the fallback. The node also polls when a run finishes and keeps polling while it receives work and has room.

With room left, a node sets `accepts_wait` on its regular poll. An empty reply can include a `queue_epoch` for that node and poll. The node posts it once to `/api/lina/node/wait` alongside its renewal timer. The core checks the queue on subscription, on committed arrivals and requeues, and when a placement delay expires. A matching epoch invites an early regular poll with fresh capacity. Only that poll can claim work. A later regular poll invalidates the previous epoch.

An absent epoch, a disconnected wait, a stale reply or an older peer leaves the timer in place (30 seconds with the default 90-second lease). A failed regular poll still backs off for five seconds. Waiting never renews a lease.

### Capacity reports

New joins use [live placement](machines.md#live-capacity-and-placement). `--cap` optionally bounds simultaneous runs. `--host-memory` (2048 MiB), `--host-cpus` (2), `--role-memory` and `--extra-reserve` (both 0 MiB) set the reserves. `--disk-floor` leaves 20480 MiB free on the work volume by default. Existing state files without `capacity` and explicit `--room` joins retain the previous placement and slot limits.

On Linux with systemd and cgroup v2, the node installer creates `linabuild.slice` for CPU builds. The Docker group can size its joint memory limit and CPU set. On a standard local server installation the node reads `lina-server.service` and the database container, reserves 125% of the seven-day p99 of their combined minute peaks and assigns them whole cores. A local graphical session also reserves 2 GiB. Builds wait while the desktop is active. On a Mac with a local server folder, recent input has the same priority, and so does a recording without input: while any audio input is in use, builds wait and running ones go back to the queue. The node reads only whether an audio input device is in use. It opens no audio stream, should need no microphone permission, which no Mac has confirmed yet, and reads no sound, window title or process name. macOS reports use for a whole device, so playing sound through a headset that also has a microphone can hold builds too. A recording that uses no audio input, such as a silent screen recording, does not count.

A missing memory, pressure, input or audio reading closes admission but keeps leases alive. Under sustained pressure the node stops one run per poll, starting with the newest batch run. The goal shows the reason while that run waits at least five seconds. A second displacement requires a continuous healthy reporting interval. See [pressure and recovery](machines.md#pressure-eviction-and-requeue).

Every `POST /api/lina/node/poll` reports:
- `live` on a capacity-based node. The core keeps this report in memory. A missing memory reading, an unavailable disk gate or a failed space check closes admission, including GPUs, while leases continue to renew. The next healthy report reopens admission.
- `facts`: `os`, `arch`, `cpus`, `memory` (MiB), `slots`, `steady`, `fast_link`, `permissions` (`screen_recording`, `accessibility` probed on macOS), `gpus` (Linux NVIDIA via `nvidia-smi` and AMD ROCm via `amd-smi`, `rocm-smi`, or `/sys/class/drm`, or Apple silicon index 0; each entry reports `index`, `memory`, and `vendor`), `gpu_slots`, `unconfined`, `user_setup`, `hostname` (the name the machine gives itself), and optional `os_only` (default `false`; set to `true` by `lina-node join --os-only`, `state.json`, or `lina-node run --os-only`). Changes update `public.nodes.facts` and emit a `machine` event.
- `free_gpus`: node-wide GPU indexes with no active batch run or lingering process group. On mixed-vendor Linux hosts, each probed GPU gets a unique node-wide `index` while retaining its vendor-local device index so claimed runs inject `CUDA_DEVICE_ORDER=PCI_BUS_ID` and `CUDA_VISIBLE_DEVICES` for NVIDIA GPUs and `ROCR_VISIBLE_DEVICES=<device_index>` with `HIP_VISIBLE_DEVICES=0` (relative to the single ROCR-filtered device) for AMD GPUs.
- `failing`: installed tools failing self-proof (`kind`, `exit_code`, `tail`, `since`). Missing binaries or exit `126`/`127` are omitted from both `tools` and `failing`.

The poll reply carries `protected`: every runtime that an unfinished run still needs, or `unknown` when the core cannot name them all. `unknown` permits no version to be removed.

## Runner sign-in

An owner can [request a sign-in](../../contracts/openapi/platform.yaml) for a tool the node reported. A 202 response means the request is pending. On its next [poll](../../contracts/openapi/platform-node.yaml) a node that sets `accepts_sign_in` receives an ID and tool name. The core records delivery before replying. Only that node can finish the request, once, at `POST /api/lina/node/sign-ins/{ask}/end`.

A whole-device node runs `codex login` or `claude auth login` with the executable it found at startup. Complete the browser prompt on that machine. Unsupported tools, container slots and separate macOS account slots fail without launching a login. The [web callback form](mcp.md#remote-sign-in) handles MCP connections only.

The login command has nine minutes to finish. An interrupt or exit 130 means cancelled. After exit zero the node allows ten seconds for [Codex login status](https://developers.openai.com/codex/cli/reference/#codex-login) or [Claude auth status](https://code.claude.com/docs/en/cli-reference) in the same environment. For browser sign-in the node sends only an outcome. A successful status check confirms a session on that node. It cannot identify a newly created session or grant permission to use a tool. Settings distinguish a signed-out session, unavailable evidence and a failed check. Older nodes that report only `signed_in` and historical results without a check appear as unverified.

### Codex on a machine without a browser

In Settings, choose the whole-device node and select **Sign in with a device code** for Codex. Keep this screen open. Only enter a code you requested yourself, at the OpenAI address shown on that screen. Never share the code. The usual sign-in button still opens a browser on the node.

The account or workspace must allow [device authentication](https://developers.openai.com/codex/auth/). The node must advertise `accepts_device_sign_in` and its Codex app server must support `account/login/start` with `chatgptDeviceCode`. Older nodes and unsupported tools fail without starting a browser. The node checks the verification address, matches the completion to the login ID and runs `codex login status` before reporting success.

The core keeps the code in memory for the initiating owner device only. It never adds it to the device list, chat or logs. The app reads it without caching while the initiating screen is open. Cancel and retry if you leave that screen or the core restarts. The ten-minute limit starts when the owner requests device sign-in.

### Retry or cancel a sign-in

If the executable disappears and the last sign-in failed, Settings keeps the failure on that node with `missing: true`. The row cannot receive work or start another login. When the node reports the tool again, the owner can retry. The new pending request takes precedence over the previous result.

The core expires requests after ten minutes waiting for delivery or ten minutes waiting for a result, even if the node disconnects. To cancel, use the tool's `signInRequest` from `GET /api/lina/nodes` at `POST /api/lina/nodes/{name}/sign-in/{ask}/cancel`. The core closes the request immediately. Updated nodes stop cancelled or expired commands when they next receive `active_sign_ins`. An offline or older node may still finish the command. Cancellation does not sign out a session. Late results return 409. Start a new request to retry.

## Changing a node's name, keeper, or OS-only policy

Run `lina-core node set <name> [--name <new-name>] [--keeper <agent>] [--os-only true|false]` on the server. From the owner's device, send `PATCH /api/lina/nodes/{name}` with any non-empty subset of `{"name":"desk","keeper":"alpha","os_only":true}`. Both interfaces return the final `name`, `keeper`, and `os_only` (default `false`). In the app, the node's page (`#/settings/device/<name>`, opened from the nodes screen) edits name and keeper and moves to the new name's address. The node keeps its ID, token and running work. Past runs refer to that same ID and show the new name.

When `os_only` is `true` on `public.nodes` or `facts.os_only` is `true` from `lina-node --os-only`, the node accepts only tasks whose joined `needs.os` explicitly matches the node's OS. Generic tasks without `needs.os` skip the node and never fall back to it; if no unrestricted node can take them, they stay queued and report `no_node`. Node heartbeats update `facts` without overwriting the server-side `public.nodes.os_only` column, so a server-side `os_only: true` stays active across reconnects until cleared via `node set` or `PATCH /api/lina/nodes/{name}`. `GET /api/lina/nodes` exposes the effective policy as `osOnly`.

The core trims the new name and accepts 1 to 64 characters. The keeper must be an existing agent. The route returns `400 invalid_keeper` for an unknown agent, `403 not_owner_device` for other devices, `404 node_not_found` for an unknown or removed node and `409 node_exists` for a name another active node or machine of the [roster](machines.md#the-roster) uses. A pending invite also reserves its name. The machine's roster entry takes the new name in the same transaction.

## Removing a node or replacing its token

Run `lina-core node remove <name>` on the server or send `POST /api/lina/nodes/{name}/remove` with `{}` from the owner's device. This clears the token and any unused join code. The node leaves `GET /nodes`. Its name stays on past runs, and its [roster](machines.md#the-roster) entry stays as `retired`, or unchanged on a user computer. Both the command and the route return JSON with `action` set to `removed` and `recovered_runs` set to the number of active runs the core marked as lost.

After removal, invite the same name again with `lina-core node invite <name> --keeper <agent> --core <url> [--role <role>]...` or `POST /api/lina/nodes/invites` with `name` and optional `roles`. The new node gets a fresh `node_id` and reuses the roster entry of its name. Past runs and write grants stay with the removed node and its original name. The migration strips temporary `~removed-` suffixes from removed names with a nonempty prefix.

To replace an exposed token, run `lina-core node renew <name>` or send `{"renew":true}` to the same route. The response has `action` set to `renewed`, `recovered_runs`, and an `invite` with `name`, `code`, and `expires_in` in seconds. The code works once for ten minutes. Run `lina-node join <url> <code>` on the work machine. Until then, `GET /nodes` shows `joined: false`. Rejoining sets `joined: true` on the same node and keeps its keeper, last poll time and run history.

After renewal, `seenAt` can still show an earlier poll. The join sheet waits for `reported: true` before showing the machine's measurements. Only a report with the new token establishes contact for the new registration. After a core restart, a poll stored before the restart counts only if it is no older than the `--hold` period before the start; otherwise `seenAt` is empty until the node polls again. The core stores the time only of a poll without `live`, so for a node that reports live capacity `seenAt` normally stays empty until that next poll.

Both actions reject the old token on its next request with `401`. The core cancels each running claim with cause `lost` and queues one replacement under the same rules as for a silent node, without waiting for the lease to expire. It records a `node_revoked` decision for each replacement and publishes the `goals` change event of kind `machine`. The route returns `403 not_owner_device` for other devices and `404 node_not_found` for an unknown or removed node.

In the app, the node's page offers both actions. Each asks for the node's name before it sends. A renewal shows the new join command in the join sheet.

## Proving a node

A probe shows that one joined node can take work, use its working folder and report back, without a goal, a conversation or a model ([Proof of a capability](machines.md#proof-of-a-capability)). Run `lina-core node probe <name>` on the server or send `POST /api/lina/nodes/{name}/probe` from the owner's device.

1. The core opens one probe for the node and pins the tools the node last reported as working. Asking again while a probe is open waits for the same probe.
2. On its next poll the node receives `probe` with the probe ID and the pinned tools. The core gives each probe once and to that node only. The probe takes no slot and does not touch runs.
3. The node checks the version of each pinned tool. Then it writes a file under `probes/<probe>/` in its folder, reads the file back and removes the folder. A Linux node that checks results on the host then tries their [private network](#linux-command-checks-and-private-loopback). It reports `passed`, a `reason` code when the probe failed and `elapsed_ms` to `POST /api/lina/node/probes/{probe}/end`.
4. A pass sets the node's `provenAt` in `GET /nodes`. A failed or timed-out probe sets `provenAt` to null. Neither changes the node's runs or token.

The command waits 90 seconds and the route waits one lease. Both return JSON with `result` set to `passed` (with `elapsed_ms` and `proven_at` in Unix seconds), `failed` (with `reason` and `elapsed_ms`) or `timed_out`. The command exits with an error unless the probe passed. A report after the deadline gets `409 stale_probe` and does not count. A probe nobody waits for still ends at its deadline: from then on `GET /nodes` shows `provenAt` as null, and the node's next poll records the probe as timed out.

| Reason | Meaning |
| --- | --- |
| `missing:<tool>` | The node does not have a pinned tool configured. |
| `version:<tool>` | The tool's version command failed. |
| `scratch_write`, `scratch_read`, `scratch_cleanup` | The node could not write the file, read the same bytes back, or remove the folder. |
| `check_network` | The node cannot give result checks their private user and network namespace, so they run with sockets denied. The node's log names the failed step. See [Linux command checks](#linux-command-checks-and-private-loopback). |
| `timeout` | The node's checks did not finish within 30 seconds. |

The route returns `403 not_owner_device` for other devices, `404 node_not_found` for an unknown or removed node and `409 node_not_joined` for a node that has not joined.

## Sending run activity

The [node API](../../contracts/openapi/platform-node.yaml) accepts `POST /api/lina/node/runs/{run}/activity` with the node token, the run's `claim` and an array of `lines`. Start at `activity_after + 1` in the poll response. A new run starts at 1. On resume, start each model's count at its last `activity_usage` total. Count each token once, including any cached tokens already in the input total. Keep the same sequence numbers when resending a batch. The core accepts a repeated prefix and appends the rest in order.

| Response | Node action |
| --- | --- |
| 204 | Remove the sent rows from the queue. |
| 400 `invalid_activity` | Check the row shape and the sequence numbers. The batch added no rows. |
| 409 `stale_claim` | Stop sending rows for this claim. |

With `supports_command_until: true`, the node waits for the engine to observe a running external process before it sends a foreground `bash` start. Short commands and shell builtins may finish without an observed start. Only a call that declared `timeout: 0` carries `command_until`, the earlier of the effective shell deadline and the run deadline. A retry of the same batch keeps its original deadline. A missing or false capability keeps the previous step format and timing.

Mask sensitive values before sending rows. Omit raw frames. Send `null` for the pull request in an `end` row. The core discards any address the sender supplies and looks up its own record. The [app reads the stored activity](goals.md#run-activity) with its own token.

## A tool that breaks after an update

A tool that fails its proof (after a vendor update or any other change) moves from `tools` to `failing` on the poll that reports it. The node takes no new run on that tool, and the tool stays out of `tools` until a later proof passes. Runs already going on the tool end as they would, and runs that need other tools go on. The failure shows in `GET /nodes` under the node's `runners` (`state: failing`, with `kind`, `exitCode`, `tail` and `since`), which is what the nodes screen shows. It opens no to-do and no card, and the core asks the person nothing; the only word to the person is one line in the notices when a tool that worked stops working. The core does not roll the tool back: the vendor's updater owns the version.

A tool row with a `pin` (`core/src/goals/node_tools.rs`, lina#1823) is the exception: the line its `--version` prints must equal the pin. The node never runs its vendor's updater, and at any other version the tool goes to `failing` with kind `version` and the tail `installed <version>, pinned <pin>`, until the installed version matches the pin again.

Every run on a tool other than the engine records the version it started on (lina#1827): when the node starts the run it runs the tool's `--version` once more and sends that line with the run's other versions, and the core keeps it as `tool_version` in the run's `started_runtime`, which the goals API shows on the run. A run whose node sent none, such as one started before this or on an image's own copy of the tool in a container slot, has no `tool_version`: its tool version is unknown, never the one the node offers now. The core sets `started_runtime` once, on the first accepted start, and keeps `start_accepted` separately for the current claim. If a later claim reports a different runtime, the core releases that claim and the run does not start on it.

A pinned row is an external agent, and a node checks, runs and offers it only when its owner enabled it there (lina#1824): `lina-node join --agent <name>`, once per agent, or the `agents` list in `state.json`. A join that names something other than a pinned row is refused. On any other node the agent is never started, not even for its version, whatever is on `PATH`. An enabled agent that is not on `PATH` shows in `failing` with kind `no_start` and the tail `not installed`, instead of being left out as a missing tool is.

## Worker package

For a `lina-engine` run, the poll reply includes `worker`. The core selects one version of the kit by task kind. The brief gives the purpose, completion conditions, evidence, permitted outward steps, repository and base. The worker chooses its method. The prompt asks it to name every check it skipped.

For a non-code task the core adds `technical-writing` and `principle-prove-it-works` when installed. An explicitly requested skill must be present.

The node places the kit next to `work/` under `skills-<version>/`. It keeps sibling links valid and refuses a skill that would conflict with `skills/<name>` in the checkout. The prompt lists full paths to `SKILL.md` and includes the working folder, UTC date and the checkout's root `AGENTS.md` when present. The machine user's home supplies no instructions or tools.

The package's `edit` table picks the file edit tool by model (`goals::worker::EDIT_TOOLS`). A model whose id contains `gpt-5` or `gpt-6` edits with the patch-format tool it was trained on. Every other model uses the engine's default edit tool. The node passes the table to the engine in `open`, and the lead and each subagent get the tool of their own model.

`POST /runs/{run}/read` takes the claim, tool name and arguments. Before the node sends the arguments of a `lina_recall`, `lina_open` or `lina_act` call, it masks every value of the run's secrets in them. It masks the answer the same way. `lina_recall` searches records available to the goal's agent. `lina_open` reads a hit by reference. The lead and its subagents get these tools and the same skill list. The core checks the node and claim before and after each read. The node must stop the run on `409 stale_claim`.

`POST /runs/{run}/act` takes the claim and the arguments of a `lina_act` call: `begin` declares an outward act of a kind Permissions lists before the run does it, and any other kind is refused; `end` reports how it ended ([goals.md](goals.md#outward-acts-goalsacts)). The core answers in one transaction under the node, the claim and the lease, or with `409 stale_claim`. The node sends each call once and never again on a lost answer, masks the answer like a read, and stops the run on `409`.

## Placement, skills, and secrets

- **Placement.** `machine_can_take` (`core/src/goals/run.rs`) matches task needs (`goals.node_has`, `gpu_vendor` matching, and `os_only` filtering so restricted nodes take only tasks whose joined `needs.os` matches the node's OS) and `free_gpus` (smallest fitting GPU matching `gpu_memory` and `gpu_vendor`, requiring at least one free slot and deducting `gpu_slots`).
- **Work-kit skills.** Missing skills or a changed `LINA_HOME/skills` digest re-sync on poll. Skills render into `.lina-node`-marked `lina-<name>` folders inside the tool's skills directory; conflicts with tracked directories abort setup.
- **The code kit.** `goals::kit::code` gives a `code` run every skill in `LINA_HOME/skills` except the lists in `toolbox/kits/code/manifest.yaml` and the entry skills of the other kits in `toolbox/kits`, whatever the goal agent's role and whether or not a skill carries `disable-model-invocation`. `arena`, `swarm` and `interrogate` come only when the task names them; a skill meant for a machine's human user is refused even when named. The worker prompt carries `follow-playbook` and then the kit's adapter page (`toolbox/kits/code/adapter.md`), which wins where they differ: a question ends the run as `blocked`, an outward step runs only when the brief allows it, and the run ends with the `RESULT.md` memo, which has one line for each step of the playbook: the tool call that ran it, or one of the page's reasons to skip it. A step that delegates is a `task` call, which the run's rules tell apart from a background process: its subagents share the run's folder and limits and end before the call returns.
- **The research kit.** A task other than code that names `research-report` gets `goals::kit::research`: that entry skill, which opens the worker prompt, and `sourcechk` and `factchk`; another skill the task names is refused. A goal's list of the skills it may name (`skills::goal_index`) holds the entry skill of this kit and of the operations kit although both are marked for no model, so a goal picks a kit by naming it on a task. The owner's config (`public.settings` under `kits.research`, falling back to `toolbox/kits/research/config.sample.yaml` when unset) adds its preferred sources to the prompt, is pinned to the settings revision recorded in `goals.runs.started_scope` (`kit_settings_rev`) for the run and its proof check, and has no key for a host, paid tool, secret name or permission. `goals::kit::research::rerun` reruns the kit's proof on a run's uploads: it refuses a missing `report.md` or `sources.json` and any name that is not a plain relative path, stages the uploads in a private folder, and runs the core's own `sourcechk/scripts/check.mjs` there with no arguments, no environment but `PATH` and a time limit. Its read path serves only the copy each source names under `capture` inside that folder, and never `report.md` or `sources.json` themselves. A missing listed skill fails the assembly. Exit `0` with `passed` passes, `1` with `failed` fails with each claim's reason, `2` with `invalid` refuses (a sources file that cannot be checked, or a report that does not list each source with its [three times](pages.md#source-dates)), and anything else is never a pass. The core's verification pass runs it on each research run the other checks would prove and stores its verdict ([goals.md](goals.md#run-verification-resultmd)).
- **The operations kit.** A task other than code that names `operations-change` gets `goals::kit::operations`: that entry skill, which opens the worker prompt, and `operations-health`, `blast-radius`, `principle-make-operations-idempotent` and `principle-prove-it-works`; another skill the task names is refused, so a task that names both `research-report` and `operations-change` is refused. The owner's config (`public.settings` under `kits.operations`, falling back to `toolbox/kits/operations/config.sample.yaml` when unset) adds its machines, its services with the health check of each, and `recover_within_seconds` to the prompt, is pinned to the settings revision recorded in `goals.runs.started_scope` (`kit_settings_rev`) for the run and its proof check, and has no key for a host, paid tool, secret name or permission. `goals::kit::operations::rerun` refuses a missing `change.md`, `health-before.json` or `health-after.json` and any name that is not a plain relative path, stages the uploads in a private folder, and runs the core's own `operations-health/scripts/check.mjs` there with no arguments, no environment but `PATH` and a time limit. Exit `0` with `passed` passes, `1` with `failed` fails with each check unhealthy after the change and a rollback first, `2` with `invalid` refuses, and anything else is never a pass. The core's verification pass runs it on each operations run the other checks would prove and stores its verdict ([goals.md](goals.md#run-verification-resultmd)). The kit's shell connects to no TCP address but the node's [outbound gate](#worker-outbound-gate), which refuses this machine and its private network, so a run checks a local service on its Unix socket or with a status command. On a whole-device Linux node it also reads only system folders, its own folders and the path the person allowed on a card, so a change to a service needs a card for the service's folder. A write the person allowed on a card is that run's alone: the claim adds the allowed path, or `none`, to the run's prompt, and a later run asks again. An edit of the config during a run, even one that removes a service, applies only to later runs: naming a service there grants no access.
- **Models of a tool that routes them (lina#1825).** A tool row with `models` set (`goals::node_tools`, for an external agent) reaches models only through its run's relay, as the engine does. The core gives such a run the goal agent's models, and the node starts the tool with `OPENAI_BASE_URL` set to the run's route (`/api/lina/node/runs/<run>/model`), `LINA_MODEL` to the model, and `OPENAI_API_KEY` to the run's claim, which the node handles as one of the run's secrets: masked in `log.txt` and scanned for before anything leaves the node. The relay takes the requests of the engine and of these tools only, and counts each in the run's ledger, with the usage the gateway gave, whether or not it names itself. No model host is listed for the tool, so a call it sends past the relay meets the outbound gate as any unlisted send does.
- **Upstream artifacts.** The files recorded for the run from the tasks in its `after` mount read-only under `work/after/<task>/<name>`. A task in `order_only` gives none ([goals.md](goals.md#task-handoff-and-proof)).
- **Secrets and pre-egress scan.** Task `secrets` resolve at claim (20s timeout outside DB lock), write `permissions.secret_uses`, arrive base64-encoded in `Given.secrets`, and inject as env vars only: a task that asks for a value as a file does not start, and no value is written to a file ([secrets.md](secrets.md#worker-runs-and-current-limits)). `tasks/<id>/secrets/` folders left by older nodes are removed on startup. The node follows no link in the place of a task's folder there. A folder it cannot remove does not stop the start: the node names the task in its output and tries again at the next start. Until then a value an older node wrote there can stay, and a later run of that task may be able to read it. `lina-node` masks `log.txt` as `[secret <ENV>]` and scans the commits, trees and blobs that a push would add to origin (`core.hooksPath=/dev/null`, `GIT_NO_REPLACE_OBJECTS=1`), `RESULT.md`, and staged uploads before transfer. For this it clones origin into a folder of its own, fetches the run's branch into that clone, where git checks every object, and scans and pushes from there; when the clone cannot be made or the branch is not whole, it makes no push. Each try of a run's last push has 10 minutes for the clone, the scan and the push together, so a run with secrets on a very large repository can miss it. A push during the run has no time limit of its own. The scan looks for the values handed to the run: its vault items and, for a tool that routes its models, the run's claim. A run with neither has nothing to compare and is not scanned. Any match aborts the run as `unverified` (`cause: secrets: ...`) with zero data sent ([secrets.md](secrets.md#worker-runs-and-current-limits)).

## Worker outbound gate

Every worker run routes outbound HTTP and HTTPS traffic through a per-run gate owned by `lina-node` (`core/src/nodes/outbound.rs`, `services/node/src/outbound.rs`).

- **Container slots.** Every container slot starts with `--network none`, so direct external connections from inside the container fail. The host runs the gate over a per-run Unix domain socket bind-mounted at `/run/lina-outbound.sock` and bind-mounts the run's ephemeral CA certificate read-only at `/run/lina-outbound-ca.pem`. Inside the container, a POSIX shell wrapper runs `lina-node outbound-bridge` when the mounted binary is runnable in the image, falls back to an inline `python3` or `node` loopback-to-Unix-socket bridge on incompatible libc images, and runs the command directly under `--network none` on minimal offline images.
- **Whole-device nodes and macOS account slots.** macOS account slots and whole-device runs use the same gate on a per-run host loopback TCP port and pass the proxy and ephemeral CA environment variables (`NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`, `CURL_CA_BUNDLE`, `REQUESTS_CA_BUNDLE`, `GIT_SSL_CAINFO`) to the worker process, backed by OS-level egress confinement:
  - On macOS (whole-device and native macOS account slots), the worker runs under `/usr/bin/sandbox-exec` with `(deny network-outbound)` allowing only local Unix sockets and `localhost:<gate_port>`.
  - On Linux whole-device runs, the worker runs under Landlock ABI v4+ TCP connect rules allowing only `<gate_port>` combined with a seccomp filter blocking non-TCP IPv4/IPv6 sockets (UDP, raw), packet sockets, and `io_uring_setup`.
  - If the host lacks the required OS confinement (`/usr/bin/sandbox-exec` on macOS or Landlock ABI v4+ on Linux), whole-device runs fail closed instead of falling back to proxy environment variables alone. Ephemeral CA files live under `runs/<run>/outbound-ca.pem` and are reclaimed with the run's temporary folder.
- **Reads vs sends.** Body-free `GET`, `HEAD`, and `OPTIONS` requests pass as reads without writing an audit line unless they target an unlisted host and carry potential outbound data in their URL or headers (a query string, a non-standard header such as `Authorization`/`Cookie`/`X-*`, a redactable secret pattern, or oversized target/header metadata), in which case they are gated as unlisted sends with the metadata byte count reported as `size`. Requests with a body or any other method are sends. The core, model gateway and configured file store accept listed sends. External destinations must resolve exclusively to public IP addresses.
- **Kit writes.** The node advertises `x-lina-write-policy: 2` when accepting a run. Only a node that supports operation checks receives the queued kit's hosts. Releases up to `0.1.0-alpha.2` advertise `1`: they check the writes of bundled kits but not those a private kit declares, so a private kit's run gets no hosts there. A host must match exactly over HTTPS on port 443 and belong to one bundled kit. The image kit permits ordinary `POST /upload`. `POST /mail`, `POST /messages` and `POST /orders` require a [single-use approval](permissions.md#outward-acts-of-a-run). These three operations take a fixed-length JSON object up to 32 KiB. The node binds the destination, draft and digest of the outgoing request to the card. Only `go` releases the request. Retry the same request under the same claim after approval. An unknown operation stays blocked even if a destination check allows the host.
- **Code.** The node pushes the selected commit through the existing branch check. The forge creates and merges pull requests under its existing checks. These three code kit operations require no delivery card and give the worker no general HTTP write access.
- **Unlisted destinations.** A send to any other host stops before connecting and asks the core via `POST /api/lina/node/runs/{run}/sends` with the destination origin and body size (`null` when chunked and unknown before transfer). The gate waits for the answer and treats any timeout, error, or missing answer as `refuse`. The core validates the node token and live claim and routes the request to `permissions::send::decide`, recording a `refused` decision row in `permissions.decisions`.
- **Audit log.** The gate appends one JSON line per send to `<node_root>/outbound.jsonl` with `run`, `host`, `size`, `outcome` (`listed`, `allowed`, or `refused`) and a refusal reason. An unsupported write opens a question for the person. Answering it cannot grant a send. Preview forwarding stays on its own dedicated loopback path and does not use the outbound send gate.

### Page traffic

The [browser host](browser.md#isolation) of a run points Chromium at the same gate and port, but speaks SOCKS5 to it. Nothing else in a run does, so the protocol marks the traffic as a page's (`services/node/src/outbound/page.rs`). There is no second route.

- **Public addresses only.** The gate resolves the name once, checks every address of the answer with the same classifier as for the run's other destinations, and connects only to those addresses. Loopback, link-local, metadata, private, carrier-grade NAT and unique-local addresses are refused. An IPv6 address that carries an IPv4 one (mapped, translated, NAT64, 6to4) is judged by that one. `0.0.0.0/8`, the local-use NAT64 prefix, the deprecated IPv4-compatible (`::/96`) and site-local IPv6 addresses and Teredo addresses (`2001::/32`) are refused. Each redirect is a connection of its own and is checked the same way.
- **Not the node's own networks.** The gate also refuses the addresses of the node's interfaces and every address in the networks their netmasks name, public ones included, such as a printer's global IPv6 address (`services/node/src/outbound/near.rs`). A global IPv6 address with a longer prefix than `/64`, as DHCPv6 gives it, counts with its whole `/64`. The gate reads the interfaces at each connection, and when it cannot, it refuses the page.
- **What this does not cover.** The gate knows a network only from the address of an interface, not from the routes. It does not see an on-link route that is wider than that network or has another prefix, a public IPv4 `/32` whose neighbours are reached by an on-link route, or the peer of a point-to-point interface such as a VPN. A page can still reach a device with a public address in another network of the home, such as a second IPv6 prefix behind the router, and the home's own public IPv4 address when the router answers there from the inside. Such a request is a plain read without a query, because every other request is held.
- **No service of the run.** A page may not reach the core, the model gateway or the file store under the address the run was given: the run's right to send there is not the page's. Under another name or address, a page is an ordinary client without the run's credentials. A service at a private address stays refused under every name.
- **Sends.** The rules above decide what a page may send, and a public address alone allows no send. A `Referer`, an `Origin` or a cookie counts as data that leaves, and Chromium adds a `Referer` to the images, scripts, styles and link clicks of a page. So an ordinary page loads its document, while its subresources and the links clicked in it are held, unless the site sets a `no-referrer` policy.
- **WebSockets.** The gate judges single requests and could not judge what an open WebSocket sends, so it opens none for a page and reports the attempt as an unsupported write.
- **Questions and reports.** A page can ask without end, so its asks carry `page: true`, and the core opens at most one question per claim for them. The question names no host, because the page chose it. The gate reports a run's first 10 held page sends to the core and to the audit log, writes one last line, and then refuses by itself. A core that does not know the field refuses each send too, but opens one question per host, so at most 10. The run's own sends keep their own questions. The browser host's `request` tool speaks SOCKS5 too, so it shares the 10 reports with the pages: once they are used up, an undeclared send of `request` is still refused, but the core records nothing, the audit log gets no line and no question is opened.
- **Refusals.** A page never sees an answer of the gate, which would look like the site's own. A refused address gets a SOCKS5 refusal, and a refused request gets a closed connection. Both are network errors in the page. The first 100 refused connections of a run's pages leave a line in the audit log, and so does the check the browser host makes before each start.
- **Lookups.** The gate looks a name up when the page connects, before it sees the request. A held send reaches no site, but the DNS server of the name's owner sees the lookup, as for any read.

## Decision points of a run

The decision points of a worker run are rows of the judge's switch table ([goals.md](goals.md#the-judge-and-its-switch-table)). `routing` and `escalation` are off: the lead names the kind of worker in the part's brief and reads the result itself, and that pick is what stands whenever the judge is off, late or answers a kind the case does not list. `stall`, `retry`, `injection` and `refusal` are on. A `refusal` is reported: the work is not run again on another model to get round it, and only a model that cannot be reached is replaced. A ruling is a record of its own and adds no retry or subagent event to a run's activity.

## Current worker tools, confinement, leases, and files

- **Supported tools** (`core/src/goals/node_tools.rs`):
  - `lina-engine` runs new worker sessions. It is the tool name that runs, settings and node reports store; its program is `lina-agent-runtime`. Previously queued tasks can still name an external coding tool.
  - `claude` (binary `claude`, supports live stdin `notes` via stream-json; a note that carries a person's answer gives its receipt (`answer`) back in the end report's `read` once it is written into the tool's input before its result, see [goals.md](goals.md#the-persons-answers-and-the-runs-they-reach))
  - `codex` (binary `codex`)
  - `cursor` (binary `cursor-agent`)
  - `antigravity` (binary `agy`)
  - `omo` (binary `omo`, lina#1826), the first external agent: pinned to one version, offered only on nodes that enable it with `--agent omo`, and only on a task a goal names it for. The node gives it a home in the run folder with a `models.json` whose `lina` provider is the run's relay (the claim stays in `OPENAI_API_KEY`), starts it as `omo -p --no-session --provider lina --model <the goal agent's model> -` with the brief on stdin, and holds its writes to the run folders as it does the shell's. It runs on container slots and whole-device nodes, not in a macOS account slot.
  - **Environment of an external agent (lina#2037).** On a whole-device node a run starts from an empty environment and keeps `PATH`, `LANG`, `LC_ALL`, `LC_CTYPE` and `TZ` of the node's. The node then sets `HOME` to a private folder, `TMPDIR`, `TEMP` and `TMP`, and adds the variables of the run's GPU, preview, outbound gate and model relay, and its granted secrets. The version check at the run's start, the node's own version checks, the owner's probe and the proof run keep the same five variables with a private `HOME`. No other variable of the node reaches the agent: a machine that needs one, such as `DOCKER_HOST` for a rootless container daemon, does not pass it on. In a macOS account slot the launcher (`sudo` or the helper) starts from the same five, since `sudo` keeps some variables such as `SSH_AUTH_SOCK`. A container slot never had the node's environment: the container gets only the variables the node names.
  - `transcribe` (binary `transcribe`, requires `gpu_memory: 8000` and `steady`)
- **Installing `transcribe`.** The transcription kit holds the tool's contract and its checker ([tool.md](../../toolbox/skills/transcribe/references/tool.md)). A node's keeper puts a program that keeps the contract on the node's `PATH` as `transcribe`, then runs `node toolbox/skills/transcribe/scripts/check.mjs --cases <folder> --gpu <index> transcribe` from a checkout of this repository on the node, with recordings whose words are known. The node offers the tool once its own proof passes on a free GPU. The version the node records is the line `transcribe --version` prints, which names the program, the engine it wraps and the model it loads. When the node sees the line change, it offers the tool again only after the new version's proof passes.
- **Confinement (`--unconfined`).** By default, coding tools run under their own built-in sandbox. On nodes started with `--unconfined`, when a tool's own sandbox cannot start (such as `cursor` or `antigravity`), `lina-node` runs the tool without its internal sandbox and instead confines its writes via Linux Landlock or macOS `sandbox-exec` to the run folders, the temp folders (`$TMPDIR` and `/tmp`) and the tool's own state folders under the home (such as `~/.cursor`).
- **Isolated shell build cache (`--build-cache`, #1228).** When `lina-node join` or `lina-node run` is configured with `--build-cache <path>` (persisted in `state.json`, or supplied via `LINA_NODE_BUILD_CACHE`), `tool: "shell"` runs receive a per-run writable cache tree under `runs/<run>/tmp/build-cache/` with `CARGO_HOME`, `CARGO_TARGET_DIR`, `BUN_INSTALL_CACHE_DIR`, optional read-only `RUSTUP_HOME`, and deduplicated toolchain `PATH` entries. Shared cargo (`cargo/registry/{cache,src}`, `cargo/git/checkouts/<repo>/<rev>`, `cargo/bin`, `cargo/config.toml`, excluding lockfiles and credentials) and bun (`bun/install/cache` or `bun`) entries are linked read-only into the per-run tree, while `cargo/registry/index` and `cargo/git/db` are copied into writable per-run directories so Cargo can update registry index caches and fetch new Git revisions without mutating the shared cache. The shared cache root is never added to Landlock or `sandbox-exec` write allowlists, mounts read-only in container slots, and receives only read ACLs in macOS account slots. When the run ends, the per-run cache tree is removed immediately and `runs/<run>` is reclaimed by the node sweep.
- **Linux container slots (#1039).** When `lina-node join` or `lina-node run` is configured with `--container-image <image>` (and optional `--container-runtime`, `--slot-memory <MiB>` defaulting to `4096`, and `--slot-cpus <n>` defaulting to `2`), each worker run (`lina-agent-runtime` or external tool), its spawned tools, preview server, and any detached descendants run inside a single container (`lina-slot-<run>`). Before creating the container, the node verifies runtime `--label` support, records `ObjectKind::Container` to `ledger.jsonl`, attaches `lina.run`, `lina.goal`, and `lina.expires` labels (#1035), applies `--init`, `--memory`, and `--cpus`, mounts only the task folder, per-run temp folder, empty per-run home, read-only large-file cache, the run's read-only answers folder, and any granted write path, passes secret values only via environment inheritance (`-e KEY`), and publishes no host ports. When a run claims a GPU, NVIDIA slots pass `--gpus device=<device_index>` with `CUDA_DEVICE_ORDER=PCI_BUS_ID` and `CUDA_VISIBLE_DEVICES=0`, while AMD ROCm slots pass `--device /dev/kfd`, the assigned GPU's `/dev/dri/card*` and `/dev/dri/renderD*` nodes with `ROCR_VISIBLE_DEVICES=0` (or `--device /dev/dri` fallback with `ROCR_VISIBLE_DEVICES=<device_index>` when sysfs DRM mapping is unavailable), `HIP_VISIBLE_DEVICES=0`, and non-root device-access group IDs via `--group-add <gid>` (#1108). The node sweeps at startup, after every run, and on every poll (`slot::sweep_once`), unioning `ledger.jsonl`, live labelled runtime objects, and `runs/<run>` folders so containers, volumes, networks, detached processes, test databases, and listeners left by normal exit, `stop`, or node kill are reclaimed in one sweep. If the runtime cannot list its objects, the node still sweeps what the ledger and `runs/<run>` folders name, except a container, volume or network whose name a live attempt has also recorded in the ledger: that one stays until no live attempt has recorded the name. After startup it logs a failed listing when it first appears, when its text changes and when it returns after a recovery, not on every poll. A node with neither container slots nor macOS account slots sweeps through the `docker` or `podman` on its `PATH` and logs the same way. When no runtime binary is found, such as a missing `--container-runtime`, nothing is listed and no listing error is logged: the node reports only the runtime objects its ledger still names.
- **macOS per-run account slots (#1039).** When `lina-node join` or `lina-node run` is configured with `--mac-account-slots` (and optional `--mac-account-helper <path>` and `--mac-account-home-root <path>`, defaulting to `/Users`), each worker run (`lina-agent-runtime` or external tool) runs under a dedicated hidden ephemeral macOS user account (`lina_<node8>_<run12>`) with a private `0700` home directory. Before creating the account, the node writes `ObjectKind::Account` to `ledger.jsonl` and records `runs/<run>/mac_account.json` with `#1035` owner metadata (`lina.run`, `lina.goal`, `lina.expires`, `lina.node`, also stored in the `dscl` user `Comment` attribute). Secret values are passed only by environment inheritance (`sudo -n --preserve-env=...`) or engine stdin frames, never in argv.
  - **What the Mac guarantee is:** when a run exits normally, is stopped, or is reclaimed after a node kill, one sweep (`mac_slot::sweep_once`) terminates every process owned by that run's account (`pkill -KILL -u <account>` verified down to zero surviving processes via `pgrep -u`), including double-forked or `setsid` detached processes and background servers, deletes the directory account (`dscl . -delete /Users/<account>`), and removes its home directory and `runs/<run>` folder. Sweeps scope strictly to the node's own `lina.node` prefix and active run set, so other nodes and live runs on the same Mac are never touched.
  - **What the Mac guarantee is not:** unlike Linux container slots, macOS account slots do not isolate the host kernel, do not provide a private network namespace or loopback isolation, do not hide world-readable host paths outside the private home, and do not enforce cgroup CPU or memory hard limits. The host is shared by design so Apple platform tools (Xcode, simulators, signing toolchains) remain accessible; write confinement still relies on macOS `sandbox-exec` or the tool's own sandbox, and native account mode requires root or preconfigured passwordless `sudoers` rules for `dscl`, `pkill`, `pgrep`, `chown`, `chmod`, `rm`, and `sudo -n -u`.
- **The run's answers file (lina#573).** Before the tool starts, the node writes the claim's `answers` to `runs/<run>/answers/answers.md` (folder mode `0700`, file `0400`, both the node user's) and ends the brief with `Answers file: <path>`. On resume, the worker's system prompt supplies the current path in place of the one in the saved brief. Sending the path leaves new answers unread. A note that hands an answer (`answered`) replaces that to-do's line in the file, through a temporary file and a rename, before the note reaches the tool. What keeps the run from changing the file and other runs from reading it depends on how the run runs:
  - Linux container slot: the folder is mounted read-only at its own path, and no other run's container mounts it, so writing, removing, renaming or adding fails, and another run does not see it.
  - macOS account slot: the node gives the run's account, and no other account, an ACL entry to read the folder (`chmod +a "<account> allow list,search,read,..."`, or `grant-read <account> <dir>` on a helper). The account cannot write the folder or its parent.
  - `--unconfined` (Landlock or `sandbox-exec`) and the engine on the host: the folder is not among the paths the run may write, but runs share the node user, so another run can read it.
  - A tool under its own sandbox, with no slot: only that sandbox holds the run, and the node guarantees neither.
- **A write the person allowed (lina#403).** `Given.write` names one absolute path outside those folders that the person allowed on a card for the next run of the task on this node ([permissions.md](permissions.md#a-write-outside-a-task-folder)). The node adds that path, and nothing above it, to the folders it holds the run to. It makes nothing for it: the path must be there, and a path a link leads elsewhere is refused, which fails the set-up. A tool that runs under its own sandbox writes only where that sandbox lets it, and the log says so.
- **Leases and holds.** After startup the core allows one lease for nodes to reconnect. The goal driver checks for [silent nodes](#long-runs-and-stops) every 10 seconds. Once both the last poll and lease expiry are older than `--hold`, the core cancels the run as `lost` and queues one replacement, even if no node has requested work. The lost run does not count toward the task's attempt limit. One `node_quiet` decision records the node, task, both run IDs, and seconds since the last poll. The move opens no to-do. If the node keeps polling but drops a claim, the takeover delay after lease expiry remains `min(max(--hold, lease_until - state_at), 12h)`.
- **Outward acts.** A worker engine run declares each outward act with the host tool `lina_act` before it acts. When a run leaves `running`, the core marks its unreported [outward acts](goals.md#outward-acts-goalsacts) as `outcome_unknown`. A replacement run cannot repeat them while the outcome is unknown.
- **Progress file.** A worker engine run keeps `PROGRESS.md` in its folder. After each line of the session the node sends the whole file to the core when it changed, as the run's activity text named `PROGRESS.md`, up to 128 KiB; over that it sends a notice that the core holds no copy and tells the worker so, and keeps it out of the checkout's commits through `.git/info/exclude`. A later run of the task, on this node or another and with or without the earlier session, gets the last version, the task's acts and the rule to read the folder first at the start of its brief ([goals.md](goals.md#a-runs-progress-file-progressmd)).
- **Pushes.** A code task's run works on the branch the core names in `branch` (`lina/<task id>`, or `lina/<task id>-<n>` after the person took the task over), a plain branch. `lina-node` pushes it every `--push-every` (default `600s`) and at the end, and pushes exactly the commit it asked for: before each push it asks `POST /api/lina/node/runs/{run}/push` with its claim, the commit it last knew origin's branch to be at for this run (`head`) and the commit it pushes (`pushing`), and after it tells the new `head`. The core keeps them as the run's `head` and `pushing` and answers `204`; it answers `409` once the claim no longer holds the running run or the person holds the branch, and while it cannot be asked the node does not push. The last push is asked for again until the core answers or stops the run, and the end report waits for it. A folder that holds the task's earlier branch, from before the person took the task over, is deleted, and the run starts from a new clone. With `branch_pushed` the run starts only from its branch on origin, and its set-up fails when the branch is not there. With `branch_at`, the run of a hand-back always clones anew and starts only when origin's branch is at exactly that commit; it then asks `/push` with that `head`, which gives the branch back to runs, and starts its tool only after the `204`, asking again every second while no answer comes; otherwise it ends with `cause: not_handed` ([goals.md](goals.md#a-runs-branch-on-the-persons-mac)). What origin has, the node learns from origin itself at the address the core gave, when the run starts and at each push, and keeps those commits in its memory for the run. Neither the checkout's record of origin nor its history decides whether a commit is there. For a folder of an earlier run whose commit is on no branch's tip, the node looks once in a fresh clone without files. A commit that origin has not confirmed counts as not pushed, and a commit that someone else puts on the branch and the checkout does not hold is not named as the run's.
- **Going on in a checkout.** When a later run goes on in the task's checkout, the node opens the work folder once, fetches, and lets Git update that folder, whatever is put at `work/` meanwhile. On Linux with Landlock that one Git call can write only in the work folder, the node's own Git folder and the log.
  - The node keeps the old work folder instead of deleting it when Git refuses the update, and when the folder is not on the task's branch, for example because a run was stopped during a rebase, or its worker went to another branch, or that branch has no commit in the folder. Git refuses when origin's branch cannot be reached by going forward, or when it would write over a file that is not committed, also an ignored one.
  - The folder is then moved to `kept-work/<id>/` in the task's folder, the log says so, and the run starts from a new clone. Each such folder gets a name of its own. If it cannot be moved, or the write limit cannot be set, the set-up fails and the folder stays where it is.
  - A person's hand-back or take-over still deletes the old work folder, with files that are not committed. The node takes a folder for one from before a take-over only when it is on an earlier branch of the task and does not have the present one.
  - A filter program from the person's own Git settings that fails, for example because it keeps files somewhere else, makes the update fail too. When it also fails in the new clone, the run's set-up fails, Git's message is in the log, and no run starts with an unfiltered file; an old work folder is kept by then. Git's automatic stash is off for this update.
  - `kept-work/` counts toward `--disk`, so many kept folders can make the node remove idle folders of other tasks. It has no rule of its own: when the disk check removes the idle folder of a task, the kept folders in it go too. A link in it to a large file does not keep that file in `files/`; the file can be fetched again.
  - No run goes on in `kept-work/`, and none of it is a run's result. The container of an external tool gets an empty read-only folder in its place; other containers do not get the task's folder. On a node without container slots, an external tool can write in `kept-work/` like in the rest of `tasks/`, and other commands can read it.
  - macOS, and Linux without Landlock, have no write limit for the update. There a folder swapped just when Git starts can still mislead it. On macOS the node also asks for the folder's path right before each step that needs one, and a folder swapped just then can mislead that step. On every system the start of an engine finds the work folder by its name.
- **The node's own files in the task folder.** Some tools can write all of `tasks/<task>/`, so the node does not trust what lies at the names of its own files there. It adds to `log.txt` only when that is a plain file with no second name that it may read and write. Anything else there, such as a link, is removed and the log begun anew. `brief.md` is replaced at each run and is there to be read later. A tool that takes its brief on standard input gets it from a file in the run's own folder under `runs/`, where no run is given to write. The scanned copy of an artifact is made there too, so it needs room on that disk when `tasks/` is on another. A node whose folder lies below `/tmp` or `$TMPDIR` has no such place: tools on the host may write there. A write a person allowed can also name the node's folder. The node reads the end of the log from the file it opened at the start, not by its name. A run holds a lock on the task's folder itself, so the disk sweep and a later run of the task see it whatever happened to the log. The sweep follows no link at `log.txt` and does not wait at a pipe there. An idle task without a usable log is the first to go when the disk is over its limit. A folder the node may not read, one nested deeper than a path can be long, or something else in the place of a task's `work/` does not fail the sweep: what is in it does not count toward `--disk`, only as space that is not free. A folder without rights at `log.txt` still stops its own task until a person removes it.
- **Files a worker leaves.** The node reads `RESULT.md`, `PROGRESS.md`, artifacts and checkpoint files with its own rights, and a run in a sandbox may read less. So it takes regular files only, follows no link in any part of the path below `work/`, reads each from the file it opened, and leaves a linked artifact out, also when the link leads to a file inside the task folder. When a run ends and `work/` in its task folder is no folder any more, for example a link, the node hands on neither the result nor any artifact, and the run's log says so. It reads at most the first 8 MiB of `RESULT.md`. Of the checkout's git folder it copies ref files, `packed-refs` and the index up to 256 MiB each; over that it makes no push, does not go on with the checkout, and does not count the folder as clean. When it only looks up where a ref is, it reads at most 4 KiB of that ref's file, and as much of the file that names a submodule's git folder. Git objects have no such limit: they are linked, or copied from another file system. A checkout on another branch than the run's is replaced by a new clone; when the node cannot tell the branch, it keeps the folder and gives the run back. The node never runs git in a worker's checkout. It takes the objects, refs and index into a git folder of its own, without the checkout's settings, and does the same for each submodule when it looks for unsaved work after the push. A submodule it cannot look into this way counts as not clean. A file that only the submodule's own `.git/info/exclude` ignores counts as unsaved work. Git itself opens the `.gitignore` and `.gitattributes` files of the task folder, and a pipe there holds it: after 10 minutes the node ends git, counts the folder as not clean after a push, or starts the next run from a new clone. To see whether the folder holds unsaved work, it compares the files with the commit through an index of its own. The checkout's index serves only as a list of what is staged and what a sparse checkout left out, and a left-out file must really be absent. A look that git could not finish, for example at a folder the node may not read, counts as unsaved work; git's warnings about the form of `.gitattributes` or a linked top `.gitignore` or `.gitattributes` do not, unless they come to 4000 bytes or more. Conversions that only the checkout's own git settings define, such as a content filter or `core.autocrlf`, are not applied, so a file they changed counts as changed. When the look ends with the answer that there is unsaved work, `log.txt` says why. A folder that the commit or the index holds counts as the repository's, so the node neither removes it nor writes over it.
- **Where the node's Git works.** The node starts its own Git only in folders that no run is given to write. Each use gets a folder of its own under `seals/` in the node's folder, beside `tasks/`, `files/` and `runs/` (mode `0700`); the clone of a [prebuilt cache](#prebuilt-repository-caches) is made in the build's folder under the warm root instead, before the build gets it. Except for a clone of origin, the folder takes the checkout's objects, by hard link or as copies when `tasks/` is on another file system, and its refs, but none of its settings or hooks. A new checkout is cloned there too and moved to the task's `work/` once Git is done with it. The folder goes after its use. What a crash left goes at the node's next start, and a folder another live process uses stays.
  - Disk: a clone counts toward `--disk` and toward its task while it is made. When `tasks/` is on another file system, the node instead looks at the disk of its own folder once a second and gives the clone up when 1 GiB or less is left. The clone for the scan before a push is watched the same way on every node, also when `tasks/` is on the same file system. The clone without files that looks for an earlier run's commit is not. After a set-up that found a disk full, the node takes no new run for 10 minutes, so that another node can take it; the runs it has go on. The other uses are not counted; on such a node every other use copies the objects there.
  - Not covered: tools on a node without container slots can read these folders. A node whose folder lies below `/tmp` or `$TMPDIR` does not protect them from being written by such tools, and a path a person allowed for one run can include them.
- **Folders a run may write on the node itself.** Without container slots, a run may write in `work/` and its temporary folder, and an external tool also in `tasks/` and `files/`. The node gives it each of these only at its real place, and a done check opens `work/` by the same rule. When an earlier run left a link in the place of the task's folder or of `work/`, the node removes the link, never what it leads to, and the run starts in a new folder. Links the operator made, such as the node's folder or `tasks/` on another disk, keep working. `/tmp` may be written too, and `$TMPDIR` when it lies elsewhere. A `$TMPDIR` that is itself a link below `/tmp` is not followed.
- **Run end and quota backoff.** `POST /api/lina/node/runs/{run}/end` submits `RESULT.md` (`<= 64 KiB`), `line`, or a subscription usage-limit `limit_until` timestamp (which re-queues the same run with `not_before` instead of failing; see [Runs at a usage limit](goals.md#runs-at-a-usage-limit)).
- **Run measurements.** An end report can include `resources` with a command class (`class_key`), peak anonymous memory in MiB (`peak_anon_mib`), CPU seconds (`cpu_secs`) and elapsed seconds (`wall_secs`). The core stores them in `goals.run_usage` when the current claim moves from running to checking, even if verification later rejects the result. A retry cannot add or replace measurements. Omit the field when the node has no sample.
- **Large files and disk cap.** Files above the core's [large-file threshold](storage.md#large-file-threshold) (8 MiB by default, read at `GET /api/lina/node/large-files`) and up to 5 GiB upload via `POST /api/lina/node/runs/{run}/large-artifacts/{name}` (`202` signed `PUT` -> `204`) and download via `GET /api/lina/node/large-files/{sha256}`. With the built-in store the signed address is a path on the core, and `lina-node` sends the bytes to the core it polls ([storage.md](storage.md#built-in-transfers)). `lina-node fetch` caches files under `files/<sha256>` (`0444`, symlinked into `work/large/`), bounding `tasks/` and `files/` to `--disk` (default `50 GiB`, 30-day TTL).

## Prebuilt repository caches

On a Linux Docker node, give `lina-node join` or `lina-node run` an empty, dedicated absolute directory with `--warm-root <path>` and optionally `--warm-cap <GiB>` (default 60). Join saves `warm.root` and `warm.cap` in `state.json`. `LINA_NODE_WARM` supplies a default path. Use a local filesystem that supports overlay upper and work directories. The slot image needs `/bin/sh` and `/bin/rm`.

Commit `.lina/warm.json` on the base branch. For example, `{"version":1,"commands":[["cargo","build","--locked","--tests"]]}` runs one argument vector. A fresh checkout queues the remote base tip. When idle, the node clones locally and runs the commands in order in network-isolated slots with a read-only outbound gate, an empty home and no task secrets. A failed attempt waits at least an hour. A successful build publishes the cache by rename. The key includes the repository, base, commit, recipe digest, image ID and architecture.

The live report lists the current generations. Matching runs keep their ordinary checkout and use `/lina-work` as their container working directory. Each gets a private overlay at `/lina-cache`. Cargo home and target, the Bun install cache and the npm cache point to `cargo`, `target`, `bun` and `npm` there. Without a match, enough space or a working overlay, the run starts cold.

The node budgets 16 GiB of growth per build or layer and keeps 20 GiB free, respecting higher workspace floors on the same filesystem. The cap covers generations and private layers, separately from `--disk`. Actual writes can exceed estimates. The node evicts unused superseded generations first, then the least recently used unpinned generations. A layer pins its generation until the sweep removes the volume and cleans the layer through Docker, including kernel-owned overlay scratch files.

## Container images for runs

A Linux run starts in a base image, and a task that needs more adds a thin layer on top. Both layers keep one contract, so every node runs the same bytes and a node can tell an image it keeps from one it reclaims. `toolbox/skills/container-image/scripts/check.mjs` checks a Dockerfile against this contract, and the `container-image` skill is how a run uses it.

### Two layers

- **Base layer** (`lina.image.role=base`). One image for each kind of machine: a build image for CPU work, and a GPU image for each GPU vendor. A repository recipe builds it (`deploy/slot/Dockerfile` for the build image), and every node of an installation holds it at the same digest, so a run gets the same bytes on any node. It keeps POSIX `/bin/sh`, the common command-line tools (`git` among them) and a writable `/etc/passwd`, so a run under any user ID works.
- **Task layer** (`lina.image.role=task`). Built only when a task needs packages the base lacks. Its Dockerfile starts `FROM <base>@sha256:<digest>` and adds only those packages. A task layer never starts from a distribution image.

### Names and labels

A task image is named `<goal>-<issue>:<short-tag>`, for example `thumbs-42:vips`, and never tagged `latest`.

| Label | Value | Base image | Task image |
| --- | --- | --- | --- |
| `lina.image.role` | `base` or `task` | Required | Required |
| `lina.owner` | The goal or owner that built it | Required | Required |
| `lina.image.expires` | When it may be removed: Unix seconds, or a UTC date as `YYYY-MM-DD` or ISO-8601. 7 days after the build by default. | Omitted: kept until a new base replaces it | Required |
| `lina.base.digest` | The `sha256:` digest of the base in `FROM` | Omitted | Required |
| `lina.source` | The recipe's path and commit | Required | Required |

### Built ahead or built in a run

- A run outside a container slot finds `docker` and `podman` through the node's per-run wrapper. It adds the run labels of [Owner labels](machines.md#fixed-host-disposable-work) (`lina.run`, `lina.goal`, `lina.expires`, `lina.node`) to every image the run builds and refuses a command that sets them. The sweep after a run removes the run's containers, volumes, networks and images, each through the runtime that made it. A run keeps no image for later runs: it commits the task layer's Dockerfile, and the layer is built ahead from it. A run inside a container slot has no container runtime, so it commits the Dockerfile and ends `blocked` with the packages it needs.
- A task layer built ahead of runs, outside any run, carries the five labels above and none of the run labels. It outlives runs until `lina.image.expires`. After that it is a cache entry with no pin, and the node's image cache may evict it ([Fixed host, disposable work](machines.md#fixed-host-disposable-work)). A base image is pinned and is never evicted by age.

### Never in an image

- **Secrets.** No token, key, `.env` file or SSH key in a layer, an `ARG`, an `ENV` or a label. A run receives its secrets as environment variables when it starts ([Placement, skills, and secrets](#placement-skills-and-secrets)) and passes one to a container with `-e NAME`.
- **Volumes.** No `VOLUME` instruction. A slot mounts only the run's own folders, and `lina-node` refuses to start a slot from an image that declares a volume those mounts do not cover.

### Machines a run does not have

A run never picks its machine. The lead sets the task's `needs` ([What a task requires](#what-a-task-requires)), and the core places the run on a node that has them. A run that finds its machine short of a GPU, memory or OS ends `blocked` with the requirement in its memo's `needs` line, and reaches for no other machine.

## Worker engine protocol

Install the matching `lina-agent-runtime` on the node's `PATH`. A node whose `PATH` has none runs `lina-engine`, the program's name before the rename, under the same checks. The node checks its version, starts it in a private home, checks the protocol version in `hello` and closes the input. The engine must exit successfully without a model call. A failed proof keeps the node from taking engine runs.

The poll reply supplies the worker package and model choices. The node sends them in `open` with the run ID, command environment and any one-run write grant. The engine sends chat requests to `/runs/{run}/model/chat/completions` using the claim as its bearer token. The core checks the lease and model, forwards the request with its gateway key and stops the stream if the claim expires. The node masks secret values in worker read results and stops the session on a stale claim.

On Linux the node requires Landlock. It restricts the engine to writes in the work folder, private home, temporary folder and any single granted path. Shell commands also inherit a narrower rule for the work folder and grant. On macOS the node applies a `sandbox-exec` profile to the engine. A missing sandbox or an invalid grant prevents startup.

The node sends activity to `/runs/{run}/activity` in sequence and usage to `/runs/{run}/usage`. It flushes pending rows and final evidence before reporting the result. A rate limit pauses the session without an end row. The next claim continues the sequence and token totals.

The worker engine opens in the task's `work` folder. A run gets its own home and temporary folder beside the checkout. The process starts with a fixed search path, `/usr/bin:/bin`, behind a private folder of the run. When one of `node`, `npm`, `npx`, `bun` and `python3` is missing from those two folders but is on the node's own `PATH`, the node links it into that private folder and lets the run read the program and the `lib` folders it was installed with. No other program or folder of the node's `PATH` reaches the run, and a runtime the node does not have stays missing. In a macOS account slot, a runtime that the run's account cannot already read, such as one in the owner's private home, stays missing too. A container slot uses the runtimes of its image instead. A new run sends the brief once. A resumed run sends the stored lines before `open`, then sends `retry` without the original brief. A completed session cannot reopen. The node must check the current claim and permissions before it resumes work.

At a usage limit the node stops the worker and sends the working files, deletions and private journal together in the end report. The core checks the live claim, input and access records, parent revision and digests. It commits the pair, queues the wait and retires the claim in one transaction. An interrupted save leaves the previous revision intact. The node saves private `local://` notes and large tool outputs from this run's `sessions/<run>/local/` directory only. It checks the names, lengths, hashes and contents before confirming restoration. Links, executable files, hidden paths, non-text data and detected secrets stop the save. Working files, session files and the journal share a 32 MiB limit. It also checks the complete JSON report against 64 MiB after Base64 encoding and escaping. Exceeding either limit stops the run with a save error. A replacement run gets the task's progress and acts through its brief. Only a new claim of the same unfinished run receives the saved journal.

An empty node restores the saved files and deletions. A node with a local copy compares it with the saved revision. Both check the journal and workspace before acknowledging the revision and digest in an empty activity batch. The core requires that acknowledgement from the current claim before it relays another model request or accepts a successful report. A missing or inconsistent pair stops the run with a recorded cause.

The run journal records session lines and replacements, with the same lifetime as the task folder. A line that contains a known secret fails before the write. The journal also keeps the request ID of each unacknowledged usage report. Delivery retries keep the same ID, even after a restart. Two separate calls with the same time and token counts get different IDs. The node opens its engine with `request_ids: true`, so the ID is the one the engine sent the HTTP request under; a frame without one gets an ID from the node. The model relay keeps each request under that ID in `goals.runs.requests` from before it is sent until its report is recorded. A wait for a usage limit keeps them, since the next claim still reports them. After the run ended, its claim is refused as before, and the core settles what is left within ten seconds: one failed ledger row for a request it saw go out, none for one it did not. It saw a request go out when the connection was open and the note of that was stored; the body leaves only after that, so a request without the note never reached the gateway, whenever the core stopped. The note does not show that the gateway received the request: a core that stops right after it leaves a failed row for one the gateway may not have. When the note cannot be stored, the request is not sent. A request whose answer the gateway ended (an event with data, then `data: [DONE]`) but which got no report, since the cancel cut it off or the caller is an external agent that sends none, is an answered row instead. Such a row keeps the last `usage` object with a count or a cost the gateway gave in that answer (lina#2038): its token counts, cache and reasoning counts and cost, and nothing else of the object. A number below zero or above 2^53 - 1 is left out. With none, or one over 16 KiB, it has no token count, and the sums count it as unmeasured. A failed row keeps that usage too when it is the request's total: it came in an event with an empty `choices` list, or with or after a `finish_reason`, or the stream closed with `data:[DONE]`, written without the space. Any other count is one of the answer so far, and the failed row leaves it out. A report always comes before what the relay read: it writes the request's one row and takes the relay's note off, and a note that comes after it is dropped. Either row keeps the model id the answer's first event named, read as the engine reads it, and none when no event named one. A request the relay still streams is written once the relay has kept what it saw of it. An answer with no closing event cannot be told from one that broke off, so it stays a failed row; so does a stream of the closing event alone. One not seen to go out stays in `goals.runs.requests` of the run, for as long as that row is kept; each stop of a core can add the requests the run then has open.

When the node receives a stop, it sends a `stop` frame. It waits for the engine to settle or reach its deadline and reaps the process group before it reports the end.

## Parts of a worker run, by kind of work

A lead can assign a part to a worker by naming its kind in a task item. The code kit supplies the `code` agent. `goals::assign::agents` supplies `research` and `browser` from `agents/prompts/workers/`. Given a set of routes, `assign::bind` adds each kind's model and optional fallback and appends the shared result format once. `assign::models` lists the model IDs the session must offer.

The lead checks the result and proof against the task's acceptance criteria. A failed check or low confidence allows one more attempt on the lead's model. A part whose model is not served, or keeps failing for a moment, moves to its kind's fallback once; a quota, a refused sign-in or a refusal of the content moves it nowhere ([Parts](engine.md#parts)).

The node opens its engine with `worker_activity: true`. The core decodes each `subagent`, `subagent_progress` and `retry` frame, and the node keeps it as a `subagent` or `retry` row of the run's activity (a `subagent_progress` of a part it saw start is another `start` row of it, on the model the part asks now): which model did each part, and each move to the fallback or to the lead's model with its reason. Token counts are recorded there and decide nothing. A conversation or goal turn of the core opens without it and gets neither frame. Binding each kind to a row of the model selection table, giving a part a finite time budget from `open` (today a LINA session sets none), and adding code cell guidance (#163) remain part of #166.
