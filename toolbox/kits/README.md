# Work kits

> Architecture: [Library](../../docs/ARCHITECTURE.md#library-larnax)

A work kit is what a LINA Worker run is given for its task's kind of work. Each kit is one folder, `toolbox/kits/<kind>/`, with four parts.

| Part | Where | What it holds |
| --- | --- | --- |
| Skills | Folders in [`../skills/`](../skills/) that the manifest names | The way into the kit: `SKILL.md` files, playbooks and principles. Skills stay in one place, so two kits can share one. |
| Code | `scripts/` in the kit's skill folders | Scripts, checks and small tools the skills call. A skill's files reach the core and the run at one version, so a run can try the check the core runs again. |
| Manifest | `manifest.yaml` | What the kit needs and what it may do. |
| Sample config | `config.sample.yaml` | A YAML mapping a new user can run the kit with. One owner's accounts, characters and thresholds are owner data in core storage and never sit in the kit. |

A kit changes only through a pull request. Nothing creates or edits one at runtime.

## The manifest

`kits::parse` (`core/src/kits.rs`) reads a manifest from the text the build holds and opens no file. Every key is required except `writes` and `unavailable`, and an unknown key is refused, so a kit states what it does not use with an empty value.

```yaml
kind: sample
skills:
  entry: [start]
  listed: [measure]
  on_request: [panel]
  never: [desk-only]
tools: [read, bash]
machine: {gpu_memory: 24000}
outbound: [rental.example]
writes: [upload]
secrets: [RENTAL_KEY]
spend_limit: budget
paid_tools:
  - {tool: gpu.rent, service: rental, kind: metered, price: {per_gpu_minute: 20000}}
ask_first: [rent_gpu]
checks:
  proof: [artifacts, {rerun: measure/scripts/sizes.sh}]
  judged: [vote]
result: {artifacts: [images]}
origin: {source: lina, commit: lina, approval: merge, sandbox: true}
```

| Key | Meaning |
| --- | --- |
| `kind` | The kind of work. It equals the folder name. |
| `unavailable` | Optional `{code, reason}` for a kit no run may use yet, such as one whose service terms are not confirmed. The core refuses its tasks and its queued runs with both values. Without the key the kit is available. |
| `skills.entry` | Skills that are always on, through the worker prompt. At least one. |
| `skills.listed` | Skills in the run's skill list: names, or `all` for every skill the core ships except the entry skills of the other kits. |
| `skills.on_request` | Skills given only to a run whose task names them. |
| `skills.never` | Skills no run of this kit is given, also when another skill calls them. |
| `tools` | The tools the kit's skills use. |
| `machine` | What the machine must have, in the fields a task's needs use (`os`, `memory` and `gpu_memory` in MiB, `permissions`, `steady`, `fast_link`). `{}` for none. |
| `outbound` | Hosts a run may send to, besides the core and the model gateway. It covers sending only: what a run may read is a separate matter the manifest does not state. |
| `writes` | Optional list of operations implemented by trusted adapters. Omitting it allows no kit writes. The code kit declares `git_push`, `pull_request` and `merge`. The image kit declares `upload`, `mail_send`, `message_send` and `order_place`. Only `upload` is card-free over worker HTTP. The browser kit declares none, so nothing a page says can add one. A mail or message lists its files under `attachments`, each as `{name, content}` with the content in base64; a link, a path or another field name for files is refused, because the approval would not cover the file. A recipient is a text or `{email, name}`, alone or in a list, and `recipients` may group them as `{to, cc, bcc}`; one written as a field name is refused, because the card would not show it. |
| `secrets` | Names of the secrets the kit reads. The owner's config says which stored secret each name is. |
| `spend_limit` | `none` when the kit makes no paid call, `budget` when its paid calls run inside the budgets the person set. |
| `paid_tools` | Each paid tool with how its cost is estimated. The spend gate owns the shape of an entry. |
| `ask_first` | Steps a run takes only when its task allows them. |
| `checks.proof` | Deterministic checks the core runs again or verifies itself: `forge` (the forge's check of the branch), `artifacts` (the files the result names), `rerun: <skill>/<path>` (a script one of the kit's skills ships, by its path under [`../skills/`](../skills/)). |
| `checks.judged` | Checks a model judges, by name. |
| `result.artifacts` | What a finished run names under `artifacts` in `RESULT.md`. |
| `origin` | Where the kit comes from. A kit in this folder gives exactly the four values above. A plugin gives an https `source`, the full `commit` it is pinned to, `approval: owner` and `sandbox: true`. |

Rules the parser holds:

- A name (a kind, skill, tool, secret, step, check or artifact) is 1 to 64 ASCII letters, digits, `.`, `_` and `-`, and starts with a letter or digit. It is a YAML string, so a name such as `123` or `null` is written in quotes.
- A skill stands in one of the four skill lists, once.
- A host is a name and nothing else: no scheme, port, path or wildcard. It is at most 253 characters, in labels of 1 to 63 letters, digits and `-` that neither start nor end with `-`, and it is a name a URL can carry. It is no address, so its last label is not a number, and no name of this machine or its private network (a single label, `localhost`, `.local`, `.internal`, `.home.arpa`). It is held in lowercase, so two spellings that differ only in case are one host.
- `spend_limit: none` goes with `paid_tools: []`, and `budget` with at least one paid tool.
- `checks` names at least one check. A check a model judges can only be written under `judged`, so it is recorded as judged and never counts as proof.
- A `rerun` script belongs to a skill the kit gives a run. Its path is names joined by `/`, so it stays inside that skill's folder. The manifest names the script only, with no arguments.

## What the manifest does not do

A manifest declares. It approves nothing and runs nothing.

- **Spending.** `spend_limit` is a reference to the person's budgets and sets no amount. The parser reads `paid_tools` by the spend gate's rules into the gate's own form, so an entry the gate would refuse fails the kit. A declared tool is only priced: whether a call runs is the spend gate's decision.
- **Sending.** `outbound` names candidates. The node matches `writes` against the [actual request](../../docs/core/nodes.md#worker-outbound-gate). Listing an operation cannot remove its approval requirement.
- **Browser profiles.** No key names one, in a manifest or a config. A task names an account in `plan`, the core finds its profile and keeps it in `needs.browser`, and only the node that holds the profile knows its folder.
- **Outward steps.** `ask_first` names the steps. Whether a run may take one is for its task to say.

The manifest is the ceiling, and the owner's config chooses inside it. A config says which stored secret a declared name is, which declared paid tools and sources are on, and the owner's order and thresholds. It adds no host, paid tool, secret name or machine permission: those come from the manifest alone, and a kit gains one through a pull request.

## Which skills a run is given

`Skills::gives(name, requested, kits)` answers for one skill, where `requested` holds the skills the task names and `kits` are the kits shipped beside this one (`kits::bundled()`):

1. A skill under `never` is not given.
2. A skill under `entry` is given.
3. A skill under `on_request` is given only when the task names it.
4. When `listed` is `all`, any other skill is given unless another kit names it under `entry`. A skill another kit only lists is still given.
5. When `listed` holds names, any other skill is given only when `listed` names it.

The same answer applies to a skill another skill calls.

## The check on this folder

`core/tests/kits.rs` reads every kit folder here and fails when one lacks a part: a manifest that parses, a sample config that is a YAML mapping, a skill folder for each name in the four skill lists, and the file of each `rerun` script. It parses the example above too. `kits::bundled()` holds the manifest of every kit folder here, and the same tests fail when a folder is missing from it, so a new kit adds its manifest there.

The kit tests check relative Markdown links starting with `./` or `../` in skill pages and explicit principle names. They also flag links to skills the same kit never provides. References in ordinary prose can be missed.

## What a change reaches

A skill such as `principle-prove-it-works` is shared, so a change made for one kit changes the others. From the checkout, list what a change reaches:

```sh
cargo run -p lina-core --bin lina-core -- library impact toolbox/skills/principle-prove-it-works/SKILL.md
```

The answer comes from the manifests and the pages, so there is no list to keep. `skills` holds the changed skills and every skill that leads to one of them, `kits` the kinds of work whose runs are given a changed skill (`other` is a run no kit claims), `pages` the pages outside `skills/` that changed or name one, and `checks` the scripts to run again. A page that builds a path from a placeholder such as `../<name>/SKILL.md` counts as leading to every skill. When the readers of a changed file cannot be told, `everything` says why and the answer holds every skill and kit.

## What a step can open

```sh
cargo run -p lina-core --bin lina-core -- library offer operations operations-health
```

This lists what a run of a kind of work (`other` is a run no kit claims) chooses among once a step has opened the skills named after it. `open` holds the entry skills and those, `offered` the skills they name with each one's `description`, `held` the rest the run is given, and `withheld` what was named and the run is not given. A `description` says when the skill applies and what to do then. The tests compare representative previews with worker packages and check that each of the 24 principles has a description and a body. For `other`, the preview rejects requests that the worker refuses or routes to the operations or research kit.

## Results to run again

A result of a check stands only while what it was run on is the same. Write down each result with the skills and kinds of work it was run on, and the conditions it was run under:

```json
[{"check": "a restart that fails its health check is rolled back", "passed": true,
  "skills": ["operations-change"], "kits": ["operations"],
  "conditions": {"permission to restart": "granted"}}]
```

`library record <results file>` prints them with a digest of each library file’s contents and executable status and the core's version. Keep that as the evidence. Before you rely on it, write the conditions as they are now as one JSON object and run `library recheck <evidence file> <conditions file>`. It prints the results that stand and those to run again with the reasons, and fails when there is one to run again.

| What differs | Results to run again |
| --- | --- |
| A library file | Those whose skills or kinds of work the change reaches |
| A condition's value, or it is not given now | Those run under it |
| A condition no result names, the core's version, or a file whose readers cannot be told | All |
| The result did not pass, a stopped one included | That one |
| The result names no skill and no kind of work, and the library changed | That one |
| An `other` result lists no skills, and a skill changed | That one, since extra skills can be requested |

Use the checkout that built the binary. The commands trust the declared inputs. For `other`, list all extra skills used by the check. Keep secrets out of conditions because the output includes their values. A new development commit can change the core version and require all checks to run again.

These commands read files and print. They change no run, goal or library file, and the core never reads their answer.
