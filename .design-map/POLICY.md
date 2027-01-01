# LINA design map

[Cards](map.json) own the acceptance criteria for mapped work. [Decisions](decisions.json)
connect them to settled choices and open questions. The [summary](../docs/DESIGN-MAP.md)
is generated. Edit the inputs and keep the [manifesto](../docs/MANIFESTO.md) authoritative.
Reserve [decision records](../docs/decisions/README.md) for durable boundaries. Keep feature
details on cards instead of adding long specifications.

## Before implementation

1. Check `dialogue: aligned` and make sure no open `gate` names the card. Agreement on the design
   says nothing about whether the code runs.
2. Open or reuse a [tracking issue](../docs/development/delivery.md). `design-map issue open <id>`
   opens one in English under the card's GitHub milestone and records its number in `issues`.
   Check the issue's state, completion criteria, labels and milestone before starting.
3. Run `design-map brief <id> --agent` or read the card, linked decisions and [evidence](evidence/)
   directly. Match each mechanism to the code and tests under `live_paths`. Exclude `ignore_paths`.
   Explain how the change preserves each `must_keep` and avoids each `not_enough` case.
4. Write failing tests for the `(test)` criteria first. Run the `(check)` criteria on the result.
   Preserve [checks waiting for Psyche](../docs/development/not-running-yet.md). App checks
   alone cannot prove a working server, node or Telegram bridge.

Automatic masking of content is off until the owner names a rule for it
([LINA 0004](../docs/decisions/0004-personal-and-team-authority.md#the-constitution)). A criterion that adds a block, a mask or an approval, or
switches one on again, needs [paired tests](../docs/development/delivery.md#blocks-masks-and-approvals):
the harm it must stop and the normal use it must let through. Stopping normal use is a P1 defect. A criterion adds no
constraint on security, ethics, terms of use, expiry or cascading deletion that the owner did not ask for.

## Updating a card

Keep the scene within 140 characters, each bullet within 110 and each gap or decision line
within 160. Every live path must exist. Cover all root Cargo workspace members in the module
paths. Cite external sources in `evidence/` and state what each comparison leaves untested.

Every card names one of the `milestones` in the map, each tied to the open GitHub milestone of
the same title. Choose the one in which the last `done_when` criterion can pass. Single issues
on the card may belong to an earlier or later one.

A card's `adrs` are LINA record numbers. In text, write `LINA 0004` or `Psyche 0004`.

Close the issue with `Closes #<n>` in the pull request. Keep the card. The one exception is a card whose owner changes:
when Psyche takes the work over, or two cards merge, remove it in the same change that records where it went in
[decisions](decisions.json), and move its remaining LINA criteria, questions and issues to the card that keeps them.
Open LINA issues about a moved part stay open until Psyche's part is connected or an issue there replaces them. Set `verified` only
when `proof` names the tested `commit`, the date in `checked_at` and passing results in `evidence`.
Until then, describe the remaining work in `current_gap`.

## Regenerate and check

Use Node 24 and the [Daedalus CLI](https://github.com/thisisjun786/t3-daedalus) from the
repository root. The following commands use the same revision as Lint and Verify Card.

```sh
kit=$(mktemp -d)
git init "$kit"
git -C "$kit" fetch --depth 1 https://github.com/thisisjun786/t3-daedalus.git 451ad2206a3f13f2605eb626dee8149ba0630326
git -C "$kit" checkout --detach FETCH_HEAD
node "$kit/bin/daedalus.mjs" build --write-doc
node "$kit/bin/daedalus.mjs" check --dir . --check-doc
```

For the optional global CLI, run `npm i -g git+https://github.com/thisisjun786/t3-daedalus.git#451ad2206a3f13f2605eb626dee8149ba0630326`.
Then use `daedalus build --write-doc` and `daedalus check --check-doc`.
The local viewer in `.design-map/dist/` stays out of version control.
