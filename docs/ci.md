# CI

LINA runs a small CI of its own. The upstream Hermes workflows are kept, unchanged and inactive, for comparison when upstream is taken in ([forking.md](forking.md)).

## What runs

GitHub Actions reads only `.github/workflows/`. It holds `ci.yml` ("CI"), which runs on pull requests into `dev` or `main`, on pushes to `dev`, and by manual dispatch. None of its jobs uses an upstream organisation secret, runner or app; where the jobs run is in [Runners](#runners). A pull request starts one workflow run. `honcho.yml` checks, tests and builds the vendored Honcho server in `services/honcho/` and runs only when those paths change ([honcho.md](honcho.md)). `lcm-x.yml` checks the vendored LCM-X context engine in `plugins/context_engine/lcm-x/` and runs its own test suite against the LINA tree, only when the subtree, its loader or its checks change ([lcm-x.md](lcm-x.md)). `codex-review-gate.yml` ("Merge gates") sets the `Codex review`, `Linked issue` and `dev green` commit statuses on a pull request's head ([Required checks](#required-checks)).

Like upstream `ci.yaml`, the first job (`Detect affected areas`) classifies the diff once with `scripts/ci/classify_changes.py`, and a lane the change cannot affect starts no runner. A pull request that touches only prose (`*.md` outside `skills/`, `docs/`) runs no test slices. A push to `dev` or a manual run has no diff, so every lane runs. Any `.github/` change also runs every lane.

| Job (check name) | Runs when | What it does | Comes from upstream |
| --- | --- | --- | --- |
| Detect affected areas | always | Picks the lanes below | `ci.yaml`, job `detect` |
| **Lint** (required) | always | `ruff check .` with the ruff version pinned by `scripts/code_health` | `lint.yml`, job "ruff enforcement (blocking)" |
| Python tests (Linux n/8) | `python` lane | `scripts/run_tests.sh --provides node,gh` on Ubuntu, in 8 slices, with the per-file duration cache (`test_durations.json`; pull requests read it, `dev` pushes write it) | `tests.yml`, job "Run tests" |
| Catalog tests | `catalog` lane | The tests that read `plugin-catalog/` entries and contributor email maps, discovered by `scripts/ci/catalog_test_files.py` and run through `scripts/run_tests.sh --provides node,gh`. A catalog-only pull request runs this instead of the Linux slices | `catalog-tests.yml` |
| Python tests (Linux, machine needs) | `python` lane | On `ubuntu-24.04` only: the test files `scripts/ci/list_needs_tests.py docker,systemd,tmux` lists, with `--provides docker,systemd,tmux,node,gh` and `-m "needs and not integration and not live"` ([Machine needs](#machine-needs)) | LINA only |
| **Python tests (Linux)** (required) | always | Green when every slice and the machine-needs job passed (or detect skipped them because the change cannot reach Python) and the `catalog` tests passed (or the lane was not needed) | `ci.yaml`, job `all-checks-pass` |
| **Python tests (macOS)** (required) | pushes to `dev`, manual runs; a pull request on the `macos` lane | macOS-marked tests. A pull request runs them when it changes a test file `scripts/ci/list_os_marked_tests.py macos` lists or a module such a file imports, or carries the `dev-red-fix` label (added after the last push, it counts on a re-run); other pull requests skip them (runner cost; a skip passes the check). Upstream runs them on every pull request with a Python change | `tests-os.yml`, macOS jobs |
| **LINA Helper (macOS)** (required) | `helper` lane | On `macos-latest`: Swift tests, the unlock package's native checks and an ad-hoc build of `helper/macos` (LINA Helper). Its sign-and-notarise job is a placeholder that does not run | LINA's own (from the LINA Helper repository's `check.yml`) |
| Diff checks | always | Blob size check (a binary over 500 KiB fails; exceptions: `.github/blob-size-allowlist.txt`), and on the `scan`/`deps` lanes the supply-chain scan (added lines that decode base64 into `exec`/`eval` or run an encoded subprocess command) | `blob-size-check.yml`, `supply-chain-audit.yml` job "scan" |
| uv.lock check | `uv_lock` lane | `uv.lock` agrees with `pyproject.toml` | `uv-lockfile-check.yml` |
| Prune check | always | Fails while a tracked file matches `prune-list.txt`, the upstream paths LINA does not carry ([forking.md](forking.md)) | LINA only |
| Honcho subtree check, Honcho tests, Honcho image build (`honcho.yml`) | `services/`, its check script or the workflow change | The Honcho server in `services/honcho/`: subtree, ledger, LICENSE files, headers and modification notice; its pytest suite against pgvector; its Docker image. Only when `services/`, the check script or the workflow change ([honcho.md](honcho.md)) | Honcho's `unittest.yml` and `docker-build.yml` |
| LCM-X subtree check, LCM-X tests (`lcm-x.yml`) | `plugins/context_engine/lcm-x/`, its ledger, the context engine loader, the check scripts, the known-failures list or the workflow change | The LCM-X context engine in `plugins/context_engine/lcm-x/`: subtree, ledger, LICENSE files and headers; its pytest suite (`-m "not latency"`, xdist) run from the subtree with the LINA tree on `PYTHONPATH`, minus the tests listed with a reason in `.github/lcm-x-known-failures.txt`. Not a required check ([lcm-x.md](lcm-x.md)) | LCM-X's `ci.yml` |

Changes from upstream in the kept checks: `ubuntu-24.04`/`macos-latest` instead of Blacksmith runners, `actions/checkout` instead of `useblacksmith/checkout`, one workflow instead of `ci.yaml` calling reusable workflows, and no review-comment or timing artifacts. The advisory lint diff, the code-health ratchet, the Windows-footgun checks, the dependency-bound check, the e2e lanes and the Windows tests are not run.

Every job that installs Python dependencies through `.github/actions/setup-pm` retries a failed dependency download twice, after 40 and 80 seconds (`scripts/ci/setup_toolchain.py`); a resolution error or a hash mismatch fails at once.

Local equivalents: `ruff check .`, `scripts/run_tests.sh`, `python -m pm.build_env --source . --check-lock`, `python scripts/ci/check_blob_size.py --base origin/dev`, `python3 scripts/ci/check_prune_list.py`.

The `macos` lane (`classify_changes.macos_lane`) is on for a pull request that changes a test file `scripts/ci/list_os_marked_tests.py macos` lists or a module such a file imports, or that carries the `dev-red-fix` label (a label added after the last push counts on a re-run). `detect` checks out `tests/` and the lister to read that list. The `helper` lane is on for `helper/`. Like every lane, both are on for pushes, manual runs, an empty diff and `.github/` changes. Upstream ran its macOS tests on every Python change; LINA narrows that to keep the macOS runner cost.

## Machine needs

A test that needs something from the machine declares it with `@pytest.mark.needs(...)` (`docker`, `gh`, `node`, `systemd`, `tmux`; [tests/AGENTS.md](../tests/AGENTS.md)) and is skipped where it is missing. Each test lane promises what it provides with `scripts/run_tests.sh --provides`, and **a lane fails, before any test runs, when a need it promises is missing**, so a skip can never hide a test on every lane:

| Lane | Provides |
| --- | --- |
| Python tests (Linux n/8), Catalog tests | `node`, `gh`: GitHub's image and the project's runners both have them |
| Python tests (Linux, machine needs) | `docker`, `systemd`, `tmux`, `node`, `gh`: only GitHub's image has the first three, so this job runs on `ubuntu-24.04` and is never routed |

The slices skip the Docker, systemd and tmux tests on the project's runners; the runner's summary names each skipped need and why it is missing. `tests/ci/test_machine_needs_lanes.py` checks that every need is promised by some job.

## Required checks

`dev` and `main` require these checks on the head commit. A skipped job counts as passed, so each always reports and a pull request never waits on a check that did not start.

| Check | Source | Green when |
| --- | --- | --- |
| Lint | `ci.yml` job | `ruff check .` passes |
| Python tests (Linux) | `ci.yml` job | every slice and the machine-needs job passed (or `detect` found no change the suite can see) and the Catalog tests passed (or the `catalog` lane was off); fails when `detect` fails |
| Python tests (macOS) | `ci.yml` job | the macOS tests passed, or skipped: a pull request off the `macos` lane (no macOS-marked test file or module one imports changed, no `dev-red-fix` label) |
| LINA Helper (macOS) | `ci.yml` job | Swift tests, native checks and the ad-hoc build passed, or skipped: `helper/` did not change. The Linux half of its `make test` runs inside Python tests (Linux) (`tests/helper/`) |
| Codex review | `codex-review-gate.yml` status | `chatgpt-codex-connector[bot]` reviewed this head (a review on it, its summary comment marking a finished review of it without findings, or a "no major issues" comment naming it; a comment's time proves nothing) and none of its review comments made on this head carries a P0 or P1 badge. Red with the count and the first finding; pending until the review of this head arrives. A review of an earlier head never counts |
| Linked issue | `codex-review-gate.yml` status | the body closes (`Closes`/`Fixes #n`, GitHub `closingIssuesReferences`) an open issue of this repository, and a branch named `<type>/<n>-<slug>` closes #n; or the pull request carries the `no-issue` label (a typo, a one-line CI fix) |
| dev green | `codex-review-gate.yml` status | the latest finished push CI on `dev` with a verdict passed (a run cancelled by a newer push does not count). While `dev` is red it is pending (wait) for every pull request except one labelled `dev-red-fix` on whose head at least one of `dev`'s red jobs passes (skipped is not passing) and no other check is red (red when it adds a red check or makes none of `dev`'s pass), or one the owner labelled `dev-red-approved` (a repository admin added the label; [delivery.md](delivery.md), step 7) |

The three statuses are judged by `hermes_cli/codex_review_gate.py`, run through `scripts/ci/codex_review_gate.py` (tests: `tests/ci/test_codex_review_gate.py`). The module ships in the package so `lina work merge` reads the same verdict in an installed copy; it imports only the standard library, because the workflow checks out just these two files. The workflow runs on `pull_request_target` (opened, synchronize, reopened, edited, labeled, unlabeled), `pull_request_review` (submitted), `issue_comment` (created, edited: Codex edits one summary comment per pull request) and `workflow_run` of CI (completed: a finished `dev` push or pull request run changes `dev green`, so every open pull request into `dev` is judged again). It checks out those two files from `dev` and runs nothing from the pull request, with `GITHUB_TOKEN` only (`statuses: write`; `actions`, `checks`, `contents`, `issues`, `pull-requests`: read). Local run: `python3 scripts/ci/codex_review_gate.py --repo lina-system/lina --pr <n> --dry-run`.

In the merge queue (`merge_group`, `checks_requested`, into `dev`), `ci.yml` runs on the queue's merge commit: `detect` compares `merge_group.base_sha` with `merge_group.head_sha`, and every test suite runs whatever the diff says (`python`, `python_prod` and `macos` lanes on; `helper`, `uv_lock` and the other path-bound lanes follow the diff), so `Lint`, `Python tests (Linux)`, `Python tests (macOS)`, `LINA Helper (macOS)` and `Prune check` report there under their usual names. `codex-review-gate.yml` runs on `merge_group` too: it judges the pull request the queue ref names (`gh-readonly-queue/dev/pr-<n>-<sha>`) exactly as on its head and sets the same three statuses on the queue commit; without them the queue would wait for good. Concurrency groups take `merge_group.head_ref`, so queue runs never cancel each other or a pull request's run. Upstream Hermes has no `merge_group` trigger.

Known limits: if Codex is down, `Codex review` stays pending and merging stops; wait, do not bypass. Commit statuses come from GitHub Actions, so a workflow added by a pull request could post one; the gate stops mistakes, not a hostile author. A pull request from a fork gets a read-only token on `pull_request_review`, so its status updates on the next comment or push. The repository ruleset also forbids force push and deletion on `upstream`, `dev` and `main`. `upstream` has no required checks: it only fast-forwards to Hermes `main`.

## What was moved

- All 57 upstream workflows are in `.github/workflows-upstream/`, byte for byte, including the original versions of the checks above and of `ci.yaml`. Actions does not read that folder.
- `dependabot.yml`, `CODEOWNERS`, `ISSUE_TEMPLATE/` and `PULL_REQUEST_TEMPLATE.md` are in `.github/upstream/`, so they are inactive. Issue and pull request forms come from [lina-system/.github](https://github.com/lina-system/.github).
- `.github/actions/`, `.github/scripts/`, `actionlint.yaml` and `blob-size-allowlist.txt` stay in place: the kept workflows and the tests use them.
- Tests that read upstream workflow files read them from `.github/workflows-upstream/`.

When upstream is taken in, compare upstream's `.github/` with `.github/workflows-upstream/` and `.github/upstream/`, copy the new versions there, and port a change into `.github/workflows/` only when it fits LINA.

## Private repositories

Only public repositories use GitHub CI. Private repositories (for example hermes-ops and its dashboard) run no GitHub Actions: their tests are run locally before a change is merged, and the pull request body records the command and its result.

## Moved workflows

- `archive-inputs.yml`
- `blob-size-check.yml` (LINA version: a job in `.github/workflows/ci.yml`)
- `bootstrap-installer-build.yml`
- `bootstrap-installer.yml`
- `canary-release.yml`
- `case-collision-check.yml`
- `catalog-tests.yml` (LINA version: a job in `.github/workflows/ci.yml`)
- `ci-review-comment.yml`
- `ci.yaml`
- `contributor-check.yml`
- `deploy-site.yml`
- `desktop-bundle-smoke.yml`
- `desktop-bundled-release.yml`
- `docker-lint.yml`
- `docker.yml`
- `docs-search-monitor.yml`
- `docs-site-checks.yml`
- `e2e-desktop-core.yml`
- `e2e-desktop-update.yml`
- `e2e-desktop.yml`
- `history-check.yml`
- `icons-freshness-check.yml`
- `infographic-check.yml`
- `install-e2e-macos-run.yml`
- `install-e2e-red.yml`
- `install-e2e-run.yml`
- `install-e2e-windows-run.yml`
- `install-e2e.yml`
- `js-autofix.yml`
- `js-tests.yml`
- `label-rerun.yml`
- `lazy-deps-guard.yml`
- `lint.yml` (LINA version: a job in `.github/workflows/ci.yml`)
- `live-providers.yml`
- `lockfile-diff.yml`
- `nix.yml`
- `osv-scanner.yml`
- `plugin-catalog-ci.yml`
- `pm-bundle.yml`
- `profile-artifact-check.yml`
- `prompt-surface-diff.yml`
- `remote-backends.yml`
- `rust-tests.yml`
- `sandbox-image.yml`
- `skills-index-freshness.yml`
- `skills-index.yml`
- `stable-release-publication.yml`
- `stable-release.yml`
- `supply-chain-audit.yml` (LINA version: a job in `.github/workflows/ci.yml`)
- `termux-verify.yml`
- `tests-os.yml`
- `tests.yml` (LINA version: a job in `.github/workflows/ci.yml`)
- `uv-lockfile-check.yml` (LINA version: a job in `.github/workflows/ci.yml`)
- `windows-bundle-sdk.yml`
- `windows-desktop-attach-e2e.yml`
- `windows-install-update-e2e.yml`
- `windows-venv-e2e.yml`

## Runners

Every job can run on GitHub's runners (`ubuntu-24.04`, `macos-latest`), and that is where a job runs unless everything below holds. The project also has runners of its own, with the label `lina-ci`, for the Linux jobs of `ci.yml` and `lcm-x.yml`. The macOS jobs, the machine-needs job ([Machine needs](#machine-needs)) and every other workflow (the merge gates, Honcho, labels, code scanning) stay on GitHub's runners.

A routed job picks the project's runners only when all of this is true:

- the run is a push, a merge queue run, a manual dispatch on `dev`, or a pull request whose head branch is in this repository (never a fork);
- the pull request's author, the actor and the triggering actor are all listed in the repository variable `LINA_CI_TRUSTED_ACTORS` (a JSON list of logins);
- the job's key is listed in the repository variable `LINA_CI_SELF_HOSTED_JOBS` (a JSON list: `detect`, `lint`, `rust`, `linux-1` to `linux-8`, `linux-result`, `catalog`, `diff-checks`, `prune-check`, `ocx-omo`, `uv-lockfile`, `lcm-x-subtree`, `lcm-x-tests`, `lcm-x-tests-postgres`).

Who may use the runners is decided on the runners, not here: each one refuses a job that is not from this repository, on one of those events, by one of those actors, before any step runs, and a pull request cannot change that. The `runs-on` expression repeats the test so that a job from anyone else runs on a GitHub runner instead of failing.

To send every job back to GitHub's runners, set `LINA_CI_SELF_HOSTED_JOBS` to `[]`; no pull request is needed. To move one job, add or remove its key. With either variable unset, nothing is routed.

A job on the project's runners gets a fresh environment with no Docker, so the test Postgres comes from the local `initdb` with the `vector` extension. The test jobs check for it first and fail with one line when it is missing.
