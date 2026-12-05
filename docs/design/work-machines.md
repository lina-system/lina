# Work machines: what a machine has, what a task needs, and batch GPU work

Design for lina#1579. An install of LINA has three roles: the core, storage (lina#1578) and work machines. Nothing in
the product names a machine. A work machine says what it has, a task says what it needs, and the core hands a run only
to a machine that has it. Builds 1, 2, 3, 5, 6, 7, 8 and 9 are built, and the devices read shows the facts build 1 stores
and each offered GPU. Each later section changes in the pull request that builds it.

Where dev stands ([runner.md](../core/runner.md), [`runner.yaml`](../api/runner.yaml)):

- A work machine joins with its code alone. Every poll names its free slots, its free GPUs as `free_gpus` (build 7),
  the tools that passed their proof run, and its `facts`: `os`, `arch`, `cpus`, `memory`, `slots`, `steady` and
  `fast_link` (build 1), `permissions` (build 2), and `gpus` and `gpu_slots` (build 3).
- `run_claim` (`crates/lina-core/src/work/run.rs`) gives a machine the oldest queued run whose tool it named and whose
  task's needs its facts meet, a batch GPU run only with a free GPU that fits (build 7). An ordinary run takes one slot,
  a batch GPU run holds `gpu_slots`.
- `plan` takes `needs` on a task. `os`, `memory`, `permissions`, `steady` and `fast_link` (build 5) and `gpu_memory`
  (build 7) are matched in `run_claim`, `run_take` and `no_machine`. The `plan` tool's schema does not offer
  `gpu_memory`; a skill's `needs:` may name it. `joined` is `own` joined with the `needs:` of the task's skills, and a
  poll joins a queued run's task again when the skills folder changed (build 6). A tool row may carry needs and its own
  proof, the row's needs are joined into the task's, and such a tool takes only the runs that name it (build 8).
  `transcribe` is the shipped row with needs (build 9): `gpu_memory` 8000, `steady` and its own proof. The
  `no_machine` rule does not read rows.
- The core stores, for a machine, its name, its keeper, its tools and its facts (`work.machines.facts`, with a
  `machine` event when they change). `GET /api/lina/devices` shows `os`, `arch`, `cpus`, `memory`, `steady` and
  `fast_link` from the last poll, null before that poll, the slots as `cap`, and `gpus`, each with `busy` (build 7),
  empty before that poll. It does not show `permissions` yet; that is a later build.

Three rules hold through the whole document:

- **One place for each fact.** A machine's facts are one object, sent whole with every poll. A task's needs are one
  column, joined when the task is planned and again when its skills change. The match reads those two and nothing
  else.
- **The machine counts what is free, the core chooses the run.** The runner already counts its free slots, and the
  core trusts the number. Free GPUs work the same way.
- **A batch GPU run is a run whose task needs a GPU.** No second kind of run, no second queue.

## What a machine reports

Every poll carries one new object, `facts`. The join trades the code for the token and nothing else: `room` leaves
`JoinRequest`.

```json
{
  "os": "linux",
  "arch": "x86_64",
  "cpus": 32,
  "memory": 128000,
  "gpus": [{"index": 0, "memory": 24000}, {"index": 1, "memory": 48000}],
  "permissions": [],
  "slots": 4,
  "gpu_slots": 2,
  "steady": true,
  "fast_link": true
}
```

