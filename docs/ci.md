# CI

LINA runs a small CI of its own.

## What runs

GitHub Actions reads only `.github/workflows/`. It holds `ci.yml` ("CI"), which runs on pull requests into `dev` or `main`, on pushes to `dev`, and by manual dispatch. None of its jobs uses an upstream organisation secret, runner or app; where the jobs run is in [Runners](#runners). A pull request starts one workflow run. `honcho.yml` checks, tests and builds the vendored Honcho server in `services/honcho/` ([honcho.md](honcho.md)). `lcm-x.yml` checks the vendored LCM-X context engine in `plugins/context_engine/lcm-x/` and runs its own test suite against the LINA tree ([lcm-x.md](lcm-x.md)). Both start by hand only (`workflow_dispatch`): they test the Python tree, and the Rust core does not wait on them (#1715). `cargo-deny.yml` checks the Rust dependencies ([cargo-deny](#cargo-deny)). `codex-review-gate.yml` ("Merge gates") sets the `Codex review`, `Linked issue` and `dev green` commit statuses on a pull request's head ([Required checks](#required-checks)). `merge-gate-signal.yml` ("Merge gate signal") starts on a pull request's own events into `dev` and does nothing, so Merge gates can follow that run.

Like upstream `ci.yaml`, the first job (`Detect affected areas`) classifies the diff once with `scripts/ci/classify_changes.py`, and a lane the change cannot affect starts no runner. A pull request that touches only prose (`*.md` outside `skills/`, `docs/`) runs no test slices. A manual run has no diff, so every lane runs. A push to `dev` has no diff either. Every lane runs except the eight Linux shards, because the merge queue already ran those on the same commit, and the macOS-marked Python tests, which a push skips (#1715). `detect` forces the `python` and `rust` outputs false on that push, so those jobs do not start. A `.github/` change turns every lane on, and that push rule still applies.

| Job (check name) | Runs when | What it does | Comes from upstream |
| --- | --- | --- | --- |
| Detect affected areas | always | Picks the lanes below | `ci.yaml`, job `detect` |
| **Lint** (required) | always | `ruff check .` with the ruff version pinned by `scripts/code_health` | `lint.yml`, job "ruff enforcement (blocking)" |
| Python tests (Linux n/8) | `python` lane, except a push to `dev` | `scripts/run_tests.sh --provides node,gh` on Ubuntu, in 8 slices (a pull request head runs only the test files its diff selects, see below), with the per-file duration cache (`test_durations.json`; pull requests and the merge queue read it, a manual run on `dev` writes it). Each slice first builds, in one cargo call, the Rust binaries its parity tests run: the turn host, the store reader and the `lina` entry (`lina-cli`) | `tests.yml`, job "Run tests" |
| Python tests (Linux, machine needs) | `python` lane, except a push to `dev` | On `ubuntu-24.04` only: the test files `scripts/ci/list_needs_tests.py docker,systemd,tmux` lists, with `--provides docker,systemd,tmux,node,gh` and `-m "needs and not integration and not live"` ([Machine needs](#machine-needs)) | LINA only |
| **Python tests (Linux)** (required) | always | Green when every slice and the machine-needs job passed (or `detect` skipped them, including every push to `dev`) | `ci.yaml`, job `all-checks-pass` |
| Rust tests (macOS) | pushes to `dev`, manual runs; a pull request or merge-queue entry on the `macos` lane | On `macos-latest`, with no Python test environment: `cargo test` of the `lina` entry (`lina-cli`) and of the core (`lina-core`, against a Homebrew Postgres with pgvector and the pinned `rg`). No other job runs Rust on macOS | LINA only |
| **Python tests (macOS)** (required) | manual runs; a pull request or merge-queue entry on the `macos` lane | macOS-marked tests, after building the `lina` entry (`lina-cli`) for the entry parity test. A push to `dev` skips them (#1715). A pull request or queue entry runs them for a change under `helper/`, `crates/lina-turn-host/`, or `.github/`, a change to `rust-toolchain.toml`, a path whose name contains `macos`, `darwin`, `launchd`, or `keychain`, a test file with a `platforms()` call that runs on macOS and not on Linux, or the `dev-red-fix` label. Other pull requests and queue entries skip them. A skip passes the check. | `tests-os.yml`, macOS jobs |
| **LINA Helper (macOS)** (required) | `helper` lane | On `macos-latest`: Swift tests, the unlock package's native checks and an ad-hoc build of `helper/macos` (LINA Helper). Its sign-and-notarise job is a placeholder that does not run | LINA's own (from the LINA Helper repository's `check.yml`) |
| Diff checks | always | Blob size check (a binary over 500 KiB fails; exceptions: `.github/blob-size-allowlist.txt`), and on the `scan`/`deps` lanes the supply-chain scan (added lines that decode base64 into `exec`/`eval` or run an encoded subprocess command) | `blob-size-check.yml`, `supply-chain-audit.yml` job "scan" |
| uv.lock check | `uv_lock` lane | `uv.lock` agrees with `pyproject.toml` | `uv-lockfile-check.yml` |
| Honcho subtree check, Honcho tests, Honcho image build (`honcho.yml`) | manual runs only | The Honcho server in `services/honcho/`: subtree, ledger, LICENSE files, headers and modification notice; its pytest suite against pgvector; its Docker image ([honcho.md](honcho.md)) | Honcho's `unittest.yml` and `docker-build.yml` |
| LCM-X subtree check, LCM-X tests (`lcm-x.yml`) | manual runs only ([lcm-x.md](lcm-x.md)) | The LCM-X context engine in `plugins/context_engine/lcm-x/`: subtree, ledger, LICENSE files and headers; its pytest suite (`-m "not latency"`, xdist) run from the subtree with the LINA tree on `PYTHONPATH`, minus the tests listed with a reason in `.github/lcm-x-known-failures.txt`. Not a required check ([lcm-x.md](lcm-x.md)) | LCM-X's `ci.yml` |

Changes from upstream in the kept checks: `ubuntu-24.04`/`macos-latest` instead of Blacksmith runners, `actions/checkout` instead of `useblacksmith/checkout`, one workflow instead of `ci.yaml` calling reusable workflows, and no review-comment or timing artifacts. The advisory lint diff, the code-health ratchet, the Windows-footgun checks, the dependency-bound check, the Desktop e2e lanes and the Windows tests are not run; the Python e2e suites were removed (#1267).

Every job that installs Python dependencies through `.github/actions/setup-pm` retries a failed dependency download twice, after 40 and 80 seconds (`scripts/ci/setup_toolchain.py`); a resolution error or a hash mismatch fails at once.

Local equivalents: `ruff check .`, `scripts/run_tests.sh`, `python -m pm.build_env --source . --check-lock`, `python scripts/ci/check_blob_size.py --base origin/dev`.

What a pull request head runs: the Linux shards run only the test files its diff selects (`classify_changes.selected_tests`), split across the 8 slices as the full suite is. A test file is selected when the diff changes it, when it imports a changed module, or when it sits directly in a changed file's mirrored folder under `tests/` (`agent/x.py` selects `tests/agent/test_*.py`, a root file selects `tests/test_*.py`). The head runs the full suite instead when the diff changes a non-test file under `tests/` (a conftest, fixture or helper), `.github/`, `scripts/ci/`, `scripts/run_tests*`, `pyproject.toml`, `uv.lock`, `rust-toolchain.toml`, `toolsets.py` or `tools/registry.py`, or when the pull request carries `dev-red-fix`. A selection with no test file (a Rust-only diff, for one) starts no shard, and `Python tests (Linux)` still reports. `detect` hands the changed paths to the shards as its `head_diff` output; each shard rebuilds the selection from its checkout. The merge queue, pushes and manual runs leave `head_diff` empty and run the full suite, so a failure the selection misses (a test that reads source text without importing it) fails in the queue.

The `macos` lane (`classify_changes.macos_lane`) is on for a pull request or a merge-queue entry that changes a path under `helper/`, `crates/lina-turn-host/`, or `.github/`, a path whose name contains `macos`, `darwin`, `launchd`, or `keychain`, or a test file with a `platforms()` call that runs on macOS and not on Linux. It is also on for the `dev-red-fix` label, on the pull request and on the queued pull request. A label added after the last push counts on a re-run. `detect` checks out `tests/` and the lister to read those markers. An empty diff fails open. The `helper` lane is on for `helper/`. Pushes to `dev` and manual runs run the macOS job even when the lane is off. Upstream ran its macOS tests on every Python change. LINA narrows pull requests and the queue to keep the macOS runner cost.

## Rust toolchain

`rust-toolchain.toml` names the Rust compiler version and its components; every `cargo` and `rustup toolchain install` in CI reads it. To move the pin, change `channel` there and nothing else. `scripts/ci/check_rust_toolchain_pin.sh` (job `Diff checks`) fails when a workflow or script under `.github/workflows` or `scripts/` names a toolchain itself.

## Machine needs

A test that needs something from the machine declares it with `@pytest.mark.needs(...)` (`docker`, `gh`, `node`, `systemd`, `tmux`; [tests/AGENTS.md](../tests/AGENTS.md)) and is skipped where it is missing. Each test lane promises what it provides with `scripts/run_tests.sh --provides`, and **a lane fails, before any test runs, when a need it promises is missing**, so a skip can never hide a test on every lane:

| Lane | Provides |
| --- | --- |
| Python tests (Linux n/8) | `node`, `gh`: GitHub's image and the project's runners both have them |
| Python tests (Linux, machine needs) | `docker`, `systemd`, `tmux`, `node`, `gh`: only GitHub's image has the first three, so this job runs on `ubuntu-24.04` and is never routed |

The slices skip the Docker, systemd and tmux tests on the project's runners; the runner's summary names each skipped need and why it is missing. `tests/ci/test_machine_needs_lanes.py` checks that every need is promised by some job.

## cargo-deny

`cargo-deny.yml` runs [cargo-deny](https://github.com/EmbarkStudios/cargo-deny) with the rules in `deny.toml`: every package comes from crates.io (no git source, no other registry), no dependency has a wildcard version, and no crate is in `Cargo.lock` in two versions, except the crates listed under `skip` that already were. It runs a release binary, pinned and checked by its SHA-256 in the workflow, never a build or an unpinned download. Licenses are not checked.

| Job (check name) | Runs when | What it does |
| --- | --- | --- |
| cargo-deny | every pull request | `check bans sources` when a `Cargo.toml`, `Cargo.lock`, `deny.toml` or the workflow changed, and `check advisories` too when `Cargo.lock` or `deny.toml` changed. Otherwise it passes at once. Not a required check |
| cargo-deny advisories (dev) | daily on `dev`, manual runs | `check advisories`; each hit opens one issue naming the advisory id and the crate, unless an open issue already names that id. The job has `contents: read` and `issues: write` only |

Advisories do not run on every pull request: a newly published advisory would turn every open pull request red for a change none of them made. An advisory or a duplicate is ignored in `deny.toml` only with a dated reason.

Local run, from the repository root with the same binary: `cargo-deny --locked check bans sources` and `cargo-deny --locked check advisories`.

## Required checks

`dev` and `main` require these checks on the head commit. A skipped job counts as passed, so each always reports and a pull request never waits on a check that did not start.

| Check | Source | Green when |
| --- | --- | --- |
| Lint | `ci.yml` job | `ruff check .` passes |
| Python tests (Linux) | `ci.yml` job | every slice and the machine-needs job passed (or `detect` skipped them, including every push to `dev`); fails when `detect` fails |
| Python tests (macOS) | `ci.yml` job | the macOS tests passed, or skipped. A push to `dev` and a pull request or queue entry off the `macos` lane skip the job, and a skip passes the check |
| LINA Helper (macOS) | `ci.yml` job | Swift tests, native checks and the ad-hoc build passed, or skipped: `helper/` did not change. The Linux half of its `make test` runs inside Python tests (Linux) (`tests/helper/`) |
| Codex review | `codex-review-gate.yml` status | `chatgpt-codex-connector[bot]` reviewed this head (a review on it, its summary comment marking a finished review of it without findings, or a "no major issues" comment naming it; a comment's time proves nothing) and none of its review comments made on this head carries a P0 or P1 badge. Red with the count and the first finding; pending until the review of this head arrives. A review of an earlier head never counts |
| Linked issue | `codex-review-gate.yml` status | the body closes (`Closes`/`Fixes #n`, GitHub `closingIssuesReferences`) an open issue of this repository, and a branch named `<type>/<n>-<slug>` closes #n; or the pull request carries the `no-issue` label (a typo, a one-line CI fix) |
| dev green | `codex-review-gate.yml` status | the latest finished push CI on `dev` with a verdict passed (a run cancelled by a newer push does not count). A dev push run that is being re-run is not green until that attempt ends, whatever its earlier attempt said, and a first attempt that is still running is skipped as before. While `dev` is red it is pending (wait) for every pull request except one labelled `dev-red-fix` on whose head at least one of `dev`'s red jobs passes (skipped is not passing) and no other check is red (red when it adds a red check or makes none of `dev`'s pass), or one the owner labelled `dev-red-approved` (a repository admin added the label; [delivery.md](delivery.md), step 7) |

The three statuses are judged by `hermes_cli/codex_review_gate.py`, run through `scripts/ci/codex_review_gate.py` (tests: `tests/ci/test_codex_review_gate.py`). The module ships in the package so `lina work merge` reads the same verdict in an installed copy; it imports only the standard library, because the workflow checks out just these two files. The workflow runs on `pull_request_review` (submitted), `issue_comment` (created, edited: Codex edits one summary comment per pull request), `workflow_run` of CI (completed: a finished `dev` push or pull request run changes `dev green`, so every open pull request into `dev` is judged again) and `workflow_run` of Merge gate signal (completed). Merge gate signal is `merge-gate-signal.yml`. A pull request into `dev` starts it on opened, synchronize, reopened, edited, labeled and unlabeled. GitHub starts no workflow on a pull request that conflicts with its base, so its statuses turn at its next push. Its job has an empty token and checks nothing out. Merge gates is not a `pull_request` workflow, so the pull request cannot change the script or the workflow that judges it. The signal run judges that one pull request, from the pull request number on the event or, when the event omits it, from the signal run's record. A signal run that names no pull request posts nothing. CI's run still judges every open pull request into `dev`. When that finished dev push run is green, the same rejudge sets `dev green` on every merge-queue entry into `dev` whose newest `dev green` is pending. The entry's commit is its head commit. Each write of `dev green` reads dev's deciding push run again and posts that reading, so an older reading cannot replace a newer one on the same commit. An entry whose `dev green` is already success or failure is left alone, and this pass does not change the other two statuses on a queue commit. An entry already in the queue keeps the `dev green` success or failure it was given; only a pending one is turned, to success once dev is green. A red dev stops new entries, not the ones already in. A GitHub read that fails with a server error or a timeout is tried three times, and a pull request whose read still fails keeps its statuses while the run judges the others and then fails, naming that pull request. The workflow checks out those two files from `dev` and runs nothing from the pull request, with `GITHUB_TOKEN` only (`statuses: write`; `actions`, `checks`, `contents`, `issues`, `pull-requests`: read). Local run: `python3 scripts/ci/codex_review_gate.py --repo lina-system/lina --pr <n> --dry-run`.

In the merge queue (`merge_group`, `checks_requested`, into `dev`), `ci.yml` runs on the queue's merge commit. `detect` compares `merge_group.base_sha` with `merge_group.head_sha`. The Linux suite runs whatever the diff says (`python` and `python_prod` on; `helper`, `uv_lock`, `macos`, and the other path-bound lanes follow the diff). An entry off the `macos` lane skips `Python tests (macOS)` and `Rust tests (macOS)`, and a skip passes a required check. `Lint`, `Python tests (Linux)`, `Python tests (macOS)` and `LINA Helper (macOS)` report there under their usual names. `codex-review-gate.yml` runs on `merge_group` too: it judges the pull request the queue ref names (`gh-readonly-queue/dev/pr-<n>-<sha>`) exactly as on its head and sets the same three statuses on the queue commit; without them the queue would wait for good. Concurrency groups take `merge_group.head_ref`, so queue runs never cancel each other or a pull request's run. Upstream Hermes has no `merge_group` trigger.

Known limits: if Codex is down, `Codex review` stays pending and merging stops; wait, do not bypass. Commit statuses come from GitHub Actions, so a workflow added by a pull request could post one; the gate stops mistakes, not a hostile author. A pull request from a fork gets a read-only token on `pull_request_review`, so that event posts no status. After GitHub approves the fork's workflows, the signal run completes and Merge gates posts the statuses from `workflow_run`. The repository ruleset also forbids force push and deletion on `upstream`, `dev` and `main`. `upstream` has no required checks: it only fast-forwards to Hermes `main`.

## Private repositories

Only public repositories use GitHub CI. Private repositories (for example hermes-ops and its dashboard) run no GitHub Actions: their tests are run locally before a change is merged, and the pull request body records the command and its result.

## Runners

Every job can run on GitHub's runners (`ubuntu-24.04`, `macos-latest`), and that is where a job runs unless everything below holds. The project also has runners of its own, with the label `lina-ci`, for the Linux jobs of `ci.yml` and `lcm-x.yml`. The macOS jobs, the machine-needs job ([Machine needs](#machine-needs)) and every other workflow (the merge gates, Honcho, labels, code scanning) stay on GitHub's runners.

A routed job picks the project's runners only when all of this is true:

- the run is a push, a merge queue run, a manual dispatch on `dev`, or a pull request whose head branch is in this repository (never a fork);
- the pull request's author, the actor and the triggering actor are all listed in the repository variable `LINA_CI_TRUSTED_ACTORS` (a JSON list of logins);
- the job's key is listed in the repository variable `LINA_CI_SELF_HOSTED_JOBS` (a JSON list: `detect`, `lint`, `rust`, `linux-1` to `linux-8`, `linux-result`, `diff-checks`, `prune-check`, `uv-lockfile`, `lcm-x-subtree`, `lcm-x-tests`, `lcm-x-tests-postgres`).

Who may use the runners is decided on the runners, not here: each one refuses a job that is not from this repository, on one of those events, by one of those actors, before any step runs, and a pull request cannot change that. The `runs-on` expression repeats the test so that a job from anyone else runs on a GitHub runner instead of failing.

To send every job back to GitHub's runners, set `LINA_CI_SELF_HOSTED_JOBS` to `[]`; no pull request is needed. To move one job, add or remove its key. With either variable unset, nothing is routed.

Long jobs ask for a second label, `lina-ci-heavy`, which only some of the project's runners carry: today the two LCM-X test jobs and the eight Python shards. A long job can then take only those runners, and the others stay free for the short required jobs (Detect affected areas, Lint), which every pull request and every merge queue run needs first. A job added later that runs for more than a few minutes on the project's runners must ask for the heavy label too.

A job on the project's runners gets a fresh environment with no Docker, so the test Postgres comes from the local `initdb` with the `vector` extension. The test jobs check for it first and fail with one line when it is missing.
