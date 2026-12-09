# The runner protocol

A work machine's runner asks the core for work over [`docs/api/runner.yaml`](../api/runner.yaml), under
`/api/lina/runner`. Every request but the join carries the machine token as `Authorization: Bearer <token>`, not the
app's session token. The token of a machine that is removed or never joined is answered `401 unauthorized`.

To join a machine, `lina-core machine invite <name> --keeper <agent> --core <url>`, run with `LINA_STORE_DSN`, prints
the command to run on it: `lina-runner join <url> <code>`. The code is valid for 10 minutes and works once; `POST /join`
trades it for the machine token and nothing else. A code that is unknown, used or past its time is answered
`401 bad_code`. The core keeps only the sha256 of the code and of the token. Each poll records the tools the machine
names and the time it was seen.

Each poll also carries `facts`, what the machine has ([work-machines.md](../design/work-machines.md#what-a-machine-reports)):
`os` (`linux` or `macos`), `arch`, `cpus`, `memory` in MiB, `slots`, the marks `steady` and `fast_link`,
`permissions`, `gpus`, `gpu_slots`, `unconfined` and `user_setup`. `unconfined` names the tools the machine runs without their
sandbox (see the tools below), and is absent when every tool runs confined. `permissions` names `screen_recording` and `accessibility` only when the screen
driver says the grant holds. The runner asks the driver before every poll. No driver, a driver that does not answer, or
any operating system but macOS, leaves the list empty. The runner does not read these grants from its own process.

`gpus` names each offered GPU by its `index` and its `memory` in MiB. The runner reads them before every poll. On Linux
it asks `nvidia-smi` for each GPU's index and total memory and waits at most 10 seconds; no `nvidia-smi`, or no answer,
leaves the list empty. Apple silicon (macOS on `aarch64`) is one GPU, index 0, with the machine's memory, which it
shares. Other GPUs, such as AMD and Intel, are not read yet. Only the offered indexes are kept. An offered GPU whose
memory cannot be read is left out, and the runner logs `GPU <index> is left out: its memory could not be read`.
`gpu_slots` is the slots a batch GPU run holds. A poll without `gpus` means none, and one without `gpu_slots` reads
as 1.

When `facts` differ from `work.machines.facts`, the core stores them and appends one `work` event of kind `machine`, so
the devices read follows. The devices read shows `os`, `arch`, `cpus`, `memory`, `steady` and `fast_link` from that
object, null before the first poll, `unconfined`, empty then and whenever no tool runs unconfined, and `userSetup`,
empty then and whenever no proved tool still reads the machine user's own files, and `gpus`, each offered GPU as
`{index, memory, busy}`, empty before the first poll; `busy` is true while a `running` run of that machine has that GPU.
It does not show `permissions` yet. Its `cap` and the `no_machine` rule read `slots` there, 0 before the first poll.

Each poll also names in `failing` the tools that failed their proof run, each with `kind`, `exit_code` and `tail`
([`runner.yaml`](../api/runner.yaml)). The core rebuilds `work.machines.failing` from that list:
`{"<tool>": {"kind", "exit_code", "tail", "since"}}`, `since` in epoch seconds. A tool keeps its `since` while it stays
failing, of any kind. It leaves the object when it passes or the poll no longer names it. When the object changes, the
core appends one `work` event of kind `machine`. The devices read shows each failing tool with this data
([devices.md](devices.md)). A failing tool opens no to-do. Tools that were working on that machine and then stop
write one notice for the poll to the machine's keeper ([notices.md](notices.md)). A tool whose binary is gone, or
whose `--version` ends with 126 or 127 (the
shell's codes for a command it cannot run, as a shim left on the `PATH` gives once its tool is removed: 127 on Linux,
126 from the bash of macOS), is not on the
machine: the poll names it in neither list.

A task may say what it needs from a machine ([goal.md](goal.md)). The claim and the `no_machine` rule both read
`machine_can_take` (`crates/lina-core/src/work/run.rs`), which matches the task's joined needs against these facts with
`work.machine_has` ([work.md](work.md)). A run no machine has the needs for stays queued.

A run whose task's joined needs have `gpu_memory` is a batch GPU run. For the `no_machine` rule a machine has that need
when it offers a GPU that large, busy or not. `run_claim` and `run_take` also ask for a free one. Of the GPUs the poll
names in `free_gpus`, the claim gives the run the smallest that fits, writes its index on `work.runs.gpu` and sends it
in the answer as `gpu`. A run holds one GPU. A batch run with no free GPU that fits keeps its place in the queue, and
the machine is handed the next ordinary run. A batch run starts on one free slot and holds `gpu_slots` of its machine's
slots. The runner's `room` is `slots`, less 1 for each ordinary run it holds, less `gpu_slots` for each batch run it
holds, and never below 0.

A GPU is free when the runner holds no run on it, the drive of the run given it has ended, and no process of the process
group its tool led is still alive. The runner holds a run until its end report is in. A stopped run's slots are free at
once, its GPU only when that group is gone. The core trusts `free_gpus` as it trusts `room` and leaves no GPU out
because of its own rows. So a machine that comes back still driving a batch run, or still holding a result it has not
handed in, keeps that GPU out of `free_gpus`, and the core hands it no second run. A poll without `free_gpus` gets no
batch run.

A row of the tool table (`crates/lina-core/src/runner_tools.rs`) may carry `needs`, with the same keys as a task's,
and a proof of its own. `plan` joins the row of the tool a task names into the task's needs, and the poll's join again
does the same, so a GPU program's least `gpu_memory` and `steady` are on every task that names it. A tool whose row has
needs takes only the runs that name it: a run that names no tool is given the first tool of the poll whose row has no
needs, and a machine with no such tool is not handed it. `machine_can_take` reads the same rows. A run that names no
tool counts only a machine that offers a proven tool whose row has no needs, so it reads `no_machine` while only a
machine with GPU tools is joined. A run that names a tool counts only a machine that offers it and whose facts meet
the task's needs with that row's needs joined in. `transcribe` is the shipped row with needs.
Its binary `transcribe` is on `PATH`, started with no arguments and the brief on standard input. It needs `gpu_memory`
8000 and `steady`. Its proof brief is `Transcribe the sample this install ships, and write the text to transcript.txt.`
and the file is `transcript.txt`. The sample and the model files are part of installing the program. It answers
`--version` and `update` as the coding tools do.

A row's own proof is the brief of the program's smallest real job and the file it must leave. It passes when the
program ends with code 0 within the proof's 5 minutes and that file is in the proof folder and not empty; otherwise it
fails with `timeout` or `no_token`. The clock, the version check, the update and what the poll reports are the coding
tools' own. A row with `gpu_memory` is proved on a free offered GPU with at least that memory, the smallest that fits,
started with `CUDA_DEVICE_ORDER=PCI_BUS_ID` and `CUDA_VISIBLE_DEVICES=<index>`, and that GPU is left out of
`free_gpus` while the proof runs. A proof that is due waits for such a GPU. On a machine whose offered GPUs are all
smaller, the runner never proves the tool, and the poll names it in neither `tools` nor `failing`.

- `POST /poll` renews the lease of every claim the runner sends and lists under `stop` each one that no longer holds
  its run. When the runner has a free slot and names a tool, it hands out at most one queued run under a new claim,
  only one whose task's joined needs the facts of this same poll meet, a batch run only with a GPU of this poll's
  `free_gpus` that fits. A renewal moves no state and appends no event.
  Under `notes` it hands out the notes the goal session left for the runs it renewed (`run_note`, [goal.md](goal.md)),
  each once, from `work.run_notes`. The runner writes each to its run's tool as a user message on standard input, and
  the tool takes it at its next step, so a note cuts no tool call and the run keeps its claim. Only a tool whose row
  has `notes` takes one: claude, started with `--input-format stream-json --output-format stream-json --verbose`, gets
  its brief as the first message, and the runner closes its input at the first `result` event. A note that comes after
  that is logged in `log.txt` as not handed. A tool that cannot take a message while it runs gets no note.
- `POST /runs/{run}/end` moves a `running` run to `checking` with the end report, only under its claim. A claim that
  does not hold the run is answered `409 stale_claim`, and no row and no event changes. A report with `limit_until`
  says the tool stopped on its usage limit: the run goes back to `queued` instead, the same row and attempt, not
  before that time and with cause `usage limit`, and it is not verified ([goal.md](goal.md#a-usage-limit)). A report
  with `leak` says the runner found a value of the run's secrets in what it was about to send: the run ends
  `unverified` with cause `secrets: the value of "<title>" was in <file>`, nothing is verified, and it waits for the
  goal's agent. It is answered `204`, and a stale claim still `409 stale_claim`.
- `POST /runs/{run}/large-artifacts/{name}` records a file over 8 MiB of a `running` run under its claim, with the
  file's sha256 and size. It answers `202` with a signed PUT of the large-file store when the store does not hold the
  object, and `204` once it does and the row is written ([verify.md](verify.md#files)). It refuses a size of 8 MiB or
  less with `422 small_file`, a size over 5 GiB with `413 too_large`, and an unreachable store with
  `502 large_files_error`.
- `GET /large-files/{sha256}` answers a signed GET of that object in the store's first bucket, never `brain`, signed
  for `--large-files` (not `--large-files-app`) for one hour. It needs no claim, since a download changes no run.

On a core with no large-file store both answer `503 large_files_off`.

The core's skills folder is `<LINA home>/skills`, at any depth, one folder per skill, named after it and holding
`SKILL.md`; the skills it calls are the list `metadata.hermes.related_skills` of that file's frontmatter. The claim's
answer carries the files of the task's skills and of the skills those call, with one version of the whole folder. A run
is given a skill only when the goal's agent's role may start it, by the same rule as the skills index
(`crates/lina-core/src/skills.rs`): no `roles` is every role, and `disable-model-invocation: true` is none. The
mark is read on the skill in this folder, the one the run is given. The role is `memory.agents.role` of the goal's
agent ([agents.md](agents.md)). When a named or called skill is not there,
or the role may not start it, the run ends `unverified` with cause `skills: ...` and waits for the goal's agent. The cause
names the skill. The runner writes each skill as `lina-<name>` under the tool's skills folder in `work/` (`work/skills/`
for a tool with none),
excludes it from the checkout and names it in the brief. Before it writes, the runner removes, in every tool's skills
folder, only the `lina-` folders it rendered itself (each holds a `.lina-runner` marker) and the checkout does not
track. It refuses a run whose skill collides with a folder that is left or that the checkout tracks. Nothing is written
outside the task's folder.

A skill's frontmatter may carry `needs:`, with the same keys as a task's needs ([goal.md](goal.md)). `plan` joins them
into the task's needs and keeps the folder's version as `skills` ([work.md](work.md)). A poll with a free slot and a
tool compares that version, before the match, with the folder as it is now. For each queued run whose task names skills
and holds another version, or none, it joins the task's needs again from `own` and the skills as they are now, and
writes them on the task, with a `task` work event when `joined` changed, so a client reads `no_machine` again. The run
it claims is given the skills of that same read of the folder. When the join is refused, or the skills cannot be given,
the queued run ends `unverified` with cause `skills: ...` and waits for the goal's agent. A refused join's cause names
the skill. A task that names no skills keeps no version and is never joined again. When the folder cannot be read, as
while a file of it is replaced, the poll claims no run whose task names skills, and a later poll reads it again.

The claim's answer also carries `secrets`: for each entry of the task's `secrets` ([work.md](work.md#a-tasks-secrets)),
in its order, its `item`, `env`, `file` and the value in base64, and an empty list for a task that names none. The core
reads the values from the vault after the claim's commit, so a slow backend holds no lock. The read has 20 seconds, well
under the runner's 5 minute wait for a poll's answer, and a read that takes longer counts as the backend away. Then,
under the claim, the core renews the run's lease and writes one row of the record for each value in one commit
([work.md](work.md#the-record-of-secret-uses)). A claim that no longer holds the run, cancelled or lost during the read,
gets nothing: the poll hands out no run and writes no row. When an entry cannot be read, the poll hands out no run
either. With secrets off or the backend away, the same run goes back to `queued`, not before 5 minutes later, with cause
`secrets: ...`. It is no new attempt, and a later poll tries it again. A missing item, two items of one title, a missing
field, or a value shorter than 8 characters ends the run `unverified` with cause `secrets: ...`, and it waits for the
goal's agent. The cause names the item, as `secrets: no item titled "<title>"` or `secrets: 2 items are titled
"<title>"`. An older core sends no `secrets`, which the runner reads as an empty list.

The runner hands a run its secrets (lina#1672, `crates/lina-core/src/bin/lina-runner/secrets.rs`). It sets each `env`
on the tool's process, on top of its own environment. For a `file` entry it writes the value to
`tasks/<task id>/secrets/<env>` with mode 0600, in a folder with mode 0700 beside `work/`, and sets the variable to
that file's absolute path. The brief, in `brief.md` and as the tool gets it, gains one line for each entry after the
skills' lines, names only: `<ENV> holds the item "<title>". Use it. Never print it and never write it to a file.`, and
for a `file` entry `<ENV> holds the path of a file that holds the item "<title>". Use it. Never print the file and never
copy it.` The tool's standard output and error go through one pipe to the runner, which writes them to `log.txt` with
each exact value replaced by `[secret <ENV>]` before a byte is written. A value of several lines is also masked line by
line, for each line of 8 characters or more. A run without secrets writes to `log.txt` directly. When the tool's
process group is gone (its exit, the wall time, a stop or a leak), the runner removes `tasks/<task id>/secrets/`, says
so in `log.txt` when it cannot, and then waits at most 5 seconds for the rest of the output to reach `log.txt`. A
runner that starts removes every `tasks/*/secrets` before its first poll, and stops when it cannot.

Nothing of a run with secrets leaves the machine before the runner searched it for each exact value. Before every
push, the periodic ones and the last, the runner resolves the task's branch to one commit, searches every git object
that commit has and origin's tips do not (commits, trees and blobs: `git rev-list --objects --ignore-missing <commit>
--stdin`, with the tips on standard input, into `git cat-file --batch`), and pushes exactly that commit as
`<commit>:refs/heads/<branch>`. The tips come from one `git ls-remote origin`, at the address the push goes to, in the
same copy of the checkout's git the push uses. A tip the machine does not hold leaves nothing out. Nothing under
`refs/remotes` is read for it, because the tool can write those refs in its checkout. When origin cannot be asked, the
push is not tried, and `log.txt` gets what git printed, then `lina-runner: the push was not made: it could not be
checked for the run's secrets: git ls-remote failed`. A run without secrets makes no `ls-remote`; a run with secrets
makes one for each push that has a commit to send. A
search that cannot run pushes nothing and says so in `log.txt`. Every git command of the runner runs with
`core.hooksPath=/dev/null`, so no hook the tool left in the checkout runs at a push or a fetch. A checked push runs with
`--no-follow-tags`, so no tag, which the search does not read, goes with it. The search and the push run in the
runner's own copy of the checkout's git (below), and with `GIT_NO_REPLACE_OBJECTS=1` and `GIT_GRAFT_FILE=/dev/null`, so
the search reads the objects a push sends and not what a replace ref or a grafts file of the checkout shows in their
place. Before the end report it searches the text of
`RESULT.md` the report would carry, and before each upload the file, whichever path it would take. It copies the file
to `tasks/<task id>/upload` with mode 0600, searches the bytes as it copies them, sends the copy on every try and
removes it, so a process the tool left running cannot write to what is sent after the search. A
value found is a leak: the runner pushes and uploads nothing more for the run, and a leak a push finds while the tool
runs stops the tool at once. The end report then carries `leak`, the item's title and what held the value:
`RESULT.md`; a file's name as `RESULT.md` gives it; for a push, a blob's path in the repository, `the message of commit
<first 12 hex digits of its id>` for a commit, or `a file name in <folder>` (`a file name` for the top folder) for a
tree. Its `result` and `limit_until` are null, and `log.txt` gets `the value of "<title>" was in <file>; nothing more of
the run leaves the machine`.

A run starts with the files of the tasks its task comes after (lina#1759). The claim's answer carries `after`: each file
of the last proven or accepted run of each task in the task's `after`, with that task's number, its name and its bytes.
A large file comes as its pointer ([verify.md](verify.md#files)), which the run fetches with `lina-runner fetch` as
below. The core reads the rows in the claim's transaction and the bytes after it commits, from the forge or from staging
as the app's read does; a staged copy the forge pass dropped in between is read from the commit its row names now. A
file it cannot read ends the run `unverified` with cause `after: the file <name> of task <n> was not read: ...`, and
reads that take more than 2 minutes end it with `after: the files were not read within 120 s`; either way the poll hands
out no run. The files are read before the secrets, so a run they end gets no secret and no row of a use. Once they are read, the core
checks the claim again in a short transaction, with secrets or without, and hands out no run whose claim no longer holds,
as one whose goal was stopped during the read. The runner
waits 5 minutes for a poll's answer, 30 seconds for any other call. The brief names each file and the task it came from
([goal.md](goal.md)). The runner writes each file to `work/after/<task>/<name>` with mode 0444, in a folder that holds
its `.lina-runner` marker and a `.gitignore` of `*`, so git never sees the folder while a checkout's own `after/` stays
in view. Before each run it removes `work/after/` only when the folder holds that marker and the checkout tracks nothing
in it. Any other `work/after/` is left as it is, and a run that has files for it fails its set-up with `the checkout
already holds after/`. A task handed to another agent, and the plain subagent's run, have no such files.

A runner holds a run by its claim and a lease. `lina-core serve --lease <seconds>` sets the lease, 90 by default.
A `running` run whose lease ran out is silent. Its row does not change, and its claim holds: the machine's next poll
renews the lease, and its uploads and end report are accepted.

For the hold after the lease ran out, no other machine may take the run. The hold is the larger of
`lina-core serve --hold <seconds>`, 1800 by default, and the time the run had been running when its lease ran out, and
never more than 12 hours. After the hold, a poll with room and the task's tool that gets no queued run may take it,
when its facts meet the task's needs and, for a batch run, a GPU of its `free_gpus` fits. The take does not join the
needs again: it matches the needs the task holds. In one commit the silent run is rejected with cause `lost` and the
task's next attempt runs under the poll's new claim.
The first machine's poll then lists the claim under `stop`, and its upload or end report is answered
`409 stale_claim`. No run is taken before one lease after the core started: the leases ran on while the core was down,
so a runner gets a whole lease to poll again.

Past `--hold`, the item read gives the run `silent_since`, the time of its machine's last poll. The person may then
cancel it with `POST /api/lina/runs/{run}/cancel` behind the owner-device gate. It answers `204`, moves the run to
`cancelled` with cause `lost` (which counts as no attempt of the task), and queues the next attempt in the same
transaction. A run that is not silent is answered `409 not_silent`.

A run with no machine, the plain subagent's, is not held. Every 10 seconds, first one lease after the core started,
the core rejects such a run whose lease ran out with cause `lost` and queues its task's next attempt, in one commit.

A runner that cannot reach the core lets the tool finish and keeps the result in the task's folder. It retries each
upload, then the end report, until the core answers. A large file's upload waits for the core too, because it needs a
signed address from the core. A runner that was restarted and no longer has its claim may take the run after the hold
and continue in the task's folder.

`lina-runner run <folder>` (`crates/lina-core/src/bin/lina-runner`) is the client on a work machine. It reads
`state.json` in the folder (`core`, `token`, `room`, `steady`, `fast_link`, `gpus`, `gpu_slots` and `unconfined`), polls at a third of the lease, and drives each run with its
tool in `tasks/<task id>/work`. It looks for the tools on its `PATH` only. It starts a batch run's tool with
`CUDA_DEVICE_ORDER=PCI_BUS_ID` and `CUDA_VISIBLE_DEVICES=<index>`, so the tool sees the run's GPU only, numbered as
`nvidia-smi` numbers it.

The tool table (`crates/lina-core/src/runner_tools.rs`) was checked on Linux with claude 2.1.332, codex-cli 0.172.0, cursor-agent 2026.11.30 and
2026.12.02, and agy 1.5.23 (lina#1636). Each tool runs without prompts. codex runs in its `workspace-write` sandbox,
cursor-agent with `--sandbox enabled`, and agy in `--mode auto` with `--sandbox`; each sandbox holds the tool's shell
to the task's folder. A machine that cannot start the sandbox of cursor-agent or agy (a kernel that refuses
unprivileged user namespaces, for example) is found by the tool's proof: the tool's own error says so, and the proof
fails with kind `sandbox` and that line as its `tail`, so the tool takes no run and opens no to-do. Only a machine whose `state.json` has `"unconfined": true`
proves such a tool again without its sandbox (cursor-agent `--force --sandbox disabled`, agy with
`{"toolPermission":"always-proceed"}` for that session alone), runs it so, and names it in `facts.unconfined`. The
runner holds such a run itself, its proof too (lina#388): it changes only its folder, the runner's task folders and
large-file store (a fetch it runs keeps a file there), the temporary folders and the tool's own state folders under the
home folder (`state` in the tool's row: `.cursor` and `.local/share/cursor-agent` for cursor-agent, `.gemini` for agy,
measured with a real run of each). On Linux Landlock holds it, on macOS a Seatbelt profile (`sandbox-exec`); a write
anywhere else, the person's home folder among them, is refused by the system. Where neither holds, the proof fails and
the tool takes no run. The runner changes no settings file of a tool.

A run reads none of the machine user's own instruction files, memory or settings where the tool has a switch for that:
only the brief, the task's folder and what the runner hands it (lina#1760). claude 2.1.332 starts with `--safe-mode`
(`claude --help`: CLAUDE.md and the rest of the user's customizations are off, auto-memory with them, and auth still
works; `--bare` is not used, because it never reads the sign-in). codex-cli 0.172.0 starts with `--ignore-rules`
(`codex exec --help`: execpolicy rules are not loaded) and still reads `$CODEX_HOME/config.toml` and
`$CODEX_HOME/AGENTS.md` (lina#1800). `--ignore-user-config` is not used: `config.toml` also says how the tool reaches its
model (`model_provider` and `[model_providers.*]`), and on a machine set up through a provider the proof with that flag
fails with `Failed to refresh token`, while without it the proof passes. No flag of that version skips `AGENTS.md`
while keeping that setup. cursor-agent 2026.12.02
and agy 1.5.20 document no such switch, and no version of aside was present to check. A tool whose row has no switch is
named in `facts.user_setup` once its proof passes. The devices read shows that list as `userSetup`. The core still
hands the tool a run, because the tool has no switch that keeps its sign-in, and the list is what the person sees.

A run does its work in the foreground of the one process the runner started (lina#1783). claude 2.1.332 also starts
with `--settings {"ultracode":false}` (`claude --help`: `--settings` loads settings for this run; `ultracode` is
standing workflow orchestration). `--safe-mode` leaves that key on when the machine user's settings have it, and a
workflow starts background agents that print mode stops after ten minutes, so the run ends with nothing written.
codex-cli 0.172.0 `exec`, cursor-agent 2026.12.02 `-p` and agy 1.5.20 `-p` already run as that one process; their help
at those versions shows no further switch, and no version of aside was present to check. Every run's rules say to do
the work in this process and start no background helper.

A run reads the public web with its tool's own search and page fetch, and nothing asks the person for it (lina#1696,
checked with the versions above): claude runs with `--allowedTools WebSearch,WebFetch`, codex with
`-c web_search="live"`, whose commands stay offline in the sandbox, and agy's search runs unasked in every mode. cursor-agent's
print mode allows its web search and fetch only with `--force`, which also lets commands leave the sandbox, so only an
unconfined cursor-agent run reads the web. The proof run needs no web, so a machine with no network still proves its
tools. Every run's rules say it may read the web, that each value it takes from there is given with its source and
the day it was read, and that a run which needs the web on a machine that cannot reach it stops with `result:
blocked` and `needs: web`. The run's cause then ends `the run says it is blocked, needs web`.

Each run delivers its own end report
beside the polls. The report's `result` is the first 64 KiB of `work/RESULT.md`, which for a run with secrets the
runner first searches for their values, as above. The report's `line` is the tool's last
non-empty line, which for a run with secrets the runner masks as it masks the log, since the tool can write to
`log.txt` itself. When the core cannot read a result from a run of another kind than code, the cause carries what the
runner saw, as data: how the tool ended, its exit code when it had one, and that line, then why the result could not
be read. When the tool exits with a code other
than 0, or with none, the runner reads the last 16 KiB of what the run added to its log. Words of a usage limit there (a
429, "usage limit", "rate limit", "too many requests", a quota exceeded) set `limit_until`: the ISO time after "reset"
when one is given, else the time "reset", "try again" or "retry" in or after a number of seconds, minutes or hours,
else one hour from now. For a run with secrets that log is the masked one. With `limit_until` set, the runner uploads
no file. The same run is verified
later only on the files it uploads then. A later run of a task in a folder the machine already has
first fetches the task's branch, and starts from a new clone when the folder cannot fast-forward to it.

After the tool has had a checkout, the runner's git does not use that checkout as its repository. It copies the
checkout's objects and refs into a git directory it creates for the command, and fetches, merges and pushes from
there, at the repository URL the task was given. The copy leaves out the checkout's config, hooks, grafts and
replacement refs, and the commands pass `--no-replace-objects` and `core.hooksPath=/dev/null`. A hook or a program
the checkout's config names is never started, nor is one a later Git adds: Git reads that setting from the
checkout's config, and this directory does not have it. The commands are `fetch` and `merge --ff-only` when a later
run continues a checkout, `rev-list` and `push` while the tool runs and once at its end, with `rev-parse`, `ls-remote`
and `cat-file` before a push of a run with secrets, and `ls-files` when the
runner asks whether a folder it rendered is tracked. The commit origin's branch of the task was last seen at is
read from the ref file. A machine joined `--unconfined` does the same. The rule is the runner's, not the sandbox's.

For a run with secrets the runner first searches each file of the result for their values, as above. It chooses how
to send the file by its size. A file of 8 MiB or less goes by
`PUT /runs/{run}/artifacts/{name}`, as before. For a larger one it hashes the file as it reads it and asks the large
path. On `202` it sends `PUT <url>` with exactly the answer's headers and the file as a streamed body with its
`Content-Length`, with no time limit on the whole request, then asks again, and a `202` then is a failed upload. On
`503 large_files_off` to the first ask the core has no store, and the file goes by the old path. While the core
cannot be reached or answers another server error, the runner waits and starts the file again, as for any upload.
Any other answer, and a PUT the store does not take, is a failed upload, logged and not sent again.

The runner's folder holds a local copy of the large files a work machine fetched, one for all its tasks. The coding tool
runs `lina-runner fetch [--disk <GiB>] <pointer path | sha256>` from inside a task's `work/`, and every run's brief
names that command with the runner's own path and the run's `--disk`. The argument is a pointer file inside `work/`, or
an object's sha256. The bytes are kept as `files/<sha256>` with mode 0444. When that file is not there, the runner asks
`GET /large-files/{sha256}`, fetches the signed address and refuses bytes with another sha256. It then links the file
into `work/large/` under the pointer's path relative to `work/`, or under the sha256. The checkout excludes `/large/`,
the clone's own top folder, from git, as it does `out/`; each run adds the line to a clone an older runner made.

`--disk <GiB>`, a positive whole number and 50 by default, limits `tasks/` and `files/` of the runner's folder together,
by the files' apparent lengths. `join` takes no `--disk`. `run` measures before each poll that has room for a run, and
`fetch` before it writes a file, with that file's size counted in. Each measure first drops every entry of `files/`, a
partial file included, that was last used more than 30 days ago; each link sets the file's modified time, which is its
last use. While the total is over the limit, it then drops fetched files and the partial files of a fetch that was cut off,
least recently used first, and after them task
folders, the one whose `log.txt` was written longest ago first, a folder with no `log.txt` before all. A later run of a
dropped task starts from a new clone. Never dropped are the folder of a running task and the files it links under
`work/large/`. A task is running while a runner holds its `log.txt` locked, from the start of the run until its files
are uploaded. A measure, and a fetch's check of `files/` and its link, hold a lock on `tasks/`, so no file is dropped
while a fetch links it. A run's start takes that lock while it locks its `log.txt`. Downloads go one at a time under a
lock on the runner's folder, and a partial file is dropped only by a measure that holds that lock.
When there is still no room, `fetch` fails with `lina-runner: the disk limit of <n> GiB is reached, raise
--disk`, and `run` asks for no new run, still renews its leases and prints that line once each time the disk becomes
full.

`lina-runner join <url> <code> [--room <n>] [--gpu <indexes>|none] [--gpu-slots <n>] [--unsteady] [--slow-link]
[--unconfined] [--folder <path>]` is the one command on a new machine. It trades the code for the token, writes `state.json` with mode
0600 into the folder, `~/.lina-runner` by default, and goes on as `lina-runner run` on that folder in the foreground.
The machine drives 2 runs at once unless `--room` says otherwise. `--unsteady` says the machine may go away or restart
without warning, and `--slow-link` that its link is slow; both are kept in `state.json`, and a `state.json` without them
reads as neither. `--gpu 0,2` offers those GPU indexes and `--gpu none` offers none; all are offered by default.
`--gpu-slots` is the slots a batch GPU run holds, from 1 to the room, 1 by default. `state.json` keeps them as `gpus`
(null for all) and `gpu_slots`, and a `state.json` without them offers every GPU with `gpu_slots` 1. `--unconfined`
lets a tool whose sandbox the machine cannot start run without it; it is kept as `"unconfined": true`, and a
`state.json` without it runs every tool confined. The runner reads
`os`, `arch`, `cpus` and `memory` from the system at start, and before every poll asks the screen driver for
`permissions` and reads `gpus`. To change a set value, edit `state.json` and start the runner again. A machine already
joined is set to unconfined the same way, with `"unconfined": true` in its `state.json` and a restart of its runner,
with no second join.
A machine whose slots are all taken asks for no run, and a machine whose runner is stopped asks for nothing, so
neither is offered one. After a restart, `lina-runner run ~/.lina-runner` picks up where it was.
