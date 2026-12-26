# CI

CI checks pull requests before auto-merge and verifies the combined result on `main`. The nightly run gates releases.
[versioning](versioning.md#from-a-change-to-the-core) shows the whole road and what happens after the tag.

## Stages and budgets

Every job of `ci.yml` belongs to stages, and each stage has a time budget:

| Stage | Event | What runs there | Budget (longest chain) |
| --- | --- | --- | --- |
| Pull request | `pull_request` | Affected Linux checks or the full suites for sensitive changes | 30 min |
| Merge queue | `merge_group` | Affected checks plus macOS, with identical-tree reuse | 35 min |
| After a merge | `push` to `main` | Independent Quick checks and serialized full CI | 30 min |
| Nightly | `schedule` on `main` | Full talk, ARM, lens, Linux binaries and macOS sweep. Only browser self-tests skip | 60 min |

`.github/ci-stages.yml` names each job's stages and expected minutes (the p90 of its passing runs). `tests/ci/test_ci_stages.py`, part of the required **CI script tests**, fails when a job of `ci.yml` has no row there, when its row's stages differ from the events its `if:` starts it on, when a stage's longest chain of jobs along `needs` passes its budget, or when an ordinary pull request would start a macOS job. To add or move a check, add its row with the stage and the expected minutes in the same change. A check that does not fit its stage's budget goes to a later stage, not into a larger budget.

Every Monday at 03:43 UTC, `queue-trend.yml` checks completed, non-cancelled `merge_group` CI runs created in the last seven days. It also accepts manual runs on the default branch. With fewer than 20 runs it writes only a job summary. Otherwise it compares elapsed time from `created_at` to `updated_at` against the nearest-rank p50 and p90 limits in `.github/ci-stages.yml` (`merge_group_percentiles`, in minutes). If either exceeds its limit, it opens or updates one `Upkeep` issue with the window, count, percentiles and five slowest runs. It comments and closes the issue when both return within budget.

GitHub Actions workflows live in `.github/workflows/`.

- `ci.yml` (CI) runs the affected suites on ordinary pull requests. `scripts/ci/classify_changes.py` selects every area for migrations, CI or release settings, platform-specific code and unknown diffs. `scripts/ci/queue_tested.py` reuses passing checks only on identical queue trees.
- `quick.yml` (Quick) runs lint, migration checks, Rust compilation including tests, and app and engine type checks independently on each push to `main`.
- `app-native.yml` ("App native"): checks the `apps/native/` workspace on macOS.
- `cargo-deny.yml` ("Rust dependency policy"): checks `deny.toml` bans and sources on pull requests touching Cargo manifests, lockfiles, `deny.toml`, or the workflow, and checks advisories daily or on lockfile changes.
- `codeql-swift.yml` ("Swift static analysis"): static Swift analysis for `services/helper/macos/` (non-required).
- `codex-review-gate.yml` ("Merge gates") and `merge-gate-signal.yml` ("Merge gate signal"): set the `Automated review`, `Linked issue`, `main green` (also posted as `dev green`), and `Manifesto freeze` commit statuses via `scripts/ci/codex_review_gate.py`.
- `ui-qa.yml` ("UI QA"): runs browser QA against `apps/.agents/skills/verify-lina-app/` on `ui`-labelled pull requests.
- `flaky-checks.yml` ("Flaky checks", not required): after each CI run that passed, `scripts/ci/flaky_checks.py` compares it with the run's earlier attempts and, for a merge-queue or `main` push run, with the failed or cancelled merge-queue and push runs of the last 7 days that have the same tree (a pull request's run is compared only with its own attempts: its record names the branch head, not the merge it tested). Each check that failed or hit its time limit there and then passed here gets one comment in the open issue "CI: checks that failed and then passed on the same tree", naming the failed and passed runs and the tests its failed log names (cargo, pytest, bun, Playwright, `node --test` in TAP or spec form). A test recorded twice within 7 days, under any check, or a check whose log names none, gets one `Upkeep (rolling)` issue. Runs on a `lina-checks-` branch, which check a Forge merge candidate, are left out. It checks out only that script from the default branch and never runs a pull request's code.
- `cancel-dequeued-runs.yml` ("Cancel dequeued runs", not required): when the merge queue deletes a group's `gh-readonly-queue/` branch, `scripts/ci/cancel_dequeued.py` cancels the `merge_group` runs still going on it that are older than its own workflow run, which starts a few seconds after the deletion: an entry queued again on the same base gets a branch of the same name. The queue rebuilds the groups behind a failed entry and leaves their old runs going on a tree nobody will merge.

