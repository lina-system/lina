# Toolbox (Larnax)

The playbooks, work kits, skills and scenarios LINA ships. [README](README.md) says how each kind is loaded, and the [Larnax guide](LIBRARY-GUIDE.md) helps decide what to add.

## Where to look

| Task | Path |
| --- | --- |
| Change how a request is sorted | `toolbox/workflows/index.yaml`, then the part in `toolbox/workflows/how/` or `toolbox/workflows/what/` |
| Change what a kit needs or may do | `manifest.yaml` in the kit's folder ([format](kits/README.md)) |
| Add or change a scenario | `toolbox/scenarios/` ([format](scenarios/README.md)) |
| Record why an outside service is on or off | `toolbox/reviews/` ([format](reviews/README.md)) |
| Rules for a worker's subagents in the code kit | `toolbox/skills/follow-playbook/worker.md` |
| Rules for a report in Korean | `toolbox/skills/report-document/` |
| The code that reads these files | `core/src/platform/assets/` |
| How a kit becomes a worker's package | `core/src/goals/kit.rs`, `core/src/goals/kit/` |

## Conventions

- **Two ways to load.** Workflows, scenarios and kit manifests are compiled into `lina-core`, so an edit needs a new build. Skills are read from disk, from `skills/` in the LINA home. A few skill files are compiled in as well: search `core/src/` for `include_str!` with `toolbox/skills`.
- **Everything under `toolbox/skills/` ships.** `scripts/release/pack_server.sh` copies the whole folder into the server archive. Keep notes and scratch files out.
- **A new skill** needs a case in `scripts/dev/skill_reach_cases.json`, with one request that should find it and one that should not. This also holds for a skill with `disable-model-invocation: true`.
- **`session-note`** is required for every skill without `disable-model-invocation: true`. It needs a Korean cue and at most 100 characters. The core cuts a longer line.
- **The code kit takes every skill** (`listed: all`), except the entry skills of other kits. If a new skill is not for workers, name it under `never` in `toolbox/kits/code/manifest.yaml`.
- **A new kit** also needs its manifest in `kits::bundled()` in `core/src/platform/assets/kits.rs`. `core/tests/kits.rs` compares that list with the folders.
- **Skill scripts** keep their test beside them as `<name>.test.mjs`, run by plain Node. `follow-playbook` (Bun) and `statechart` (its own npm package) have their own CI steps.

## Anti-patterns

- **Adding a list item to a playbook part without checking `goal:`.** The front matter picks a goal's criteria by item number, counted from 1. An item added in the middle shifts them without an error (`core/src/platform/assets/playbook.rs`).
- **Adding a `.test.ts` file to another skill.** `scripts/ci/check_library_tests.py` accepts it as a test, but no CI step runs it.
- **Shipping a script with no test.** The same check fails, unless the script is listed in its `UNTESTED` with a reason.
- **Changing a scenario without raising `version`, or deleting one without adding its ID to `retired.txt`.** `scripts/ci/check_scenarios.py` compares with the base commit.
- **Copying a coding skill to a second folder.** `scripts/ci/check_skill_homes.py` allows one home for each.
- **Linking from a skill to one its kit does not give.** `core/tests/kits/refs.rs` fails on it, and on a link or principle name that leads nowhere.
- **Changing a shared skill for one kit only.** Every kit that lists it gets the change. See what it reaches with `library impact`, below.
- **Changing how `toolbox/skills/report-document/scripts/check.mjs` counts length on its own.** `core/src/adapters/tools/report/length.rs` counts the same way. Both are tested on `length-cases.json`.
- **Putting an account, a real person's data or a secret in a kit or scenario.** That is owner data in core storage. The scenario loader refuses only the shapes it knows, so read the text too.

## Commands

From the repository root:

```sh
python3 scripts/ci/check_library_tests.py
python3 scripts/ci/check_skill_homes.py
python3 scripts/dev/skill_reach.py --check-reach
node --test "toolbox/skills/*/scripts/**/*.test.mjs"
cargo test --locked -p lina-core --test kits
cargo test --locked -p lina-core --lib platform::assets
cargo run -p lina-core --bin lina-core -- library impact toolbox/skills/tdd/SKILL.md
```
