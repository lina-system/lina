# `secrets`

`secrets` lists, adds, changes, archives, deletes and shares one item of the install's vault, the one `lina-core serve
--secrets <vault>` names ([the secrets design](../../design/secrets.md)). No action returns a value: `list` gives
titles and labels, a write and a delete give their data, and a share gives a link. An agent calls `list`, `add`,
`change` and `archive` by itself and asks nobody. `delete` and `share` [ask the person first](#delete-and-share).

`action` is `list`, `add`, `change`, `archive`, `delete` or `share`, and `title` is the item's exact title. `list`
without a title lists the titles of the vault's items, and with one the labels of that item's fields. `add` takes
`fields`, one or more, and makes one item with them; a title an item of the vault already carries, an archived one
included, is refused. `change` takes one `field` and sets it on the item, made when the item has none of that label.
`archive` moves the item to the vault's archive, from where the person restores it in the vault's own app. `delete`
moves the item to the backend's Recently Deleted, where it is gone after 30 days. `share` takes `addresses`, one or
more and none empty, `expires_in` in seconds, 604800 (7 days) unless given, and `once`, false unless given, and makes
a link to a copy of the item that opens only for those addresses; with `once` it opens for one view. No action takes a
list of titles, a pattern or "all". Two writes of one reply run one after the other in the backend, so a `change`
never loses the field another `change` of the same item set ([secrets.md](../secrets.md#how-op-runs)).

A field has a `label` and a `source`, where its value comes from:

| Source | The value | Stored as |
| --- | --- | --- |
| `generate` | 32 random letters and digits the core makes | concealed |
| `file` with `path` | the UTF-8 text of the file at `path` in the conversation's scratch folder, less one line end | concealed |
| `text` with `text` | the call's text, for a field that is not secret, such as a user name or an address | plain |
| `text` with `text` and `concealed: true` | the call's text, a value the person typed in the conversation and asked to have stored | concealed |

The scratch folder is `scratch/<conversation>` in the LINA home, the `TMPDIR` of [`terminal`](terminal.md) and, for a
turn of an app conversation on the engine, of the engine and each command it runs ([engine.md](../engine.md#the-engines-environment)), so a
command writes a credential it got from a service there and the next call stores it. `path` is resolved in that folder
with its symlinks followed, and a path that ends outside it is refused: the tool reads and removes no other file. A
call with a `file` source names the file to the round, so it never runs beside a `terminal` call of the same reply and
starts after one that comes before it ([The tool round](../tools.md#the-tool-round)). The core removes the file once the backend has made the write; a
removal that fails leaves it in the folder, which the core removes 30 days after its last write. After a refusal the
file stays, so an agent whose title was taken can call again with another title.

## Delete and share

Each `delete` and each `share` asks the person by an approval before it runs ([questions.md](../questions.md)).
`target` is the item's title, `action_summary` and `code` are `secret_delete` or `secret_share`, and `data` is:

| Code | `data` |
| --- | --- |
| `secret_delete` | `title`, `vault` |
| `secret_share` | `title`, `vault`, `addresses`, `expires_in`, `once` |

The core writes no words for the card, and `data` never holds a field's label or a value. No setting lets a call
through. Only a yes on the card, or on the to-do an unanswered approval becomes
([questions.md](../questions.md#when-nobody-answers)), runs it. The yes is bound to the hash of the call's name and
arguments, so it cannot be spent on another title or another address. A call the tool refuses before it reaches the
vault asks nothing.

## The results

| Call | Result |
| --- | --- |
| `list` | `{"titles": [...]}` |
| `list` with a title | `{"title": "<title>", "fields": [...]}`, the item's labels |
| `add` | `{"action": "add", "title": "<title>", "fields": [...], "vault": "<vault>"}`, the labels of the fields it made |
| `change` | `{"action": "change", "title": "<title>", "fields": ["<label>"], "vault": "<vault>"}` |
| `archive` | `{"action": "archive", "title": "<title>", "vault": "<vault>", "restorable": true}` |
| `delete`, after a yes | `{"action": "delete", "title": "<title>", "vault": "<vault>"}` |
| `share`, after a yes | `{"action": "share", "title": "<title>", "link": "<link>"}` |

A write's result is its data and nothing else: the core writes no sentence for the person. The agent says in its reply
which item it was and what was done to it, in its own words, as the base text tells it to tell the person afterwards
what it did ([`how-lina-works.md`](../../../library/base/how-lina-works.md), section 2).

The agent gives a share's link to the person, who sends it.

A refusal is `{"error": ...}` with one of these, and nothing is written in the vault:

| When | The error |
| --- | --- |
| secrets are off | `Secrets are off on this install. The operator starts the core with --secrets and LINA_SECRETS_TOKEN.` |
| the arguments do not parse: an unknown action, a write with no title, a source without its `path` or `text` | `secrets arguments: <reason>` |
| an `add` with no field | `add needs at least one field` |
| a `share` with no address, or with an empty one | `share needs at least one address, and no empty one` |
| an empty title or label | `a write needs a title, and each of its fields a label` |
| a `file` outside the scratch folder, also while that folder does not exist | `<path> is not in this conversation's scratch folder ($TMPDIR)` |
| a `file` that does not exist or cannot be read | `could not read <path>: <reason>` |
| a `file` that is not UTF-8 | `<path> is not UTF-8 text` |
| no item carries the title, on `change`, `archive`, `delete`, `share` or `list` with a title | `No item is titled "<title>" in this install's vault.` |
| two or more items carry the title, on `change`, `archive`, `delete`, `share` or `list` with a title | `<count> items are titled "<title>"` |
| an `add` whose title an item carries | `An item is already titled "<title>" in this install's vault.` |
| `op` did not start, did not end in 30 seconds on a read, or failed, on a call that sends no item | `The secrets backend did not answer: <line>. Nothing was read.` |
| an `add` or a `change` sent its item and `op` did not start or failed | `The write to "<title>" failed: <reason>.` |

