# Repository scripts

Scripts for CI, releases and local development. They are not part of the product. Their tests are in [tests/ci](../tests/AGENTS.md), and [ci.md](../docs/development/ci.md) explains the jobs that call them.

## Where to look

| Task | Path |
| --- | --- |
| Find or change a lint rule | `scripts/ci/check_*`, called by the `Lint` job in `.github/workflows/ci.yml` |
| Decide which CI jobs a changed file starts | `scripts/ci/classify_changes.py` |
| Change the merge gates | `scripts/ci/codex_review_gate.py` |
| Run Rust tests the way CI does | `scripts/ci/cargo_test_parallel.py` |
| Read SQL or Rust for the domain boundary check | `scripts/ci/domain_sql.py`, `scripts/ci/domain_rust.py` |
| Change what a server release holds | `scripts/release/pack_server.sh`, the only definition of the archive's layout |
| Test an install or an upgrade | `scripts/release/check_install.sh`, which runs `scripts/release/check_upgrade.sh` |
| List the checks for your change | `scripts/dev/verify_plan.py` |
| Reserve ports for several worktrees | `scripts/dev/worktree_registry.py` |
| Build and run LINA on one Mac | `scripts/dev/up-local.sh` ([guide](../docs/operations/one-mac.md)) |
| Run a core with a scripted model | `scripts/mock-core.sh` ([mock.md](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/mock.md)) |
| Run a whole goal with a real model | `scripts/dev/worker_goal.sh` ([grade.md](../docs/core/grade.md#collect-a-live-run)) |
| Change the documentation viewer | `scripts/docs-viewer/` ([guide](../docs/development/docs-viewer.md)) |

## Conventions

- **Python scripts use the standard library only.** The exception is `scripts/ci/pr_trend.py`, whose workflow installs `ruamel.yaml`.
- **Two import styles.** A script run as a file imports its neighbours by bare name, as the domain checks do. `revert_run.py` and `pr_trend.py` import `scripts.ci.<name>`, so run them from the root with `python3 -m scripts.ci.<name>`.
- **The default branch** comes from `default_ref` in `scripts/trunk.py`. It works while the trunk is renamed from `dev` to `main`.
- **A new check** needs a step in the `Lint` job, a test in `tests/ci/` and a mention in `docs/development/ci.md`. Name it `check_*`: the classifier then knows that the core and engine tests do not need to run for it.
- **Most Python checks take the checkout as an option** (`--root` or `--repo`), so that a test can run them on a small tree.
- **An error says how to fix the problem.** Follow the messages of the checks that exist.

## Anti-patterns

- **Relying on CI to test `scripts/release/`, `scripts/trunk.py`, `verify_plan.py` or `worktree_registry.py`.** A pull request that changes only these does not start `CI script tests`, although their tests are in `tests/ci/`. Run them yourself.
- **Taking `verify_plan.py` for the full list.** It plans a few quick checks. It has no command for the `contract`, `browser`, `talk`, `glasses` and `engine_rs` lanes, and runs no Rust tests.
- **Importing a new file into a script that a workflow runs alone.** Several workflows check out only the files under `sparse-checkout`. Add the new file there too.
- **Adding an entry to `.github/domain-boundary-allowlist.txt` to pass.** It holds old debt. When you remove a crossing, run the check with `--shrink`, since an unused entry fails too.
- **Naming a Rust version in a script.** `scripts/ci/check_rust_toolchain_pin.sh` allows it only in `rust-toolchain.toml`.
- **Running `scripts/ci/browser-apt.sh` as a program.** It defines `install_browsers` and changes the machine's apt sources. CI jobs load it with `source`.
- **Running `scripts/rename-engine.mjs`.** It did a rename that is finished, and the folders it looks for are gone. `docs/development/modules.md` keeps it on record.
- **Publishing the output of `worker_goal.sh`.** It holds credentials. Use a new, disposable store and a folder outside the checkout.

## Commands

From the repository root:

```sh
python3 scripts/dev/verify_plan.py
bash scripts/ci/check_agent_text.sh
ruff check .
python3 -m pytest tests/ci -q
bun test scripts/docs-viewer
```

`verify_plan.py` prints the plan and runs it with `--run`. `tests/ci/` needs `pytest` and `ruamel.yaml`.