| Field | Meaning | Who says it | When it is read |
| --- | --- | --- | --- |
| `os` | `linux` or `macos` | the runner | at start |
| `arch` | `x86_64` or `aarch64` | the runner | at start |
| `cpus` | logical processors | the runner | at start |
| `memory` | the machine's memory, in MiB | the runner | at start |
| `gpus` | each offered GPU: its `index` on the machine and its `memory` in MiB | the runner reads them; the person chooses which are offered | before every poll |
| `permissions` | the names of the grants that hold now for the program that uses them | the runner asks that program; the person grants them in the operating system | before every poll |
| `slots` | the runs the machine drives at once | the person, `--room <n>` at join, 2 by default (as today) | at start |
| `gpu_slots` | the slots a batch GPU run holds ([Slots and a GPU](#slots-and-a-gpu)) | the person, `--gpu-slots <n>` at join, 1 by default | at start |
| `steady` | false when the machine may go away or restart without warning | the person, `--unsteady` at join; true by default | at start |
| `fast_link` | false when the machine's link is slow | the person, `--slow-link` at join; true by default | at start |

`tools` and `failing` stay beside `facts` as they are today.

**What the runner reads.** The runner reads everything it can read, so the person types as little as possible and a
fact cannot be wrong by a typing mistake.

- `os` and `arch` are the runner's own build target. LINA does not target Windows as a work machine's operating
  system, and Linux that runs inside a Windows PC is `linux`. `cpus` and `memory` come from the operating system.
- A GPU is described by its memory and nothing else. The runner reads each GPU's memory from the operating system,
  and from the driver's own query program where the operating system does not say. A GPU that shares the machine's
  memory is reported with the machine's memory. A GPU whose memory cannot be read is left out, and the runner's log
  says so: a task that needs so much memory must not land on a GPU nobody measured.
- The first permissions are the two macOS grants `screen_recording` and `accessibility`, under the names the Python
  tree already uses. A grant belongs to one program, and the runner's own grants decide nothing here: the screen is
  read and driven by the screen driver that LINA Helper runs, which inherits the helper's grants
  (`helper/macos/docs/fleet.md`). So the runner asks that driver for its permission status, as
  `tools/computer_use/permissions.py` does, and reports a grant only when the driver says it holds. A machine with no
  driver, or with one that does not answer, reports neither grant. Every later permission is read the same way: from
  the program that uses it, never from the runner's own process. On another operating system the list is empty.

**What the person sets at join.** Five things, kept in `state.json` on the machine. `--room <n>` and `--gpu-slots <n>`
are the two slot counts. `--gpu <indexes>|none` says which GPUs the machine offers to batch runs (all of them by
default). A GPU that an always-on service uses is not offered: it is offered whole or not at all, because the core
cannot see how much of it a service holds. `--unsteady` and `--slow-link` are two marks: the machine may go away or
restart without warning, and its link is slow. The runner reads neither, because a machine cannot know that it will go
away, and a link measured once says little. The machine's name and its keeper are set on the core by `lina-core
machine invite`, as today. To change a set value, the person changes `state.json` and starts the runner again; no
second join.

**How a change is noticed.** The runner reads `gpus` and `permissions` again before every poll and sends `facts`
whole. The core compares them with the row. When they differ it stores the new object in `work.machines.facts` and
appends one `work` event of kind `machine`. So a GPU added or a permission withdrawn reaches the core within one
poll, a third of the lease. From that poll on, a queued run that needs what is gone no longer matches this machine. A
run already running is left alone and ends as it ends. Sending the whole object every time costs a few hundred bytes
and leaves no second path to keep in step: a core restored from a backup is right again after one poll.

`work.machines.room` goes. Its two readers, the devices read and `no_machine`, read `facts.slots`. Today `room` is
written at join only, so the core's copy and the runner's own count can part.

**What the person sees.** `GET /api/lina/devices` ([`board-client.yaml`](../api/board-client.yaml)) gains, for each
machine, `os`, `arch`, `cpus`, `memory`, `steady`, `fast_link`, `permissions` and `gpus`, each GPU with its `memory`
and `busy` (a batch run holds it). `cap` stays the slot count. The `machine` event makes the app's read follow a
change. A changed fact raises no to-do: a machine without a GPU or a grant is not a fault. A failing tool raises none
either: the core keeps it as the machine's data, and the devices read shows it ([runner.md](../core/runner.md)). What
the person sees of a run that waits for a fact is `no_machine` ([What a task needs](#what-a-task-needs)).

## What a task needs

A task's needs are one object of six keys, each of which may be left out.

```yaml
needs:
  os: macos
  gpu_memory: 24000
  permissions: [screen_recording]
```

| Need | Meaning | A machine has it when |
| --- | --- | --- |
| `os` | `linux` or `macos` | `facts.os` is equal |
| `memory` | the machine has at least this much memory, in MiB | `facts.memory` is at least that |
| `gpu_memory` | the run holds one GPU with at least this much memory, in MiB | one of its free GPUs has that much ([Slots and a GPU](#slots-and-a-gpu)) |
| `permissions` | names of grants | `facts.permissions` holds every one |
| `steady` | `true`: the machine does not go away or restart without warning; for a run of hours | `facts.steady` is true |
| `fast_link` | `true`: the machine's link is fast; for work that moves large files | `facts.fast_link` is true |

These six are the first cut. Processors are reported and shown, and no need reads them yet. A task with none of
`memory`, `steady` and `fast_link` goes to any machine, so short work reaches a machine that is not steady like any
other. Holding a run back for a better machine while a lesser one is free is not built: these hard needs stand in for
a preference.

**Who writes a need.** Each of the three may, because each knows a different thing, and each writes it once:

- **The tool's row** says what the program always needs. A GPU tool's row carries the least `gpu_memory` it runs with,
  and `steady` ([Proof for a GPU tool](#proof-for-a-gpu-tool)).
- **A skill** says what its way of working needs, as `needs:` in its frontmatter, beside `roles`. A skill that
  drives the screen needs `screen_recording`.
- **The agent that plans the task** says what this one task needs, as `needs` on a task of the `plan` tool. "Build
  it on macOS" is `os: macos`.

The core joins them when the task is planned: the tool's row, the frontmatter of the task's skills and of the skills
those call, and the agent's own. The strictest wins: the largest `memory` and the largest `gpu_memory`, every
permission, `steady` and `fast_link` when any source names them, and one `os`. Two sources that name different `os`
values refuse the plan, and so does a need or a value the core does not know; the refusal names the source. A task the
core or an agent does itself (`tool: subagent`, or a doer) takes no needs, and `plan` refuses them, as it refuses
skills on a subagent's task.

Three writers and one join is the reason. The agent cannot be trusted to copy a program's memory need from a skill it
may not have read, and a skill cannot know that one task must run on macOS.

**One column.** The task keeps its needs in one new column, `work.tasks.needs`, empty by default. It holds two things:
`own`, the agent's own needs as planned, and `joined`, the result of the join, with `skills`, the version of the
core's skills folder the join read. That is the one version a claim's answer already carries. The match and the
`no_machine` reading read `joined` and nothing else, so both read one place. `own` is kept apart inside the column
because it is the one source of the join that is written nowhere else: the tool's row and the skills can be read
again, and what the agent asked for cannot be taken back out of a joined result.

```json
{
  "own": {"os": "macos"},
  "joined": {"os": "macos", "gpu_memory": 24000, "permissions": ["screen_recording"]},
  "skills": "5d0c1f6a9b3e7284"
}
```

**A skill that changes while a run waits.** A skill that gains a need is an ordinary edit, and the core follows it by
itself. Before a queued run is matched, the core compares the version of its skills folder with `skills` on the run's
task. When they differ, it joins the task's needs again, from `own`, the tool's row and the skills as they are now:
the same join, with the same refusals. It writes the new `joined` and the new version on the task, and matches on
that. So the run waits for a machine that fits, or reads `no_machine`. No run ends and no agent is woken for it. A run
is claimed from the queue only on needs joined at the version of the skills' files it is given. A silent run that
another machine takes is not joined again: `run_take` matches the needs its task holds.

Only a join that is refused then ends the run: two sources that now name different `os` values, or a need or a value
the core does not know. The queued run ends `unverified` with cause `skills: ...`, which names the skill and the need,
and waits for the goal's agent, as a run whose skill is missing does today.

**The match.** `run_claim` keeps its conditions and adds the `joined` needs of the run's task, read against the
`facts` of the same poll: `os` equal, `memory` at least the need, every permission held, `steady` and `fast_link` true
where the task needs them, and for `gpu_memory` a free GPU that fits.

**A run no joined machine can take.** It stays queued. Nothing ends it, shrinks its need or hands it to a machine
that lacks it. The `no_machine` field of the item read ([`work-client.yaml`](../api/work-client.yaml), lina#1556) is
true for it: its rule gains the same six needs beside the tool. For `gpu_memory` it asks whether a joined machine
offers a GPU that large, busy or not. So a run that waits in line for a busy GPU reads as queued, and only a run that
no machine could ever take reads as `no_machine`. When a machine that has the needs joins, or a fact changes, its
next poll takes the run. The base rule also counts a joined machine that stopped polling; this design leaves that as
it is.

## Slots and a GPU

A run whose task has `gpu_memory` is a batch GPU run. Nothing else marks it.

- **The poll says which GPUs are free.** `PollRequest` gains `free_gpus`, the indexes of the offered GPUs that are
  free. A GPU is free when the runner holds no run on it, proves no tool on it, the drive of the run given it has
  ended, and no process of the process group that run's tool led is still alive. The runner holds a run until its end
  report is in, as today. The core trusts `free_gpus` as it trusts `room`: only the runner knows whether a process is
  still on the GPU.
- **One batch run per GPU.** The claim gives a batch run the smallest free GPU that fits, so a large GPU is not spent
  on a small job. It writes the GPU's index on the run (`work.runs.gpu`) and in the answer (`Given.gpu`). The runner
  starts the tool so that it sees that GPU only. A run takes one GPU, never two.
- **In the order queued.** The claim still gives the oldest queued run the machine can take now. A batch run whose
  GPU is busy cannot be taken, so the machine is handed the next ordinary run and the batch run keeps its place. When
  a GPU that fits comes free, the oldest batch run that fits it goes first. A run waits for any machine's GPU that
  fits, not for one named machine.
- **The slots it holds.** While it runs, a batch GPU run holds `gpu_slots` of its machine's slots. The runner's free
  slots are `slots`, less one for each ordinary run it holds, less `gpu_slots` for each batch run it holds, and never
  below 0.
- **It starts on one free slot.** A batch run is claimed when a GPU that fits is free and the machine has one free
  slot. Runs already going are not stopped; the machine is handed no further run until its free slots are above 0.
  Waiting for `gpu_slots` free slots would let ordinary runs, which need one, pass the batch run for ever.

**The number is the machine's.** What a GPU job costs the rest of a machine depends on that machine: its processors,
its memory, its heat. The person who joined the machine knows that; the author of a task does not know which machine
will take it. So `gpu_slots` is a fact of the machine, set at join, and no need. It is 1 by default: a batch run then
counts as any run does, and the machine is handed one run fewer. It may be set up to `slots`, which hands the
machine nothing else while a GPU works.

## A long run

**The lease.** A run of hours is held as a run of minutes is: by its claim and the lease, 90 seconds by default,
renewed by every poll at a third of the lease. The lease measures how long the machine has been silent, not how long
the run is, so nothing in it grows with the run.

**Away from the core.** What happens when the machine cannot reach the core is the rule of lina#1578,
[storage-by-address.md](storage-by-address.md#away-from-the-core): how long the run is held, what becomes of a
result handed in late, and which result stands. This design does not decide it again. A run of hours needs four
things on top of it:

- **Its GPU stays taken until the runner says it is free.** A machine that comes back still driving its batch run, or
  still holding a result it has not handed in, leaves that GPU out of `free_gpus`. So the core hands that GPU no
  second run, whatever its own rows say, and the machine is never handed the same work again while the first result
  is on its way.
- **The time limit stays the machine's.** `lina-runner run --wall` ends a run after 12 hours by default, with cause
  `timeout`. Work that is longer is planned as several tasks, or the person raises the limit on that machine.
- **It starts on a steady machine.** A task of hours states `steady`, and a GPU tool's row states it for every run of
  that tool. So such a run never starts on a machine that may restart under it.
- **No progress is promised.** A batch run that is lost or stopped starts again from the beginning, unless its
  program keeps its own progress in the task's folder, which the machine keeps between runs as lina#1578 decides.

The files of such work go between the work machine and the large-file store directly, as lina#1578 decides. Nothing
here adds to that.

**A stop.** When the person stops the goal or drops the task, the core cancels the run and the next poll lists it
under `stop`. The runner then does what it does today: it sends the tool's process group a request to end, waits 5
seconds, kills it, and sends no end report and no file. The work of that run is lost, however long it ran: a stop is
the person's word, and a program that wants to keep progress writes it as it goes. The run's slots are free at once.
Its GPU is free only when the process group is gone, so the next batch run never starts beside the last one's
memory. A stop that reaches a machine because its lease ran out while it was away is the case of lina#1578.

## Proof for a GPU tool

The proof run of tool upkeep is not enough, so a GPU tool has its own short proof.

Today's proof asks a coding tool to run one shell command and checks the file it wrote. A program that generates or
transcribes does not run commands from a brief, so that proof cannot pass. And what breaks such a program is its
driver, its GPU memory and its model files, which only a real job on the GPU shows.

A GPU tool is a row of the runner's tool table (`crates/lina-core/src/runner_tools.rs`) with three more
things:

- **Its needs.** At least `gpu_memory`, the least it runs with, and `steady`, because its runs are long. The core
  reads the same table when a task is planned, so the row's needs are on every task that names the tool.
- **Its own proof.** The row gives the brief of the smallest real job the program has, and the name of the file that
  job must leave. The proof passes when the program ends with code 0 within the proof's 5 minutes and the file is
  there and not empty. Everything else is upkeep as it is: the same clock (never proven at this version, a new
  version, once a day), the same `tools` and `failing` in the poll, the same data kept for a failing tool. Model files are
  part of installing the program; a proof that has to fetch them fails on time and says so.
- **Its GPU.** The proof runs on a free GPU that fits the row's need and holds it, so that GPU is not in
  `free_gpus` meanwhile. A proof that is due waits for one. On a machine with no GPU that fits, the runner does not
  prove the tool and reports it neither as passing nor as failing: the machine keeps no failure for a program it
  was never going to run.

A tool whose row has needs takes only the runs that name it. Today a run that names no tool is given the machine's
first tool. That becomes its first tool whose row has no needs, and a machine with no such tool is handed no such
run, so a machine that only does GPU work is never handed a coding brief.

A GPU program that a coding tool starts from a skill needs none of this. Its run holds a GPU because the skill's
needs say so, and it is proven only as far as the coding tool is.

## Always-on services

Speech to text today, and speech and embeddings later, are always-on services. To the product each one is an address
behind the model transport (`crates/lina-core/src/model`, which sends every model call to `MAGPIE_BASE_URL`). A part
of the core that wants a transcription asks the transport, as it asks for a completion, and which address answers is
set there and nowhere else. Where a service runs is the install's matter. No table, contract or setting of the work
record knows a service, and a service is no work machine, takes no slot and joins no queue. When a service runs on a
machine that is also a work machine, the person leaves its GPU out of `--gpu`, and that is the only place the two
meet.

## More than one address

A machine reaches the core and each part of storage by the address set on that machine, so machines on one network
use the near one. The core's address is already the machine's own: `core` in its `state.json`, given at join. For
storage the rule is that the core names the thing and the machine's own setting says where it is: a repository by
its name, an object by its key. Where the core must hand out a whole address, as with the signed address of a large
file (lina#1578), the machine first says which of the store's addresses it uses, because a signed address is made
for one address. Nothing identifies a machine by the address it comes from or the address it uses; the machine
token does. Nothing is built for this now: an install with one address for each part works as it is.

## Build issues

Each is one pull request and changes `docs/core` and the contract it touches in the same pull request.

| # | Issue | What it builds | Size | Depends on |
| --- | --- | --- | --- | --- |
| 1 | `feat(runner): a machine says what it has in every poll` | `facts` in the poll with `os`, `arch`, `cpus`, `memory`, `slots` and the two marks `steady` and `fast_link`, set at join with `--unsteady` and `--slow-link`; `work.machines.facts`, stored and followed by a `machine` event when it changes; `room` leaves the join and the table | M | none |
| 2 | `feat(runner): a machine reports the permissions granted on it` | `permissions`, read before every poll; the two macOS grants, asked of the screen driver and not read from the runner's own process | S | 1 |
| 3 | `feat(runner): a machine reports the GPUs it offers` | `gpus` with their memory, read before every poll; `--gpu` and `--gpu-slots` at join | M | 1 |
| 4 | `feat(board): the devices read shows a machine's facts` | the new fields of `GET /api/lina/devices`, all but `busy` | S | 1 |
| 5 | `feat(work): a task says what it needs` | `work.tasks.needs` with `own` and `joined`; `needs` on `plan` with its refusals; `os`, `memory`, `permissions`, `steady` and `fast_link` matched in `run_claim` and in `no_machine` | M | 1 |
| 6 | `feat(skills): a skill says what it needs` | `needs:` in a skill's frontmatter, joined into the task's needs when it is planned; the skills folder's version kept beside `joined`; a queued run whose version differs is joined again before the match, and ends `unverified` only when that join is refused | M | 5 |
| 7 | `feat(work): a batch run waits for a GPU` | `gpu_memory` matched; `free_gpus`, `work.runs.gpu`, `Given.gpu`; the slots a batch run holds; a GPU free only when its processes are gone; `busy` in the devices read | M | 3, 5 |
| 8 | `feat(runner): a tool row with needs and its own proof` | the tool table read by the core; a row's needs joined into the task's; such a tool taken only by name; its own proof, holding a GPU | M | 7 |
| 9 | `feat(runner): the first GPU tool` | one outside program gets its row and its proof job | S | 8 |

The first GPU tool should be bulk transcription. Its result is text, so it does not wait for the large-file store,
and speech to text already runs as a service, so there is something to check its output against. A tool whose
results are large (images, video) also depends on build 1 of lina#1578. The long run adds no issue of its own: the
rule for a GPU that stays taken is part of issue 7, and the rule for a machine away from the core is build 2 of
lina#1578.

## From the Python tree

| | What | Where |
| --- | --- | --- |
| Carry over | Reading the operating system, the architecture, the processors and the memory from the system itself, with no program started | `hermes_platform/host/facts.py` |
| Carry over | The two macOS grants, their names, and asking the screen driver whether they hold | `tools/computer_use/permissions.py` |
| Carry over | A slot count for each machine, set by the person | `hermes_cli/worker/settings.py` (`cap`) |
| Improve | A GPU is known by its maker's class, with no memory and no count. Here it is its memory, one entry for each GPU | `hermes_platform/host/facts.py` (`gpu_class`) |
| Improve | A GPU that cannot be read passes the check. Here it is not reported, so it matches nothing | `hermes_platform/resolver/availability.py` |
| Improve | A machine's hello says its tools and its platform, with no GPU, memory or grant. `facts` says all of them | `hermes_cli/worker/protocol.py` |
| Drop | Asking every machine at once and scoring them by load, a `fast` mark, a tier, a floor of free memory and a cooling-off time. Machines pull, and the oldest run that fits wins; a task that needs memory, a steady machine or a fast link says so | `hermes_cli/worker/bidding.py` |
| Drop | Three separate gates on a skill (`platforms`, `environments`, `requires_apps`) and a `requires` block that only MCP servers use. One `needs` replaces them | `agent/skill_utils.py`, `hermes_platform/declaration.py` |