### Where CI files its issues

A script picks a starting place for the issue it opens, not the topic the work belongs to:

| Issue | Opened by | Milestone at open |
| --- | --- | --- |
| A test or check that is flaky twice in a week | `flaky_checks.py` | `Upkeep (rolling)` |
| The merge queue is over its time budget | `queue_trend.py` | `Upkeep (rolling)`, with the `Upkeep` label |
| A nightly run is red | `nightly_issue.py` | `Upkeep (rolling)` |
| A push to the default branch failed CI | `revert_run.py` | `Upkeep (rolling)` |
| The ledger of checks that failed and then passed | `flaky_checks.py` | none |
| A dependency advisory | `cargo-deny.yml` | none |

The first four find `Upkeep (rolling)` by its exact title among the open milestones, and open the issue without a milestone when it is not there. None of them knows the topic list, and none sets a milestone again later. They find their issue again by its title, so a person can move it to a [topic](delivery.md#issues-without-a-target-version) and the comments still arrive there. The ledger, for example, was opened without a milestone and now sits in the operations topic.

Renaming one of those four, or taking the `ci` label off the nightly or the push one, hides it from its script, which then opens a second issue the next time it reports the same failure. The push issue names one commit, so a failed push of another commit always opens its own. Closing one does not stop the check: a new queue, nightly or advisory issue opens while the failure is still there, but a flaky test whose issue was closed gets only new ledger comments, so close it on its `## Done when` alone.

## Required checks on `main`

Skipped checks count as passed so unrelated diffs do not block. The ruleset requires these 23 checks by exact name.

| Check | Source | Green when |
| --- | --- | --- |
| **Lint** | `ci.yml` | `check_migration_numbers.py`, `check_migration_data.py`, `check_scenarios.py` (official scenario IDs and versions against the base commit), `check_domain_boundaries.py` (known crossings in `.github/domain-boundary-allowlist.txt`; [Domain boundaries](#domain-boundaries)), `check_release_migrations.py`, `check_agent_text.sh`, `check_role_baselines.py` ([machine baselines](../core/machines.md#baseline-per-role)), `check_arch_doc_links.py`, `check_ported_notices.py`, `check_skill_homes.py`, `check_old_names.py` (also [the word `channel`](#the-word-channel)), `check_anti_slop.py`, `check_action_pins.sh`, `check_core_loop_stays_deleted.sh`, `check_changelog.py` (edits to `CHANGELOG.md` require a change to `[workspace.package] version` in `Cargo.toml`, and every fragment in `changelog.d/` must have a [name and headings](../../changelog.d/README.md) that the release can fold), `check_frame_drift.py`, `check_blob_size.py` (500 KiB cap; exceptions in `.github/blob-size-allowlist.txt`), `check_rust_toolchain_pin.sh`, the supply-chain diff audit, `ruff check .`, and `check-clean-worktree` (blocking) pass. |
| **Rust tests (Linux)** | `ci.yml` | Every queue entry needs a Linux result. Pull requests follow the core lane. All four workspace partitions must pass, including `core/tests/prompt_contract.rs` and `services/node` prompt checks. The last runs doc tests and the third runs formatting and Clippy with warnings denied. The prompt contract compares the fixed parts of two turns byte for byte and holds each part it recognises in the tested prompts to its own size budget. A section it does not recognise is counted with a neighbouring part, so give a new prompt section its own part and budget there. |
| **Rust tests (macOS)** | `ci.yml` | Both partitions must pass. One macOS job builds the workspace with `lina-node/test-tools`, runs the doc tests and hands the build on; each partition runs its share of it with `scripts/ci/cargo_test_parallel.py --jobs 2` on macOS (Homebrew Postgres with pgvector, no locale) for [selected queue paths](#macos-jobs-run-in-the-merge-queue), repair PRs, manual runs and every [nightly run](#nightly-run). |
| **CI script tests** | `ci.yml` | `pytest tests/ci` passes when `tests/ci/`, `scripts/ci/`, `.github/`, `core/tests/`, `core/Cargo.toml`, `storage/Cargo.toml`, `cognition-engine/Cargo.toml`, `services/node/Cargo.toml`, or `services/telegram/Cargo.toml` change. |
| **Library script tests** | `ci.yml` | `check_library_tests.py` passes, and `node --test`, `bun test`, and `statechart` (with pinned TLC and Lean) pass when `toolbox/`, `tests/design-eval/`, `scripts/ci/check_library_tests.py`, `ci.yml`, or `.github/actions/` change. |
| **LINA Helper (macOS)** | `ci.yml` | Swift tests, `unlock` native checks, and helper app build pass when `services/helper/`, `ci.yml`, or `.github/actions/` change in a merge-queue entry or a `main-red-fix` (or `dev-red-fix`) pull request. [Skipped on a pull request](#macos-jobs-run-in-the-merge-queue). |
| **App (build, test and capture)** | `ci.yml` | In `apps/`: `check:personal`, `npm run generate` (clean git diff on `src/api`), `npm test`, `npm run build`, and Playwright captures pass. Requires the [three parts](#app-parts) that run them. |
| **Engine contract** | `ci.yml` | Requires both parallel jobs. One runs `engine_talk`, the other runs `python3 scripts/ci/cargo_test_parallel.py --jobs 1 --engine-only` for `node_suite`, `calendar_reader`, `worker_engine` and `transfer_general`. Each builds its own `lina-agent-runtime`. |
| **Engine contract (goal)** | `ci.yml` | All three partitions of `goal_suite`, `voice`, `engine_contract`, `contract`, `engine_api` and `todo_suite` must pass against a built `lina-agent-runtime`. |
| **Engine checks** | `ci.yml` | `bun lina/checks/provider-login.ts` and `bun run check:ts` pass when `agent-runtime/`, `tests/mock-gateway/`, `ci.yml`, or `.github/actions/` change. |
| **Engine add-on and binary (linux-x64)** | `ci.yml` | Native add-on and `lina-agent-runtime` build and `--version` check pass on `ubuntu-24.04` when the `engine` lane is on (also warms the `main` cache on `main` push). |
| **Engine add-on and binary (linux-arm64)** | `ci.yml` | Same on `ubuntu-24.04-arm`. |
| **Engine add-on and binary (darwin-arm64)** | `ci.yml` | On `macos-15`, build the native add-on and package `lina-node` and `lina-agent-runtime`. Every run of this job checks both unpacked binaries for arm64 support and runs both `--version` commands. Only the [nightly run](#nightly-run) and manual runs upload the archive; a `main` push skips this job. [Skipped on a pull request](#macos-jobs-run-in-the-merge-queue). |
| **Engine tests (lina)** | `ci.yml` | `bun test lina/test` passes against `lina-mock-magpie` when the `engine` lane is on, including `agent-runtime/lina/test/prompt-contract.test.ts`. |
| **Engine tests (workspace)** | `ci.yml` | `bun run ci:test:ts:workspace` passes when the `engine` lane is on. |
| **Engine tests (native packages)** | `ci.yml` | `bun run ci:test:ts:native` passes when the `engine` lane is on. |
| **Engine tests (coding-agent singleton)** | `ci.yml` | `bun run ci:test:coding-agent:singleton` passes when the `engine` lane is on. |
| **Engine tests (coding-agent runtime)** | `ci.yml` | `bun run ci:test:coding-agent:runtime` passes when the `engine` lane is on. |
| **Engine tests (coding-agent native)** | `ci.yml` | `bun run ci:test:coding-agent:native` passes when the `engine` lane is on. |
| **Automated review** | `codex-review-gate.yml` | No unresolved P0 or P1 automated review findings on the current head. |
| **Linked issue** | `codex-review-gate.yml` | Pull request body closes an open issue in this repository or carries the `no-issue` label. |
| **main green** | `codex-review-gate.yml` | Quick and full CI both passed their latest decided `main` pushes, or the pull request carries `main-red-fix` (fixing main's red without adding new failures) or `main-red-approved`. The gate posts the same verdict as `dev green` too, and takes `dev-red-fix` and `dev-red-approved` as the same labels. Until `main` has its first push run, the latest finished `dev` push run of `ci.yml` counts only when it passed on main's exact head ([switch](#the-switch-from-dev-to-main)). |
| **Manifesto freeze** | `codex-review-gate.yml` | The administrator [records the owner's decision](#protected-document-review) for each changed document. The queue checks the reviewed editions again. |

### Advisory checks

| Check | Pull request and merge queue | Nightly and manual |
| --- | --- | --- |
| **Core talk (browser smoke)** | On app, API schema, talk route, mock gateway, `core/tests/support/postgres-image` or `scripts/mock-core.sh` edits, reload during a turn and attach a picture and file. | Replaced by the full suite |
| **Core talk (browser)** | Skip | Run every script, including mid-reply reload and lost-answer recovery. Both jobs start a real core per script and fail on skipped tests. Both budget 8 min until smoke timings are available. |
| **App glasses lens (simulator)** | Lens sources, shared words, talk text, models, data, fixtures, API and schema inputs, build configuration, version and browser setup (see `_GLASSES_PATHS` and `_GLASSES_FILES`) | Full simulator |
| **Rust tests (Linux arm64)** | [Selected queue paths](#macos-jobs-run-in-the-merge-queue) and repair PRs: all four partitions must pass, and one of them runs Clippy | The same |
| **Linux binaries (x64)** and **Linux binaries (arm64)** | Skip | Upload both native builds for seven days |
| **Browser task suite** | `tests/browser/` (including its fixture target) or `scripts/ci/browser-apt.sh` | Manual only |
| **Engine Rust checks** | `bun run check:rs` (format and Clippy) when Rust-affecting files under `agent-runtime/` change | Full check |

The lens and browser paths also apply to CI edits. An unknown diff runs both. The stage table describes ordinary runs without a red-fix label.

### Workspace and goal partitions

Each x86-64 Linux runner builds with the dependency cache warmed on `main`; the macOS and arm64 caches come from the nightly run.
`cargo nextest list --partition` assigns each test by its name, so it runs in exactly one partition. `scripts/ci/cargo_test_parallel.py` runs the selected cases together
with `--exact` so they share one Postgres cluster per binary. `--limit SECONDS` ends a test binary that runs longer than that, together with the processes it started, and prints its label with the output so far. A process that cleans up after the test gets 30 seconds to finish. An ignored or missing case fails the
run. The forge timing test runs alone at the end of its partition. Only the required aggregate
name can suppress a repeat on an identical queue tree. The macOS partitions share one build, which is kept for a day:
after that, re-run all jobs instead of the failed ones.

### App parts

`App tests (core)` runs the checks and `npm test`, then the two browser specs that build and start a core. `App tests (browser-1)` and `App tests (browser-2)` share the other specs through Playwright's `--shard`, which keeps the tests of one file and project together. A new spec that imports `owner-core.ts` belongs in `CORE_SPECS` in `ci.yml`; `tests/ci/test_queue_tested.py` fails until it is there. Each part uploads its own `captures-<part>` and `playwright-failures-<part>`.

### Engine-only tests

`Engine contract (talk)` and `Engine contract (engine-only)` start together after detection.
The required `Engine contract` job always checks both results. Both must pass, or both must
skip for an inactive contract lane or an identical queue tree that passed `Engine contract`.
It also requires `Store tests (installed PostgreSQL)` on every queue entry, sensitive PR, main push and manual run. On full PRs it requires the advisory suites too.
A failure, cancellation or single skip fails the check. If detection fails on a PR or queue
entry, both parts run. A previous success for just one part cannot skip either runner.

With `LINA_AGENT_RUNTIME` set to the built binary, `--engine-only` compares each target's `--list` output
with and without the `engine` feature. It passes only the additional names to `--exact` and checks
that every one passed. An empty difference fails the job. The workspace run still exercises the
default cases with the stand-in engine. The runner looks for `feature = "engine"` in
`tests/name.rs` and `tests/name/` and excludes the shared server fixture and targets that
require the feature in Cargo. The CI script tests check that the contract jobs run those
required targets and the additional batch.

## Protected document review

Only the owner approves the text. One explicit reply in conversation can cover several documents when the review identifies each document and its exact revision. The owner needs no key, signature or GitHub action. Protection covers the English and Korean editions of the manifesto and architecture under `docs/` and at their former root paths, including either side of a rename.

1. The designated delegate checks the original decision, its scope and any withdrawal against the exact text in both editions. Keep that evidence private. A prior decision still applies to identical reviewed text within its scope. Stop if the decision is missing or unclear. Changed protected text needs a new decision.
2. The delegate may use the same administrator account that opened the pull request. Apply `manifesto-approved` or `architecture-approved` for each approved document. Find its latest `labeled` event ID in the pull request's issue events.
3. From that account, post one new comment per document in this exact format, replacing the placeholders. Use the full pull request head SHA. Keep private details out of the comment.

   `Owner approval recorded for <repository>#<number> at <head> (<label>, event <id>).`

4. To withdraw a decision, remove its label immediately. Record a new decision only after the owner reviews the document again. A new head or a reapplied label needs a new record after checking the text. An edited or deleted comment no longer counts.

GitHub verifies the current administrator, label event, comment author, revision and queued file contents. It cannot verify the private conversation or distinguish people using the same account. The delegate is responsible for recording the owner's actual decision and checking it again before enqueueing.

## Merge queue and `main` push split

Use [auto-merge](delivery.md#auto-merge). The `merge_group` hooks remain available for the transition and rollback.

- **Pull request and `merge_group`** run the affected required and [advisory checks](#advisory-checks) above. In `merge_group`, `scripts/ci/queue_tested.py` skips jobs already passed on an identical pull-request tree.
- **Push to `main`** starts Quick without a concurrency group. Full CI finishes the active run and keeps the newest waiting push. It runs the nightly suites plus the browser package and installed PostgreSQL tests.
- Only nightly and manual runs upload `lina-darwin-arm64`. Extract `lina-darwin-arm64.tar.gz` from the download and unpack it with `tar -xzf lina-darwin-arm64.tar.gz`. The archive preserves executable permissions. Run `./lina-node --version` and `./lina-agent-runtime --version` to check the pair before use.
- **`workflow_dispatch`:** runs every suite in full. The core starts one on a `lina-checks-` branch for a [Forge merge candidate](../core/storage.md#current-storage-layout). `Lint` and `CI script tests` then read the release tags from `refs/lina/tags/` when they are there.
- **Nightly (`schedule`):** see [Nightly run](#nightly-run).

### Nightly run

Every night at 17:17 UTC (02:17 KST) `ci.yml` runs on the default branch, `main`, with full talk in place of smoke and without browser package self-tests. It has a concurrency group of its own, so a push to `main` does not replace it while it waits.

At 17:17 UTC the Release workflow runs on `main` as well: the whole release build with its macOS engine, which a pull request leaves out ([lina#2055](https://github.com/lina-system/lina/issues/2055)).

- **A red night:** `nightly-ci.yml` ("Nightly CI report") opens the issue "CI: the nightly CI run on main is red" or "CI: the nightly Release run on main is red" with the failed jobs, or comments on it when it is open. The next green nightly run of the same workflow closes it. An issue still titled "on dev" from before the switch is the same issue.
- **A release:** the Release workflow fails a tag while the trunk's last finished full run, nightly or manual (`workflow_dispatch`), is red or none has finished yet (the trunk is the default branch, `main`), or while the tagged commit has no nightly or manual CI run that passed (`scripts/release/ci_passed.py`). Push and merge-queue runs never count: they skip the macOS checks. To release without waiting for the night, run `gh workflow run ci.yml --ref <trunk>` on the head to tag and tag it once that run passes; otherwise start one with `gh workflow run ci.yml --ref <tag>` and re-run the release.

### Automatic revert proposals

A first failure has ten minutes to start its retry (`RETRY_GRACE_SECONDS`). If investigation ends without starting one, the existing sweep immediately marks that run red and records `Retry investigated <run id>` on the failed commit, so later refreshes agree. Without that record they treat the run as red once the ten minutes have elapsed. A running or successful second attempt does not turn the first failure into a blocker. A second attempt cancelled before any job started does not hide it, and the ten minutes then count from that cancellation.

A cancelled or timed-out Quick or full CI push to `main` blocks ordinary merges immediately if a job started. A waiting push replaced before any job started has no verdict. A startup failure blocks even with zero jobs. A manual retry keeps the previous red verdict until the retry finishes.

A failed Quick or CI push to `main` gets one retry of the failed jobs. A confirmed failure in either workflow blocks ordinary merges until that workflow passes again. The existing merge gate refreshes open PR heads when results arrive. This refresh is asynchronous. A merge can still complete before the status changes. Check failed refresh runs and rerun them immediately.

For a red push, follow [manual recovery](delivery.md#when-main-turns-red). No push to `main` opens a revert. The nightly investigation can still propose a draft for a single verified merge. An applied migration needs a corrective migration.

### The switch from `dev` to `main`

Land the transition on `dev` first. Once its push checks pass and the queue is empty, rename the trunk to `main`.
The following checks stay in effect throughout the switch.

- The pull request, merge-queue, push and Release pull request filters name both branches. Jobs that act on the trunk (Auto revert, the nightly report, the merge gates and the advisories) compare a run's branch with the repository's default branch, and the scripts take the default branch from the event or `origin/HEAD`, falling back to `main` (`scripts/trunk.py`).
- The merge gate posts one verdict as both `main green` and `dev green`, and takes `main-red-fix`/`dev-red-fix` and `main-red-approved`/`dev-red-approved` as the same labels, so the ruleset can move from `dev green` to `main green` without a gap.
- Right after the rename `main` has no push run, and the merge that would start one waits for `main green`. Only while `ci.yml` has no push run on `main` at all (running, cancelled or finished), and only when the default branch is `main`, `scripts/ci/codex_review_gate.py` reads main's head commit and passes `main green` if every `ci.yml` push run of this repository on `dev` at that exact commit finished and passed. A missing, running, red, cancelled or mismatched run (another commit, branch, event, workflow or repository) leaves the gate pending. The first push run on `main` ends this for good.

### macOS jobs run in the merge queue

On a PR, `_full_pr_path()` selects the full suites for migrations, CI and release settings, and OS-specific code. Unknown diffs and red-fix PRs also run everything. Ordinary node and goal changes run their affected Linux jobs. The full push run covers macOS and Linux arm64 after merge.

Contributor guides and other prose do not trigger full CI even in sensitive folders. `LICENSES/release-notices.txt` lists files to ship and the macOS helper embeds `excluded-apps.txt`, so both trigger full CI. Text used by a particular suite still selects that suite, including `docs/core/engine.md` and `core/src/goals/session.md`.

Standalone `check_*` scripts run with CI script tests and their normal checks. `check_library_tests.py` also selects the library job and `check_rust_fmt.py` selects Linux Rust. `check_old_names.py` triggers full CI because both core and runtime prompt tests import it. Scripts that choose jobs, partition tests or judge results still trigger full CI.

`platform_lane()` in `scripts/ci/classify_changes.py` sets both `macos` and `arm64`. Queue entries run Rust tests on macOS and Clippy and Rust tests on Linux arm64 for these changes, or when detection fails. Each job can reuse its own successful result on the same tree. Both run nightly, on manual runs and on repair PRs labeled `main-red-fix` or `dev-red-fix`. Both skip ordinary PRs.

- Node capacity, placement, goals, workers, judge checks, scheduler scripts and their selected tests. Under `core/`, `_PLATFORM_CORE_PATHS` also includes `src/memory/pages/history.rs`, `src/memory/reembed.rs`, `src/platform/models/model/parts.rs`, `src/adapters/serve/oauth.rs`, `src/adapters/tools/skill_view.rs`, `tests/engine_local/reembed.rs` and the `tests/talk/secrets` prefix.
- Locale and platform paths under `core/`, `storage/`, `cognition-engine/`, and `services/`, and paths containing `macos`, `darwin`, `launchd` or `keychain` outside `apps/`, `agent-runtime/`, `tests/browser/` and `tests/design-eval/`.
- Rust toolchains, Cargo inputs, the core build script, engine native crates and build scripts, worker sources, package manifests, lockfiles and server packaging, plus `.github/workflows/ci.yml`, `.github/actions/`, `.config/` and `scripts/ci/cargo_test_parallel.py`.

The macOS jobs run on sensitive and repair PRs, on full main runs and on the selected paths in the queue. Ordinary PRs skip them.

## The tests' Postgres image

`Rust tests (Linux)`, `Rust tests (Linux arm64)`, both parts of `Engine contract` and `Engine contract (goal)` start PostgreSQL 18 from the pinned `pgvector/pgvector` image of `core/tests/support/postgres-image`. The tests have a pin of their own, because an installed server stays on the version of `storage/postgres/compose.yaml`, whose data a newer one does not open. `Store tests (installed PostgreSQL)` runs the tests of `memory_suite` for migrations, dumps, backup and restore on that installed version too (the modules `migrate`, `storage_*` and `data_report`, `summaries::migrate_*`, `store::a_migration_*` and `exclusions::an_exclusion_applied_to_an_older_restore*`; `LINA_TEST_POSTGRES=installed`), for every queue entry and never on a pull request, until LINA is built anew on Psyche. Each test store is asked for its version and must have the pin's, also when it runs on a PostgreSQL installed on the machine. Before their tests, `.github/actions/test-image` (`scripts/ci/test_image.py`) loads it from the Actions cache, keyed by OS, architecture and the pinned digest, and keeps it only when its id is the one recorded when it was pulled by that digest. On a miss it pulls the image by its digest, up to five times with 15, 30, 60 and 120 seconds between attempts, each failure a warning that names the pull, and checks the digest. It names the image `lina-test-postgres:<digest>` in `LINA_TEST_IMAGE`, which the tests' `support` module runs instead of pulling. It also takes `pg_dump`, `pg_restore` and `psql` out of that image and puts them first on `PATH`, because the runner's own are older and refuse the server. A client of another major version than the store's stops the tests. `Test image cache (x64)` saves it on push to `main`. `Rust tests (Linux arm64)` saves the ARM copy nightly.

`App (build, test and capture)` and both `Core talk (browser)` jobs use a Postgres on the runner instead. `.github/actions/runner-postgres` installs the same versions there from the PostgreSQL project's apt archive, with the signing key and each version pinned. Chromium drops a page load with `ERR_NETWORK_CHANGED` when a container's network interface appears or disappears, so no container may start or stop while the browser specs run.

## Runners and toolchain

- Every workflow runs on GitHub-hosted runners only (`ubuntu-24.04`, `ubuntu-24.04-arm`, `macos-latest`, and `macos-15`).
- Rust toolchains are pinned per workspace: `rust-toolchain.toml` (`1.100.1`) for the core workspace, `agent-runtime/rust-toolchain.toml` (`nightly-2026-11-08`) for the engine, and `apps/native/rust-toolchain.toml` (`1.100.1`) for the native apps. `check_rust_toolchain_pin.sh` fails if a workflow or script overrides the toolchain with `cargo +...`, `rustup toolchain install <version>`, or `RUSTUP_TOOLCHAIN=...`.
- Release notes and public text check: `node apps/scripts/check-personal-data.ts --files README.md CHANGELOG.md`.
- Release archives in `release.yml`: `lina-server-<version>-linux-x86_64.tar.gz` and `lina-server-<version>-linux-arm64.tar.gz` (`lina-core`, `lina-node`, `lina-telegram`, `lina-agent-runtime`, `install.sh`, `lina-server.service`, `apps/`, `skills/`, `store/`, `licenses/`, laid out by `scripts/release/pack_server.sh`) and `lina-agent-runtime-<version>-macos-arm64.tar.gz` (`lina-agent-runtime`, `licenses/`), plus `SHA256SUMS` and build provenance attestations.
- `Install (linux-x86_64)` and `Install (linux-arm64)` in `release.yml` run `scripts/release/check_install.sh` on that run's archives. Each verifies a clean install, a first answered message and an unchanged second install, then runs `scripts/release/check_upgrade.sh`: the published release just before it (`scripts/release/previous_release.sh`) is installed, a first install cut short is finished and upgraded, a failing backup stops the upgrade, the upgrade takes a backup and refuses a second run beside it, the upgraded server answers a message, the printed command restores the backup under that release, an upgrade killed while it replaces the programs is recovered with both restore commands intact, and a failed migration keeps printing its way back until the upgrade finishes. A chat room left out or a device removed after the upgrade never comes back: a release that cannot repeat that is refused, and one that can goes back without them. The tag-only release page needs both. The Release workflow runs every night at 17:17 UTC, manually and on PRs changing `release.yml`, `scripts/release/`, `LICENSES/release-notices.txt` or the two installers, service unit or AppArmor profile under `deploy/server/`. A pull request leaves out the macOS engine, which the nightly run builds (lina#2055). A red nightly Release run opens its own issue (`nightly-ci.yml`); the tag check reads `ci.yml`'s nightly runs.

## Domain boundaries

`scripts/ci/check_domain_boundaries.py` holds the core domain rules of [ARCHITECTURE.md](../ARCHITECTURE.md#shared-contracts) in `lina-core`:

- **Directions.** Production code under `core/src/<domain>` names another domain (`crate::<domain>::…`) only along an arrow: `talk` uses `goals`, `memory`, `world`, `permissions` and `channels`; `goals` uses `memory`, `world` and `permissions`; `memory` uses `permissions`, `channels` and `capture`; `world` uses `permissions`; `channels` uses `talk`, `memory` and `permissions`; `capture` uses `memory` and `permissions`. `world → permissions` has no arrow in the diagram; it is allowed because every risky call passes `permissions` first.
- **Schemas.** An SQL string in a domain's production code names tables, views and functions of its own schema and `public` only, also along an arrow, and the check tells reads, writes and function calls apart.
- **Platform modules.** A shared-platform module that holds its own tables (`PLATFORM` in the script: `core/src/scheduler`, owning `public.routines` and `public.fires`, and the node registry `core/src/nodes.rs`, owning `public.nodes` and `public.node_asks`) is bound by no arrow and calls any domain's code, but its SQL names no domain's tables, and no other module's SQL names its tables. It adds no directions for platform code.
- **Table placement.** Not in this script: `memory_suite::migrate` runs every migration on a real store and requires the event stream, model ledger, settings, push, scheduler and node tables in `public`. Only Postgres knows which statements of a migration ran.

A crossing is known by its file, its rule and its target (a `crate::` path or a schema-qualified object), and an SQL crossing also by how many string literals name it, so moving lines changes nothing. `.github/domain-boundary-allowlist.txt` lists the crossings that were already there. The check fails on a crossing the list lacks or exceeds, even when another one is removed in the same change, and on a listed crossing the code no longer has: `--shrink` drops it, so a removed crossing cannot come back. A moved file is a new path, and its lines move with it.

Not checked, and why:

- Code outside the domain modules (`tools`, `serve`, `wire`, `forge`, `voice` and the rest) names domain tables directly. ARCHITECTURE.md gives these modules no direction yet.
- What a domain reaches through a name re-exported in `core/src/lib.rs`, or through `application` and `adapters`. Only a direct `crate::<domain>` path counts.
- Database function bodies. A function moved with `ALTER FUNCTION … SET SCHEMA` keeps its old text, so only a migrated database holds its final body.
- Whether a migration statement ran. SQL strings are matched against everything a migration creates, renames or moves into a domain schema, read from the migration text whether or not it ran. A name that never existed only widens that list; the list only tells SQL from prose such as `talk.md`.
- SQL assembled at run time, and test code (`#[cfg(test)]` items, `tests.rs`, `tests/` folders). The core sets no `search_path`, so its SQL names every schema.
- A domain that reaches another through a module outside the domains that re-exports it.

## The word `channel`

In docs, OpenAPI descriptions and comments, `channel` names only an outside messenger of the [`channels` domain](../core/channels.md). `scripts/ci/check_old_names.py` holds this with word lists; it does not understand meaning:

- **Known misuses** (`CHANNEL_MISUSE`), such as `notification channel`, `event channel` or `channel bridges`, fail in every file it reads.
- **Any other use** must match a listed form (`CHANNEL_FORMS`), such as `channel message`, `Slack channel` or `public channels`. The domain's own files (`CHANNEL_HOMES`: a path containing `channel`, and `core/src/memory/readers`) may also use the bare word.
- **Exceptions** (`CHANNEL_EXCEPTIONS`) are path prefixes with a reason: the forked `agent-runtime/`, a test about CSS colours, and the `recall` skill. Migrations up to `0379` never change once applied. The changelog, release notes, the architecture and the manifesto are left out like for the old names.

Name the thing itself ("messenger bridges", "the stop sender"), or say `outside channel`. Add a form only when it always means a messenger. Names in code, code spans, code fences and string literals are not read, so `mpsc::channel()` passes but a comment about `the event channel` written without code marks fails.

It misses prose between an unpaired backtick and the next one in the same paragraph, prose after a fence that is never closed, a misuse worded like a listed form, a bare `channel` about something else in the domain's own files, file types without a comment pattern in `COMMENTS`, and other languages, including Korean docs.

## Anti-slop lint rules

`scripts/ci/check_anti_slop.py` scans TypeScript tests (`apps/{client,web,glasses}/src/**/*.test.{ts,tsx}`, `apps/web/tests/**/*.test.{ts,tsx}`, `agent-runtime/lina/test/**/*.test.{ts,tsx}`), TypeScript product code (`apps/{client,web,glasses}/src/**/*.{ts,tsx}` excluding `apps/client/src/api/` and `apps/web/src/kit/`, and `agent-runtime/lina/**/*.{ts,tsx}` excluding `agent-runtime/lina/test/`), and Rust sources (`core/**/*.rs`, `storage/**/*.rs`, `cognition-engine/**/*.rs`, `services/{node,telegram}/**/*.rs`) in the `Lint` job.

- **Two-tier severity:** use `error` only for patterns with zero honest counter-examples (focused `.only` tests, snapshot assertions, `#[ignore]` in Rust, `todo!` and `unimplemented!` in production Rust); use `warn` for judgment calls (`sleep-in-test`, `unannotated-skip`, `broad-module-mock`, `empty-catch`, `unsafe-any-cast`). Pass `--strict` locally to fail on warnings as well. Clippy, which runs on Linux, separately requires a `reason` on lint exceptions in the non-test Rust code of the core, storage, cognition engine, node and Telegram crates (`allow_attributes_without_reason`).
- **Adding a rule:** when a recurring PR review finding warrants automation, add a typed `Rule` entry to `RULES` in `scripts/ci/check_anti_slop.py` and add paired positive (must-catch) and negative (must-allow) fixtures to `RULE_FIXTURES` in `tests/ci/test_check_anti_slop.py`. `pytest tests/ci` enforces that every rule ID in `RULES` carries both fixture kinds.
