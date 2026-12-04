# Secrets: the interface, the `op` backend and its check

The design is [secrets.md](../design/secrets.md). This file says what of it is built (lina#1665, lina#1666).

## The interface

The interface is the `Secrets` trait in `crates/lina-core/src/work/secrets.rs`: `list`, `use`, `add`, `change`,
`archive`, `delete` and `share`. A caller gives an item's title and a field's label. Only `use` returns values, each
as a `Secret`, a type that cannot be printed, compared, serialised or logged, beside the id of its item.

The trait has two backends:

- `Op` (`crates/lina-core/src/work/secrets/op.rs`) runs the backend's command-line program `op` as a child process.
- `StandIn` keeps its items in memory. Only tests build it.

`lina-core serve` reads `--secrets <vault>` and `LINA_SECRETS_TOKEN` at start ([README.md](README.md#lina-core-serve)).
With both, `serve` holds the vault as `Vault` (`crates/lina-core/src/work/secrets.rs`): the `op` backend, run with the
core's `PATH` and `HOME`, or the stand-in in the integration tests, which a build with the `test-tools` feature reaches
only when `LINA_CORE_STAND_IN` names a file of items. Its `use` refuses a value shorter than 8 characters, whatever the
backend. `terminal` reads an item through it for one command ([terminal.md](tools/terminal.md)). The `plan` tool lists
each title a task names, and the claim reads each entry with `use` ([work.md](work.md#a-tasks-secrets)). The
[`secrets`](tools/secrets.md) tool lists, writes, deletes and shares through it. Its `delete` and `share` ask the
person first.

## How `op` runs

`Op` starts `op` once for each call, and the child's environment is built from nothing. It holds three variables:
`PATH` and `HOME` as the core has them, and the token as `OP_SERVICE_ACCOUNT_TOKEN`. `op` is the one on `PATH`.
Every call on an item names the vault with `--vault`.

A value never goes into the child's arguments. An `add` and a `change` send the item as JSON on standard input. The
core reads the child's output into memory and logs none of it. A call that has not ended after 30 seconds is killed.

No call is sent twice, and nothing is cached. Each operation lists the vault again.

A core sends one write at a time. An `add`, a `change`, an `archive` and a `delete` each hold one lock of the backend
from before their first call of `op` to their end; `list`, `use` and `share` do not take it. A `change` reads the item
and sends it back whole, and an `add` checks the titles and then creates, so two writes at once could lose a field or
make two items of one title. A second install that names the same vault is another process, and this lock does not
hold it ([the design](../design/secrets.md#the-vaults-edge)).

| Operation | Calls of `op` |
| --- | --- |
| `list` | `item list`, and with a title `item get <id>` |
| `use` | `item list`, then one `item get <id>` for each item |
| `add` | `item list --include-archive`, then `item create --format json -` with the item on standard input |
| `change` | `item list`, `item get <id>`, then `item edit <id>` with the whole item on standard input |
| `archive` | `item list`, then `item delete <id> --archive` |
| `delete` | `item list`, then `item delete <id>` |
| `share` | `item list`, then `item share <id> --emails <addresses> --expires-in <seconds>s`, with `--view-once` for a share that opens once |

The reads ask for `--format json`. In that format `op` prints a field's value without `--reveal`, a flag that `op`
has only from version 2.30.0.

An `add`, a `change`, an `archive` and a `delete` return the item's id, which the record of secret uses needs, and a
`share` returns it beside the link. A `change`, an `archive`, a `delete` and a `share` have it from the list. An `add`
asks `item create` for JSON and reads the `id` of the item it answers with.

An `add` makes an item of the category `LOGIN`. A field is concealed or plain as the caller says. A `change` sets
the value of the first field with the label and keeps the field's type. When no field has the label, the `change`
adds one.

`op` must be version 2.18.0 or later, the first that takes a service account's token. A `change` needs 2.23.0, the
first that takes an item's JSON on standard input for an edit.

## A title names one item

The backend lets two items carry one title. So `Op` lists the vault's items, takes the one whose title is equal, and
calls `op` with that item's id. With no such item, or with two, nothing is read or written. An `add` also counts the
archived items, so a title in the archive is refused.

## Failure

| Case | The error's text |
| --- | --- |
| No item has the title | `No item is titled "<title>" in this install's vault.` |
| Two items have the title | `2 items are titled "<title>"` |
| The item has no field with the label, or that field has no value | `"<title>" has no field "<label>"` |
| An `add` meets a title that an item carries | `An item is already titled "<title>" in this install's vault.` |
| `op` does not start, does not end in 30 seconds, or fails | `The secrets backend did not answer: <line>. Nothing was read.` |
| An `add` or a `change` sent its item and `op` did not start or failed | `The write to "<title>" failed: <reason>.` |
| A write was sent and `op` did not end in 30 seconds, or an `add`'s answer holds no id | `The secrets backend did not answer. "<title>" may or may not have been changed. List the vault to see.` |
| A value `use` read is shorter than 8 characters | `The value of "<title>" is too short to be used` |

`<line>` is the last line `op` wrote to standard error. The core does not sort failures by that text: a refused
token, no network and a request limit all take this path, and so do an `archive`, a `delete` and a `share` that
`op` refuses. Before the line leaves the backend, the token becomes `«redacted-secret»`.

A call that sends an item, the write of an `add` or a `change`, does not read `op`'s standard error at all, and no
error, log line or row holds any of it. `op` may repeat its input in a spelling that no mask knows. `<reason>` is
what the core knows without that text: `op did not start: <cause>`, or `op ended with exit status: <code>`. So
the agent learns that the write failed and not why, whether a limit, a missing right or a refused field.

## `lina-core secrets check`

```
lina-core secrets check --secrets <vault>
```

Run it after you put `LINA_SECRETS_TOKEN` into the core's environment. It reads that variable, `PATH` and `HOME`,
and needs no store. It lists the vault once and prints the number of items:

```
items 12
```

When the token reaches more than one vault, a second line says how many, since the install needs one:

```
vaults 3
```

A failure prints the error's text after `lina-core: ` on standard error and exits 1.

## Not built

- A `change` does not refuse an item that has a passkey, though the design asks for it. `op` overwrites the passkey
  when an item is edited from JSON, and its documentation does not say how an item's JSON shows a passkey. A person
  restores the earlier version from the item's history in the backend's app.
- No test runs the real `op`. The tests run `crates/lina-core/tests/fixtures/op`, a script that answers as the
  documentation says `op` does. So the first `lina-core secrets check` of an install is the first call of the real
  program.
