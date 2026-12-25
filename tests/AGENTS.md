# Shared tests

Tests and test tools that belong to no single module. Tests of the core are in [core/tests](../core/tests/AGENTS.md), and browser specs of the web app are in `apps/web/tests/`.

## Where to look

| Task | Path |
| --- | --- |
| Test a script of `scripts/ci/`, `scripts/dev/` or `scripts/release/` | `tests/ci/`, usually `test_<script>.py` |
| Test which jobs a workflow starts | `tests/ci/test_ci_stages.py`, `tests/ci/test_merge_group_lanes.py`, `tests/ci/test_release_workflow.py` |
| Evaluate a workflow's `if:` in a test | `tests/ci/_gha_expr.py` |
| Add a browser task | `tests/browser/src/tasks/`, with the types in `tests/browser/src/model.ts` |
| Change how a browser under test is driven | `tests/browser/src/targets/` |
| Add a scripted model reply for Rust tests | `Reply` in `tests/mock-gateway/src/lib.rs` |
| Add a step to the JSON script | `Step` in `tests/mock-gateway/src/main.rs`, and [mock.md](../docs/core/mock.md) |
| Check a design prototype by replay | `tests/design-eval/` ([README](design-eval/README.md)) |

[browser.md](../docs/core/browser.md) explains the browser suite: its groups, targets and options.

## Conventions

- **`tests/ci/`** uses `pytest` and `ruamel.yaml` only, the two packages CI installs. Most check tests build a small tree or Git repository in `tmp_path` and run the real script on it.
- **`tests/browser/`** is an npm package of its own. Node 24 runs its TypeScript directly.
- **`services/browser/test/` imports files from `tests/browser/src/`**, such as `gate.ts` and `world.ts`. CI does not run those tests, so run `npm test` in `services/browser/` after you change a shared file.
- **`tests/mock-gateway/`** is the crate `lina-mock-magpie` of the root Cargo workspace. Core tests use it as a library. The engine's tests and `scripts/mock-core.sh` use the built program.
- **`tests/design-eval/`** needs no packages. All people, results and recordings in it are invented, so its results say nothing about a real model. Its folders share `tests/design-eval/shared/` and the replay in `tests/design-eval/correction/`.

## Anti-patterns

- **Running `pytest` directly.** Tests that import `scripts.ci` fail with `No module named 'scripts'`. Use `python3 -m pytest` from the repository root.
- **Writing into the checkout.** `.github/actions/check-clean-worktree` fails the job when a test leaves a file behind. Use a temporary folder.
- **Working around `Unsupported` in a workflow test.** It means `_gha_expr.py` does not know the expression. Add the construct there, so that the test still reads the real workflow.
- **Adding an anti-slop rule without both kinds of example.** `tests/ci/test_check_anti_slop.py` requires code each rule must catch and code it must allow.
- **Writing a fixture's value into a browser task's solution.** Values come from the seed, and the self-tests run the suite again with another seed.
- **A browser check that passes when nothing was done, or that trusts what the target says.** Read the end state of the world. The self-tests run a target that does nothing, and every task must fail.
- **Matching the wording of a browser tool in a check.** Use the `kind` of the observation. Wording differs between targets.
- **Letting a mock script run out.** The gateway answers `400`, which the core does not retry. Give one reply for each model request.

## Commands

From the repository root. The first needs the two Python packages above.

```sh
python3 -m pytest tests/ci -q
node --test "tests/design-eval/**/*.test.mjs"
cargo test --locked -p lina-mock-magpie
```

From `tests/browser/`, after `npm ci` and `npx playwright-core install chromium`:

```sh
npm run check
npm test
node src/cli.ts --target fixture-reference --group act --out <file outside the checkout>
```