`<line>` is the last line `op` wrote to standard error, with the token masked. On a call that sends an item the core
does not read `op`'s standard error, since `op` may repeat the item's values in it, so `<reason>` is `op did not start:
<cause>` or `op ended with exit status: <code>` ([secrets.md](../secrets.md#failure)). After that refusal the core
writes no record and no decision, and a `file` source's file stays.

A write that was sent and got no answer is not a refusal: the item may or may not have been written. That is a write
whose `op` did not end in 30 seconds, or an `add` whose answer holds no item id. The error is `The secrets backend did
not answer. "<title>" may or may not have been changed. List the vault to see.` The core does not send the write
again, writes no record and no decision, and a `file` source's file stays.

## What a write records

After the backend made the write, one transaction of the turn's agent writes the record in `work.secret_uses`
([work.md](../work.md#the-record-of-secret-uses)): one row for each field of an `add`, one for the field of a
`change` and one for an `archive`, each with the title, the item's id the backend returned, the label, the vault and
the call. In a goal's conversation the same transaction writes the write's data as a decision of the goal, the
agent's with tier 2, in `work.decisions.data` in place of a sentence ([work.md](../work.md)), and the same data as a
notice about the goal (lina#1655, [notices.md](../notices.md)); a write in a conversation writes no notice. When
that transaction fails the result is `the store failed; the core's log has the detail`, though the write was made. A
`list` and a refusal record nothing.

After a yes and the backend's answer, a `delete` and a `share` each write one row, with the title, the item's id, the
vault and the call; a `share`'s row holds the addresses in `shared_with`. Neither writes a decision of a goal. After a
no, or a refusal, no row is written. The approval and its answer stay on the call's row
([questions.md](../questions.md#in-the-history)).

No value is in the call's preview, which is the action and the title, in a result, in a row of the record or the
decisions, or in a log line. A value is a `Secret` from the moment the source is read, and only the backend opens it.
The call's arguments are stored as every call's are, so a `text` value stays where the person's own message already
has it; a `generate` or `file` value is never in them.

## Where it is offered

Every turn of a conversation and of a goal's session is offered `secrets` ([goal.md](../goal.md#the-tools)), also when
secrets are off, so an agent asked to sign in can say why it cannot. Every action then answers the off sentence. A
voice check offers it only when it is given a vault and its token, or `--all-tools on` ([voice.md](../voice.md)). An
install started with `--secrets <vault>` and `LINA_SECRETS_TOKEN` reaches its vault through `op`, run with the core's
`PATH` and `HOME` ([secrets.md](../secrets.md)). A build with the `test-tools` feature reaches the stand-in that keeps
its items in memory in place of `op` only when `LINA_CORE_STAND_IN` names a file of its items, as the integration
tests do.
