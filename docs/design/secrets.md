# Secrets: an agent uses, adds and removes secrets without seeing a value

Design for lina#1637. The issue's Decided section is taken as settled and is not argued here. Each section below
answers one item of the issue's Done when, in its order, as data, rules and the reason for each. Build 1 is built:
the interface, its stand-in, the token's flag and variable, and the four names in `BLOCKED`. Build 2 is built: the
`op` backend and `lina-core secrets check` ([what is built](../core/secrets.md)). Build 3 is built: the record of
secret uses. Build 4 is built: `secrets` on `terminal`, with the mask of exact values moved to `redact`. Build 5 is
built: the `secrets` tool with `list`, `add`, `change` and `archive`, which reaches the vault through the `op`
backend. Build 6 is built: its `delete` and `share`, each after an approval. Build 7 is built: a task's `secrets`,
`plan`'s refusals, `Given.secrets`, and the claim's read, its causes and its wait. Build 8 is built: the runner's
variables and files, the brief's lines, the masked log, the check before a push, an upload and the end report with
`leak`, and the folders removed at start. Each section changes in the pull request that builds it.

This design names files and frames as they were when each build was made. The `terminal` tool
(`crates/lina-core/src/tools/terminal/`, documented in `terminal.md`) with its `BLOCKED` list, the core's MCP client
(`mcp.rs`), `approval-client.yaml` and the `approval.request` frame went with the core's own turn loop, which is
deleted. Where the text names them it describes the former loop: a command now runs in the engine, whose environment
the core clears ([engine.md](../core/engine.md#the-engines-environment)), and an approval is a card
([questions.md](../core/questions.md)).

Where dev stands:

- The core reads its credentials from environment variables and from nowhere else (`required` in
  `crates/lina-core/src/main.rs`, [README.md](../core/README.md)). No command sets a credential, and no setting may
  hold one ([settings.md](../core/settings.md)).
- `terminal` runs a command with the core's environment less a fixed list of names
  (`BLOCKED` in `crates/lina-core/src/tools/terminal/env.rs`), plus the variables its `secrets` name for that one
  command. The variables a command exports carry to the next command of the conversation, those of `secrets` aside.
  The output is masked for the values of `secrets` before it is cut, and by pattern after
  (`crates/lina-core/src/redact.rs`). The mask of exact values is `exact` there, and the MCP servers use it too.
- The file tools refuse the credential stores of the LINA home (`policy/read.rs`, `policy/write.rs`).
- A work machine's runner starts the tool with the runner's whole environment and the variables of the run's
  secrets, and names each item in the brief. It writes the tool's output to `tasks/<task id>/log.txt`, through its
  mask of the values for a run with secrets, and never removes that file. It pushes the tool's commits while the run
  goes and uploads the files `RESULT.md` names, and for a run with secrets searches each push, each upload and
  `RESULT.md` for the values first. A file over 8 MiB never passes through the core
  ([runner.md](../core/runner.md), [`runner.yaml`](../api/runner.yaml)).
- The approval exists. A tool call asks, the person answers in the app, and the question and its answer are stored on
  the call ([questions.md](../core/questions.md)). The tier of a decision is stored in `work.decisions`
  ([work.md](../core/work.md)).

Four rules hold through the whole document:

- **Callers say names, the core says values.** A model, a task, a brief, a card, a row and an event hold an item's
  title, a field's label and a variable's name. Only the core turns those into a value, and only on the way to the
  process that uses it. The one value a caller may hand over is one the person typed in the conversation, to be stored
  ([The interface](#the-interface)).
- **A value has no way out of the core but two.** Inside the core a value is one type, `Secret`. It cannot be printed,
  compared, copied into JSON or logged, because it has none of those traits. Two functions open it: the one that
  writes a run's claim answer, and the one that sets a command's environment.
- **One item, named, at a time.** No write takes a list, a pattern or "all". No write happens because of something
  else.
- **The mask helps, the vault's edge bounds.** `SECURITY.md` §2.2 to §2.4 say it of every screen inside the process:
  a mask stops the accident, not a program written to get around it. What bounds the harm is the one vault and the
  permissions of the token.

## The interface

The interface is one trait, `Secrets`, in `crates/lina-core/src/work/secrets.rs`. It has one backend, which runs the
backend's command-line program `op` as a child process, and one stand-in for tests.

| Operation | Takes | Returns | The person gets |
| --- | --- | --- | --- |
| `list` | nothing, or one title | the titles of the vault's items, or the field labels of that one item | nothing |
| `use` | pairs of title and field | one `Secret` for each pair, with its item's id | nothing |
| `add` | a title and its fields, each with a source | the item's id | the write's data |
| `change` | a title, one field and a source | the item's id | the write's data |
| `archive` | a title | the item's id | the write's data |
| `delete` | a title | the item's id | an approval first |
| `share` | a title, addresses, a time, whether the link opens once | the item's id and a link | an approval first |

**No operation returns a value to a caller that can put it into a model request.** `list` returns titles and labels.
`add`, `change`, `archive` and `delete` return the item's id. `share` returns it beside a link, which opens only for
the addresses it names. `use` returns `Secret` beside the item's id, which is no secret and which the record stores.
Its two callers are in the core: the claim (`handed` in `crates/lina-core/src/serve/runner.rs`) and `terminal`. Both
reach the backend through `Vault`, in the same file. Neither hands the value back to its own caller.

**What a model can call.** One tool, `secrets`, with an `action`: `list`, `add`, `change`, `archive`, `delete` or
`share`. It has no `use`. A model uses an item by naming it on a `terminal` call or on a task
([A conversation](#a-conversation), [A run](#a-run)). The tool is registered also when secrets are off, so an agent
asked to sign in can say why it cannot.

**A title names one item, or the operation is refused.** The backend lets two items carry one title and tells them
apart by id. The core lists the vault, takes the item whose title is equal, and calls the backend by the item's id.
When two items carry the title the answer is `2 items are titled "<title>"`, and nothing is read or written. The core
never chooses between them.

**A source is where a new value comes from.** LINA puts no value into a conversation, so a value LINA made or a
command got never passes through a call's arguments. It comes by `generate` or by `file`. A value the person typed in
the conversation is the person's own, and it can be stored, so "save this password for me" works. The agent passes it
as `text` with `concealed: true`. The person's own message keeps what the person typed, and so does the call that
carries it.

| Source | The value | For |
| --- | --- | --- |
| `generate` | 32 random letters and digits the core makes | a new password or key the agent chooses to make |
| `file` | the content of a file in the conversation's scratch folder, which a command wrote | a credential a command got from a service |
| `text` | a text in the call | a field that is not secret (a user name, an address) |
| `text` with `concealed: true` | a text in the call | a value the person typed in the conversation and asked to have stored |

The core reads a `file`, sends the value, and removes the file once the backend has answered. A `text` field is stored
as a plain field, and with `concealed: true` as a concealed one.

**Why a child process.** The backend has official libraries for Go, JavaScript and Python and none for Rust, and
their own page says they are at version 0. Its self-hosted server needs two containers, and its API can neither
archive nor share. `op` does all seven operations with a service-account token and nothing to host. It needs version
2.18.0 or later, and a `change` needs 2.23.0, the first that takes an item's JSON on standard input for an edit.

**How the child is run.** Its environment is built from nothing: `PATH`, `HOME` and the token as
`OP_SERVICE_ACCOUNT_TOKEN`. Every call names the vault. A value goes in on standard input as the item's JSON, never as
an argument, because the backend's documentation says arguments are visible to other processes. The core reads the
child's output into memory and logs none of it. An error line of the child is masked for the token before it goes
anywhere. A call that sends an item reads no error output: a mask knows only the spellings it was given, and the
child may repeat a value in another.

**No cache.** Each `use` is one list and one read for each item. A read by id costs one request against the token's
limit, where a read by name costs three. A cache of values would be a second place a value lives. A cache of titles
would go stale when another install writes ([The vault's edge](#the-vaults-edge)).

Built (lina#1669): the `secrets` tool with `list`, `add`, `change` and `archive`, and the three sources, with `concealed` on
`text` ([tools/secrets.md](../core/tools/secrets.md)). It is offered in a conversation and in a goal's
session, also when secrets are off. `delete` and `share` came with lina#1670 ([The two
approvals](#the-two-approvals)). The trait's `add`, `change` and `archive` return the item's id to the core, which the
record needs and only the backend knows; the tool gives the caller the title in the write's data. A turn reaches the
vault as `Vault`, which has one variant for each backend: an install started with `--secrets` and `LINA_SECRETS_TOKEN`
reaches its vault through `op`, and a build with the `test-tools` feature reaches the stand-in in its place only when
`LINA_CORE_STAND_IN` names a file of its items. Through `op` a call on a title two items carry answers `2 items are
titled "<title>"`; the stand-in keeps one item for each title. An `add` asks `op` for the new item's JSON and returns
its id.

## The token

**Where the core keeps it.** In its environment, as `LINA_SECRETS_TOKEN`, read once when `lina-core serve` starts, as
`LINA_PUSH_VAPID_PRIVATE_KEY` is. The issue proposed a credential store of the core's own. This design keeps the
environment instead. The core reads every credential it has that way. A file store would be a second thing to
protect, and a command that runs as the core's user could read it as well.

**What keeps it from a tool.** `LINA_SECRETS_TOKEN`, `OP_SERVICE_ACCOUNT_TOKEN`, `OP_CONNECT_HOST` and
`OP_CONNECT_TOKEN` join `BLOCKED`, so no command sees them. No setting may hold it. No row, event or log line holds
it. It never goes to a work machine. A command still runs as the core's user, and `SECURITY.md` §2.3 says the scrub
is not containment. So the hard edge is the backend's. The token reaches one vault with the permissions the operator
gave it.

**How the operator sets it.**

1. On the backend's site, make a service account that reaches the install's one vault. Give it `read_items`, and
   `write_items` when agents may add, change and archive. Give it `share_items` only when agents may ask to share.
2. Put the token in the environment the core starts with, beside `LINA_STORE_DSN`. The backend shows it once.
3. Start the core with `--secrets <vault>`.
4. Run `lina-core secrets check --secrets <vault>`. It makes one `list` and prints the number of items, or the
   backend's own error line. It also prints how many vaults the token reaches when that is more than one.

The backend fixes a service account's vaults and permissions when it is made. A change of either is a new service
account and a new token.

**How the operator replaces it.** Rotate the token on the backend's site, which can keep the old one valid for an
hour or three days. Put the new one in the core's environment and start the core again. Every credential of the core
is replaced that way.

**What the core says at start.** Secrets are on when `--secrets <vault>` and `LINA_SECRETS_TOKEN` are both there.
Without one of them the core starts and says so in one line on standard error:

- `lina-core: no --secrets: every secrets operation answers secrets_off`
- `lina-core: no LINA_SECRETS_TOKEN: every secrets operation answers secrets_off`

Every operation then answers `Secrets are off on this install. The operator starts the core with --secrets and
LINA_SECRETS_TOKEN.` The core does not call the backend at start, as it does not call the large-file store. A token
the backend refuses shows on the first operation ([Failure](#failure)).

## A run

**How a task names its items.** A task of the `plan` tool takes `secrets`, a list of entries:

```json
[
  {"item": "<title>", "field": "<label>", "env": "SERVICE_TOKEN"},
  {"item": "<title>", "field": "<label>", "env": "SERVICE_KEY_FILE", "file": true}
]
```

`env` is the variable the tool reads, in capital letters, digits and `_`. With `file`, the variable holds the path of
a file that holds the value, for a program that wants a key file. The task keeps the list in one new column,
`work.tasks.secrets`, empty by default. `plan` refuses the list when secrets are off, when a title names no item or
two, when an `env` is not such a name, and on a task the core or an agent does itself, which uses
[`terminal`](#a-conversation). The titles are checked again at the claim, because the vault may have changed.

**How the values reach the tool.**

1. At the claim, the poll reads each entry with `use`. A value shorter than 8 characters is refused, because it
   cannot be told apart from ordinary text in a result. The limit protects the mask and the check. Its cost is
   that an agent cannot use an item whose value is a PIN or a short code, though it can still store one. Lifting
   the limit for a named item is not built. When an entry cannot be read, the run is not handed out
   ([Failure](#failure)).
2. The claim's answer carries them in one new field, `Given.secrets`, beside `skills`: for each entry its `item`,
   `env`, `file` and the value in base64. The core reads the values after the claim's commit, so a slow backend holds
   no lock, and the read has 20 seconds, under the runner's 30 second request timeout. Then, under the claim, it writes
   one row of the record for each entry, and keeps no value after the answer is sent. A claim cancelled or lost during
   the read gets nothing.
3. The runner sets each variable on the tool's process, on top of its own environment. For a `file` entry it writes
   `tasks/<task id>/secrets/<env>` with mode 0600, in a folder with mode 0700, and sets the variable to that file's
   absolute path, as the tool starts in `work/`. The folder is beside `work/`, not in it, so no checkout, push or
   artifact can hold it. A run with no `file` entry makes no folder.
4. The brief gains one line for each entry, after the lines of its skills: `SERVICE_TOKEN holds the item "<title>".
   Use it. Never print it and never write it to a file.`, and for a `file` entry `SERVICE_KEY_FILE holds the path of a
   file that holds the item "<title>". Use it. Never print the file and never copy it.` The brief holds names only, so
   it may be stored and passed as an argument as today.

The values travel in the poll's answer, the channel that already carries the machine token with every request. Every
joined machine may be handed a value, because a work machine is the person's own, joined with a code the person typed.

**What is kept on the machine, and for how long.**

| Where | Until |
| --- | --- |
| the runner's memory | the run's drive has ended, before its end report is sent; the copy of the tool's output, until every process that holds its pipe has closed it |
| the tool's environment | the tool's process group is gone |
| `tasks/<task id>/secrets/` | the tool's process group is gone, before any upload |

Nothing else on the machine holds a value. A runner that starts removes every `secrets` folder under `tasks/` before
its first poll, and stops when it cannot. It holds no value yet, so no run of its own can need one, and a folder a
crash left is gone. A process the tool started that left its group may hold the pipe of the tool's output open: the
runner then waits 5 seconds for the output and goes on, and the copy keeps the mask's values until that process closes
the pipe.

**How the log is kept free.** For a run with secrets, the tool's standard output and error pass through one pipe to
the runner on their way to `log.txt`. The runner replaces each exact value with `[secret SERVICE_TOKEN]` before a byte
is written. A value of several lines is also masked line by line, for each line of 8 characters or more; a line is what
lies between two newlines. Once the tool's process group is gone the runner removes `secrets/` and then waits at most
5 seconds for the rest of the output. `log.txt` stays on the machine and is never uploaded, and the tail the runner
reads for the words of a usage limit is the masked one. A run without secrets writes to `log.txt` directly, as before.

**How the result and the files are kept free.** The runner checks everything that leaves the machine for the exact
values, before it leaves:

- before every push, the periodic ones and the last: the runner resolves the branch to one commit, reads every git
  object that commit has and origin's tips do not, commits, trees and blobs (`git rev-list --objects --ignore-missing
  <commit> --stdin`, with the tips on standard input, into `git cat-file --batch`), and pushes exactly that commit as
  `<commit>:refs/heads/<branch>`, so a commit made during the check is not pushed unchecked. The tips come from one
  `git ls-remote origin`, at the address the push goes to, in the same copy of the checkout's git the push uses, and a
  tip the machine does not hold leaves nothing out. Nothing under `refs/remotes` is read for it: the premise "origin
  already has this" has to come from origin, not from refs the tool can write in its checkout. When origin cannot be
  asked, the push is not tried, and `log.txt` gets what git printed, then `lina-runner: the push was not made: it could
  not be checked for the run's secrets: git ls-remote failed`. A run without secrets makes no `ls-remote`; a run with
  secrets makes one for each push that has a commit to send. A check that cannot run pushes nothing and says so in
  `log.txt`. The runner's git runs no hook of the checkout, which the tool can write, and the push takes no tag
  along (`--no-follow-tags`), since the check reads no tag. The check and the push run in the runner's
  own copy of the checkout's git, without its config, hooks, grafts and replace refs (lina#1797), and read every
  object as it is stored (`GIT_NO_REPLACE_OBJECTS=1`, `GIT_GRAFT_FILE=/dev/null`): a push sends the stored object
  whatever a replace ref of the checkout shows in its place,
- before the end report, the text of `RESULT.md` as the report would carry it. The tool's last line, which the
  report also carries (lina#1783), is read from `log.txt` and masked again, since the tool can write there itself,
- before each upload, the file, by either path. The runner copies it to `tasks/<task id>/upload`, beside `work/`,
  searches the bytes as it copies them, and sends the copy on every try, so a write to the file after the search is
  not sent.

When it finds one, the runner pushes and uploads nothing more for the run, and a value a push finds while the tool
runs stops the tool at once. Its end report carries no result and no `limit_until`, and one new field, `leak`, with
the item's title and what held the value: `RESULT.md`; the file's name as `RESULT.md` gives it; for a push, the blob's
path in the repository, `the message of commit <first 12 hex digits of its id>` for a commit, or `a file name in
<folder>` (`a file name` for the top folder) for a tree. The core then ends the run `unverified` with cause
`secrets: the value of "<title>" was in <file>`, verifies nothing, and the run waits for the goal's agent, as a run
whose skill is missing does. Nothing left the machine, so the item need not be changed.

The check is on the work machine because that is the one place every outgoing byte passes. A push and a large file
never reach the core, and the runner already holds the values. So the core stores nothing the runner has not checked,
and needs no value of its own to check with.

**What this does not stop.** The coding tool is a program driven by a model, with the variable in its environment.
LINA puts no value into a model request. A tool whose model prints the variable puts it into that tool's own request.
The brief forbids it, and the mask and the check catch a value that is printed or written as it is. A value whose
form was changed, encoded or split, passes both. The one vault and the token's permissions bound what can be lost.

Built (lina#1671): `work.tasks.secrets`, `secrets` on `plan` with its refusals, `Given.secrets`, and the claim's read,
its causes and its wait ([work.md](../core/work.md#a-tasks-secrets), [runner.md](../core/runner.md)). The claim reads
after its commit, for 20 seconds at most, and then writes the rows under the claim.

Built (lina#1672): steps 3 and 4, the mask of the log, the check and the folders removed at start, in
`crates/lina-core/src/bin/lina-runner/secrets.rs` (`clear`, `hand`, `brief_note`, `mask`, `search`, `snapshot`), `drive.rs` (the
pipe and its copy, the stop, the check of `RESULT.md`, the searched copy of each upload), `folder.rs` (the check before a push),
`protocol.rs` (`Handed` and `Leak`) and `main.rs` beside them. The mask is `Exact::labelled` in
`crates/lina-core/src/redact.rs`, and the core's end of `leak` is `end` in `crates/lina-core/src/serve/runner.rs`
([runner.md](../core/runner.md)).

## A conversation

**Which tools may use an item.** `terminal`, and no other tool of the core. It is the one tool of the core that
starts a program. The file tools need no item. An MCP server holds its own credentials in its own configuration. The
core has no browser tool. The session of a goal uses the same `terminal`.

**How a call names its items.** `terminal` takes `secrets` beside `command`, with the entries of a task without
`file`:

```json
{
  "command": "curl -sS -H \"Authorization: Bearer $SERVICE_TOKEN\" \"$SERVICE_URL/me\"",
  "secrets": [{"item": "<title>", "field": "<label>", "env": "SERVICE_TOKEN"}]
}
```

The agent asks nobody. The core reads each entry with `use`, writes one row of the record for each, sets the
variables on that one command's shell, and runs it. An entry that cannot be read is the tool's error, and the command
does not run ([Failure](#failure)).

**How a sign-in is done.** The command hands the variable to the program that signs in: a header, a form field, or
the program's standard input. The credential holds for that command. `terminal` writes only in the conversation's
scratch folder, so a sign-in that must leave a session on the machine is a task's work, done in a run. What a service
gives back for the credential, a session token or a cookie, is not the item's value and is not masked. The agent
keeps it in a shell variable and does not print it.

**How the value stays out of the tool's result.**

- **The arguments hold names.** The call's row, its preview and the `pre_tool_call` hook get the command text and the
  entries, never a value.
- **The output is masked for the exact values.** Each value becomes `«redacted-secret»`, the mask `mcp.rs` uses for a
  server's credentials. That mask moves to `redact` and both use it. It runs inside the tool, before the output is cut
  to its head and tail, so a cut cannot leave half a value. Every reader of the result gets the masked text: the
  stored row, the `post_tool_call` hook, the file of a result over budget, and the summary.
- **The variable does not carry.** The shell's saved state drops each name of the call's entries, and any exported
  variable whose value holds one of the values. The next command starts without them.
- **A value shorter than 8 characters is refused,** as for a run and at the same cost ([A run](#a-run)).

**One guard changes.** The `secret_upload` guard puts a command to the person when an upload flag carries a variable
whose name looks secret. A sign-in by a form is such a command, and an agent uses an item without asking. So the guard
leaves out the names the call's own entries declare. Every other guard reads the command as before.

**What this does not stop.** The model writes the command. A command written to change the value's form before it
prints it, or to copy it into a file, gets around the mask. A fixed recipe for each service, where the model names
the service and the core runs a command the model did not write, would close that. It needs a recipe before any
service can be used, and a run on a work machine has the same gap whatever the core does. It is not built.

Built (lina#1668): `secrets` on `terminal` (terminal.md), the vault the core holds as
`Vault` in `crates/lina-core/src/work/secrets.rs`, the mask `exact` and `Exact` in `crates/lina-core/src/redact.rs`,
and the declared names in `verdict` (`crates/lina-core/src/policy/command.rs`). The vault is the `op` backend
on an install started with `--secrets <vault>` and `LINA_SECRETS_TOKEN`, and the stand-in in tests.

## Writes

`add`, `change` and `archive` are actions of the `secrets` tool. An agent calls them by itself.

| Action | What it does in the backend | What stays |
| --- | --- | --- |
| `add` | makes one item with the given title and fields | nothing is replaced: a title that an item of the vault carries, archived ones included, is refused |
| `change` | sets one field of one item, and makes the field when the item has none of that label | the backend keeps the earlier version of the item |
| `archive` | moves one item to the backend's archive | the item, with its history, until a person restores or deletes it |

`change` reads the item, sets the one field and sends the whole item back, so no other field can change. The backend's
documentation says a template overwrites a passkey, so `change` refuses an item that has one. The refusal is not
built (lina#1666): the documentation does not say how an item's JSON shows a passkey. `change` stores a value.
It does not change the credential at its service. A command does that and writes the new value to a file, and
`change` takes the file.

**What each records.** One row of the record ([What is recorded](#what-is-recorded)), written after the backend has
answered. The row has the title, the field's label and the vault, never a value.

**The one line to the person is data.** The core writes no sentence for the person, here as everywhere (lina#1510,
lina#1629). The core makes the data, not the model, so it says what was done and not what was meant. A write gives
this and nothing else:

```json
{"action": "archive", "title": "<title>", "vault": "<vault>", "restorable": true}
```

| Key | Holds |
| --- | --- |
| `action` | `add`, `change` or `archive` |
| `title` | the item's title |
| `fields` | the labels of the fields an `add` made, or of the one field a `change` set |
| `vault` | the install's vault |
| `restorable` | `true` on an `archive`, which can be brought back |

- **In a conversation** the data is the tool's result. The agent says it in its reply, in its own words and in the
  person's language. The base text says that the agent does, and a voice situation (lina#1527) checks that it is
  said, not how it is worded.
- **In a goal's session** the core writes the same data as a decision of the goal, with origin `agent` and tier 2
  (`decision_add`). `work.decisions` gains one column for it, `data`, and a row holds a sentence or data. The
  model's rows and the person's hold a sentence, as today, and the core's row holds the data. The goal's item gives
  `data` beside `sentence` ([`work-client.yaml`](../api/work-client.yaml)), and the finish report lists the row when
  lina#1539 is built.
- **In a goal's session** the same data is also a notice (lina#1655, [notices.md](../core/notices.md)). A write in a
  conversation writes none, since the agent's reply tells the person.

No to-do and no card.

Built (lina#1669): the three writes as actions of the `secrets` tool. A write's data is the tool's result in every
conversation. In a goal's session the same transaction also writes it as a decision of the goal with origin `agent`
and tier 2: migration `0143_work_decision_data.sql` adds `work.decisions.data`, lets `sentence` be null and holds a
row to exactly one of the two, and the goal's item gives `data` beside `sentence`. The record's rows are written in
that transaction after the backend answered: one for each field of an `add`, one for the field of a `change` and one
for an `archive`. A `file` is removed after a write that was made and stays after a refusal, so an agent whose title
was taken can choose another and call again with the same file. The base text's line is the first of its section 2, to tell the person afterwards, and the
situation `vault-item` of the invented voice set makes an `add` when the check is given a vault
([voice.md](../core/voice.md)). A write `op` did not answer within 30 seconds, and an `add` whose answer holds no
id, give the line for a write with no answer; the core sends nothing again, writes no record and no decision, and a
`file` stays. The `op` backend sends one write of a core at a time, so two writes of one item, from one reply or from
two conversations, do not lose each other's field ([secrets.md](../core/secrets.md#how-op-runs)). The refusal of an
item with a passkey is not built (lina#1666).

Built (lina#1655): in a goal's session the transaction of the decision also writes the write's data as a notice of
kind `secret_write` about the goal, whose sentence the agent writes after it commits. A write in a conversation writes
no notice.

**How an archived item or an earlier version is brought back, and by whom.** By a person, in the backend's own app or
site, and by nobody else. An archived item is restored from the archive there. An earlier version is restored from the
item's history there. `op` has no command for either, so no agent and no part of LINA can do it. That is also the
right owner. A restore puts an old value back into use, and only the person knows whether its service still takes it
and whether another install has moved on. The data names the item and the vault, which is all the person needs to
find it.

**One item at a time, and never as a side effect.** Two installs may name one vault, so no item is assumed to have
one user.

- Every write names one title. Nothing takes a list, a pattern, a tag or "all".
- `add` never replaces. A failed `add` removes nothing. What the backend made stays, and nothing is rolled back.
- No operation renames or moves an item. A title is the name every user of the item calls it by, and another install
  may be one of them. The person renames in the backend's app.
- Nothing archives but a call of `archive`. No item is archived because it looks unused, doubled or old, or because a
  run, a goal or an agent ended. No clean-up job exists.
- `use` and `list` write nothing in the backend.
- No write is sent twice by the core. When a write was sent and no answer came, the core does nothing more and says
  so, and the agent lists the vault to see what holds.

## The two approvals

`delete` and `share` are actions of the `secrets` tool that always ask, by the approval the core has
(`Question::Approval`, [questions.md](../core/questions.md)). No setting and no standing rule lets one through.

| | `delete` | `share` |
| --- | --- | --- |
| The call | a title | a title, one address or more, a time (7 days by default), and whether the link opens once |
| Code | `secret_delete` | `secret_share` |
| Data | `title`, `vault` | `title`, `vault`, `addresses`, `expires_in` in seconds, `once` |
| After yes | the item goes to the backend's Recently Deleted and is gone after 30 days | the backend makes a link to a copy of the item as it is now |
| The result | the title | the link |

**What the card shows.** The core sends the code and the data and writes no words for the card. The card's words are
the app's labels for the two codes, and the app lays the data out beside the agent that asks. The data never holds a
field's label or a value.

**How the code and the data travel.** When this was designed an approval carried `target`, `action_summary` and `code`
(in `approval-client.yaml`, since removed: the `approval` entry of `talk-client.yaml` holds them now, the summary as
its `content`), and `action_summary` was a sentence of the core. The approval gained one field, `data`, an object of
named values, beside `code`. For these two codes `target` is the item's title. The contract required
`action_summary`, and the grant and the history read it, so it stayed and holds the code, not a sentence.

**Delete.** Until the 30 days are over the person can still restore the item in the backend's app. LINA has no
operation for that, as for the archive.

**Share.** A share always names at least one address. A link with no address opens for anyone who has it, and the
core never makes one. A person at a named address must prove the address before the link opens. The link shows a copy:
a later change of the item is not shared. The agent gives the link to the person, who sends it. The person can delete
the link in the backend's app. A token without `share_items` cannot share, and the result says so.

**A vault is not shared by LINA.** A service account may grant a vault only when it made that vault, and the install's
vault is the operator's. The person shares a vault in the backend's app.

**What is stored of the decision.** What the approval stores today, on the call's row in `memory.tool_calls`:
`question` (the code and the data, so the title, the vault, the addresses and the time), `asked_at`, `answer`
(`approve`, `reject` or the person's words) and `answered_at`. A yes holds for this call only. The approval is bound to the hash
of the call's name and arguments, so it cannot be spent on another title or another address. With no answer within
the question's limit, the question becomes a to-do that is a judgement, with no recommendation, as any approval does.
After a yes and the backend's answer, the core writes the row of the record with the call's id. After a no nothing is
written but the answer.

Built (lina#1670): `delete` and `share` as actions of the `secrets` tool, each asked by an approval with its code as
`action_summary` and `code`, the title as `target`, and `data`
([tools/secrets.md](../core/tools/secrets.md#delete-and-share)). `data` is on the `approval.request` frame and the
`Approval` item, is stored in the call's `question`, and is on the history's `approval` entry. After a yes and the
backend's answer the core writes one row of the record, and no decision of a goal. The trait's `delete` returns the
item's id, and its `share` takes `once` and returns the item's id and the link; through `op` a share that opens once
adds `--view-once`. A `share` with no address, or with an empty one, is refused before the vault. No store migration
is needed.

## The vault's edge

**One named vault for an install.** `lina-core serve --secrets <vault>` names it, by the vault's name or id. It is a
flag and not a setting, so no agent and no write of the app can move it.

**An item outside it is not listed and not reachable.**

- Every call to the backend carries the vault. A caller gives a title and nothing else. No operation takes a vault, an
  item's id or a reference of the backend.
- `list` lists that vault. A title outside it resolves to nothing, and the answer is the one for a missing item.
- The backend holds the same edge from its side when the operator grants the service account that one vault. The
  flag still holds when a token was granted more.
- A service account cannot reach a person's built-in private vault or the account's default shared vault. So the
  install's vault is one made for it, and what a person keeps for themselves is out of reach by the backend's own
  rule.

**Two installs may name the same vault,** a trial and a live install for example. So nothing assumes that an item's
only user is this install:

- The record is this install's own view. An item with no row here may be in daily use elsewhere.
- Nothing is judged unused, and nothing is removed for it.
- A title is resolved at each use. Another install may have added, archived or doubled it since.
- An `add` may meet a title the other install made. It is refused, and the agent chooses another title.
- The backend counts requests for each token in an hour and for the whole account in a day.

**Two installs may share one service account as well.** They then start with the same token. They share its hourly
request limit, the backend's own report cannot tell them apart, and revoking the token stops both. This design
requires neither one service account for each install nor one for both.

## What is recorded

One new table, `work.secret_uses`. A row is written for each item an agent used or changed, and it never changes.

| Column | Holds |
| --- | --- |
| `at` | when |
| `agent` | the agent: the goal's agent for a run, the turn's agent for a call |
| `action` | `use`, `add`, `change`, `archive`, `delete` or `share` |
| `title` | the item's title as the caller gave it |
| `item` | the backend's id of the item, which is no secret. The row still points at the item after a person renames it |
| `field` | the field's label, for `use`, `add` and `change` |
| `vault` | the install's vault |
| `run_id` | the run, for a use at a claim |
| `call_id` | the tool call, and through it the turn, for everything else, with its `conversation_id`, since a call id is unique within its conversation only |
| `shared_with` | the addresses of a `share` |

Titles, labels and ids only. No value, no hash of a value and no length of a value. A hash of a short value can be
searched, and a length narrows a guess.

A `use` writes its row before the value is handed over, so no value is handed without one. A write writes its row
after the backend answered, so the row says what happened. A refused call writes none. Its error is in the tool's
result or the run's cause. On its business plan the backend keeps its own
report of each fetch by each service account, outside LINA.

Built (lina#1667): the table and its one writer, `secret_use` ([work.md](../core/work.md#the-record-of-secret-uses)).
`terminal` calls the writer for a `use` (lina#1668), the claim after its read, under the claim (lina#1671), and the
`secrets` tool for `add`, `change` and `archive` (lina#1669), and for `delete` and `share` after a yes (lina#1670).

A second table, `work.connections`, holds what the last real read of each item found, for the screen that lists the
connections (lina#1903). A row is one item of one vault: `vault`, `title`, `read_at`, and `error`, the error line of
the read, null when it worked. The next real read of the item replaces the row. A real read is one the backend was
asked for, so secrets off writes none. A read that worked marks each of its titles as worked. A failure that names one
item (`Missing`, `NoField`, `TooShort`, `Doubled`) marks that item only, since the read says nothing of the others.
Any other failure marks every title of the read. `GET /connections` serves the rows of the vault the core started
with, and none with secrets off ([`settings-client.yaml`](../api/settings-client.yaml)): the title, the vault, whether the last read worked, when, and
the error. It holds no value and nothing taken from one: no hash, length or prefix.

## Failure

| Case | How the core knows | A run | An agent in a conversation |
| --- | --- | --- | --- |
| Secrets are off | the flag or the token was missing at start | `plan` refuses the task's `secrets`; a claim waits as for the backend away, with the off line as its cause | `Secrets are off on this install. The operator starts the core with --secrets and LINA_SECRETS_TOKEN.` |
| The backend is away | `op` does not start, does not end within 30 seconds, or fails | the run stays queued, not before 5 minutes later, with cause `secrets: <the backend's line>` | `The secrets backend did not answer: <the backend's line>. Nothing was read.` |
| The token is refused | the same failed call | the same wait, and the cause carries the backend's refusal | the same error, and the line carries the refusal |
| An item is missing | the core's own reading of the list | the run ends `unverified` with cause `secrets: no item titled "<title>"` and waits for the goal's agent | `No item is titled "<title>" in this install's vault.` The command does not run |

**The backend away and a refused token take one path.** The backend's documentation gives the text of one error, the
request limit, and no exit code. So the core does not sort failures by their text. It passes the backend's own line
on, masked, and that line says which it is: no network, a refused token, or a limit with the time to wait. A waiting
run is tried again by the next poll after its time, as a run that met its usage limit is. No agent is woken and no
attempt is spent. A refused token stays refused until the operator replaces it, and the waiting runs go on once the
core has started with the new one. For a limit, the wait is the time the backend's line names. That wait is not
built: every wait is 5 minutes.

**A write with no answer.** When a write was sent and `op` did not end in time, the agent reads `The secrets backend
did not answer. "<title>" may or may not have been changed. List the vault to see.` The core sends nothing again.

**The other things the core finds by itself** end a run or a call the same way as a missing item, each with its own
line: `2 items are titled "<title>"`, `"<title>" has no field "<label>"`, and `The value of "<title>" is too short to
be used`. A value found in a run's output is in [A run](#a-run).

## Build issues

Each is one pull request and changes `docs/core` and the contract it touches in the same pull request. No test
touches a real vault or a real token. Issue 1 brings a stand-in backend that keeps its items in memory, and issue 2
tests the `op` backend against a script that answers as `op` does.

| # | Issue | What it builds | Size | Depends on |
| --- | --- | --- | --- | --- |
| 1 | `feat(core): the secrets interface and its stand-in` | the `Secrets` trait and the `Secret` type; the stand-in backend; `--secrets`, `LINA_SECRETS_TOKEN`, the line at start and the off answer; the four names in `BLOCKED` | S | none |
| 2 | `feat(core): the op backend` | the child process with its own environment; the title resolved to one id; values on standard input; the backend's line masked; `lina-core secrets check` | M | 1 |
| 3 | `feat(store): the record of secret uses` | `work.secret_uses` and its one writer | S | 1 |
| 4 | `feat(tools): terminal uses an item for one command` | `secrets` on `terminal`; the exact mask moved from `mcp.rs` to `redact` and run before the cut; the names dropped from the shell's saved state; the `secret_upload` guard without the declared names | M | 1, 3 |
| 5 | `feat(tools): the secrets tool lists, adds, changes and archives` | the `secrets` tool with its sources, `concealed` on `text` among them; a write's data as the tool's result in a conversation and as a tier 2 decision of a goal, with `data` on `work.decisions` and on the goal item's decisions; the base text line and its voice situation | M | 1, 3 |
| 6 | `feat(tools): a delete and a share ask the person` | the two actions with their approval; the two codes and `data` on an approval (then in `approval-client.yaml`, since removed); the row after a yes | S | 5 |
| 7 | `feat(work): a task names the items its run needs` | `work.tasks.secrets`; `secrets` on `plan` with its refusals; `Given.secrets`; the claim's read, its causes and its wait | M | 1, 3 |
| 8 | `feat(runner): a run is handed its secrets` | the variables and the files; the brief's lines; the masked log; the check before a push, an upload and the end report, with `leak`; the folders removed at start | M | 7 |

Issues 3, 5 and 7 change `services/store/migrations`. Issues 4, 5 and 7 can be built side by side once 1 and 3 are
in. Issue 2 is needed before an install can use any of it. The others are tested against the stand-in and do not wait
for it. The labels for the two codes and for a write's data are the app's, in the app's own repository.

## From the Python tree

| | What | Where |
| --- | --- | --- |
| Carry over | `op` as a child process with an environment built from a short list | `agent/secret_sources/onepassword.py` |
| Carry over | A tool that uses a credential, returns only what it did, and masks the exact value it used | `tools/browser_vault_tool.py`, the registry in `agent/redact.py` |
| Carry over | The file tools' deny lists and the terminal's blocked names, which the core already has | `agent/file_safety.py`, `tools/environments/local_env_policy.py` |
| Improve | The token is saved in a file under the home and is on neither list of blocked names. Here it is in the core's environment and in `BLOCKED` | `hermes_cli/onepassword_secrets_cli.py`, `hermes_cli/env_loader.py` |
| Improve | Values are put into the whole process's environment at start, and a command's output is masked by pattern. Here a value reaches one command or one run, and the mask is for the exact value | `agent/secret_sources/onepassword.py`, `agent/redact.py` |
| Improve | The rules for an agent that uses the backend are a skill's text. Here they are the interface | `skills/productivity/onepassword-agents/SKILL.md` |
| Drop | Values cached in a file for 300 seconds | `op_cache.json`, written by `agent/secret_sources/onepassword.py` |
| Drop | A mapping in the settings from variable names to the backend's references, read at start | `secrets.onepassword.env` |
| Drop | The other secret sources, the local encrypted vault and its key in the keychain. LINA has one backend | `agent/secret_sources/`, `hermes_cli/vault.py` |
| Drop | Commands that set up, sync and switch off the backend. A flag and one variable do it | `hermes_cli/onepassword_secrets_cli.py` |

## Sources

The backend's facts come from its public documentation, read on 2026-12-04.

| Page | Address | What this design takes from it |
| --- | --- | --- |
| Use service accounts with 1Password CLI | https://developer.1password.com/docs/service-accounts/use-with-1password-cli/ | the token's variable, the version, the requests each command costs, which commands a service account may not run |
| Get started with 1Password Service Accounts | https://developer.1password.com/docs/service-accounts/get-started/ | the token shown once, the vaults a service account cannot reach, access fixed when it is made |
| Manage service accounts | https://developer.1password.com/docs/service-accounts/manage-service-accounts/ | rotating and revoking a token |
| 1Password Service Account security | https://developer.1password.com/docs/service-accounts/security/ | what a service account cannot do |
| Service account rate limits | https://developer.1password.com/docs/service-accounts/rate-limits/ | the limits and the text of the limit error |
| service-account (CLI reference) | https://developer.1password.com/docs/cli/reference/management-commands/service-account/ | the three permissions |
| item (CLI reference) | https://developer.1password.com/docs/cli/reference/management-commands/item/ | list, get, create, edit, delete, archive and share, the template on standard input, the warning on arguments, the passkey |
| read (CLI reference) | https://developer.1password.com/docs/cli/reference/commands/read/ | reading one field |
| Secret reference syntax | https://developer.1password.com/docs/cli/secret-reference-syntax/ | references by id |
| vault (CLI reference) | https://developer.1password.com/docs/cli/reference/management-commands/vault/ | granting a vault |
| 1Password SDKs | https://www.1password.dev/sdks/ | the languages, version 0 |
| 1Password Connect | https://www.1password.dev/connect/ | what must be hosted |
| 1Password Connect Server API reference | https://www.1password.dev/connect/api-reference.md | no archive and no share |
| 1Password Secrets Automation | https://www.1password.dev/secrets-automation/ | service accounts and the server compared |
| Archive and delete items | https://support.1password.com/archive-delete-items/ | the archive, Recently Deleted, restoring |
| View and restore previous versions of items | https://support.1password.com/item-history/ | where an earlier version is restored |
| Securely share 1Password items with anyone | https://support.1password.com/share-items/ | a link to a copy, the address proved, deleting a link |
| Create reports in 1Password Business | https://support.1password.com/reports/ | the backend's own report of use |

The documentation does not say how long earlier versions are kept, what `op` prints for a refused token, or which
exit codes it uses. This design depends on none of the three.
