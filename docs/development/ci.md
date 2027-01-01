# CI

CI checks pull requests before [auto-merge](delivery.md#auto-merge) and verifies the combined result on `main`.
While LINA waits for the new core, a green run covers the standalone checks below. Server releases are paused.
See [checks waiting for the new core](not-running-yet.md) for the missing checks and what they need to return.

## Stages and budgets

The workflows live in `.github/workflows/`. The PR targets cover elapsed time for `ci.yml`. Push and nightly budgets cover the longest chain of jobs.

| Stage | Event | What runs there | Budget |
| --- | --- | --- | --- |
| Pull request | `pull_request` | Detection, lint, selected jobs and `PR OK` | p50 15 min, p90 20 min, no job over 15 min |
| After a merge | `push` to `main` | All six jobs plus detection and lint. Quick runs independently. | 30 min |
| Nightly | `schedule` on `main` | All six jobs plus detection and lint | 60 min |

`.github/ci-stages.yml` lists each job's stages and minutes. When adding or moving a job, update its row in the same change. `tests/ci/test_ci_stages.py` checks stage membership and the longest chain along `needs`. Split slow jobs into parallel parts and verify that the test count stays the same.

Every Monday at 03:43 UTC, `pr-trend.yml` checks completed, non-cancelled `pull_request` CI runs created in the last seven days. It also accepts manual runs on the default branch. `scripts/ci/pr_trend.py` reports elapsed time from `created_at` to `updated_at`, the longest job, jobs over 15 minutes, runner wait from job creation to start, and failed runs. Job times come from at most 100 runs spread over the week, because each run costs a request of the hourly limit that the merge gates share. It also reports how often both Quick and CI passed on the merge commit of a revert that week. Reverts without both verdicts count as unknown.

With fewer than 20 runs the workflow writes only a job summary. Otherwise it compares the nearest-rank p50 and p90 with `pull_request_percentiles` in `.github/ci-stages.yml` (minutes). If either exceeds its limit, it opens or updates one `Upkeep` issue with the summary and five slowest runs. It comments and closes the issue when both return within budget.

### Where CI files its issues

| Issue | Opened by | Milestone at open |
| --- | --- | --- |
| A test or check that is flaky twice in a week | `flaky_checks.py` | `Rolling` |
| Pull request CI exceeds its time budget | `pr_trend.py` | `Rolling`, with the `Upkeep` label |
| A nightly run is red | `nightly_issue.py` | `Rolling` |
| A push to the default branch failed CI | `revert_run.py` | `Rolling` |
| The ledger of checks that failed and then passed | `flaky_checks.py` | none |
| A dependency advisory | `cargo-deny.yml` | none |

The first four find `Rolling` by its exact title among the open milestones, and open the issue without a milestone when it is not there. None sets a milestone again later. They find their issue again by its title, so a person can move it to [another milestone](delivery.md#issues-without-a-target-version) and the comments still arrive there.

Renaming one of those four, or taking the `ci` label off the nightly or the push one, hides it from its script, which then opens a second issue the next time it reports the same failure. The push issue names one commit, so a failed push of another commit always opens its own. A PR timing or nightly issue can reopen as a new issue while the failure persists. A flaky test whose issue was closed gets only new ledger comments, so close it on its `## Done when` alone.

## Required checks on `main`

`PR OK` is the only required CI check. The four policy statuses below remain separate. Changing the workflows alone does not update branch protection.

| Check | Source | Green when |
| --- | --- | --- |
| **PR OK** | `ci.yml` | Detection and lint succeed and every [selected job](#how-pr-ok-checks-the-results) has the expected result. |
| **Automated review** | `codex-review-gate.yml` | No P0 or P1 finding in the newest automated review of the current head, except inline findings that a maintainer [declined](delivery.md#declining-a-finding) with a reason. Resolving a thread alone does not clear one. |
| **Linked issue** | `codex-review-gate.yml` | Pull request body closes an open issue in this repository or carries the `no-issue` label. |
| **main green** | `codex-review-gate.yml` | Quick and CI both passed their latest decided `main` runs, started by a push or by hand, or the pull request carries `main-red-fix` (fixing main's red without adding new failures) or `main-red-approved`. See [retry and refresh timing](#automatic-revert-proposals) and [the switch from dev to main](#the-switch-from-dev-to-main). |
| **Manifesto freeze** | `codex-review-gate.yml` | The administrator [records the owner's decision](#protected-document-review) for a changed manifesto. |

`merge-gate-signal.yml` signals pull request changes without checking out code. `codex-review-gate.yml` runs `scripts/ci/codex_review_gate.py` from the default branch to set the statuses on the pull request head.

Changing a label can cancel and restart `Review / Automated review` on the same commit. For a `main-red-fix` PR, `main green` ignores a cancellation only if a successful run of the same check started and finished later. Both runs must match on commit, app and check name. A failure still counts even after a successful rerun. A job with a remaining failure or cancellation cannot prove the repair. Unfinished checks keep the PR waiting.

### How PR OK checks the results

`PR OK` runs on pull requests even when an earlier job failed. `Detect affected areas` and `Lint` must both succeed. Each of the six flags below must be `true` or `false`. A selected job must succeed and an unselected one must be skipped. A missing flag, failure, cancellation or unexpected skip fails the verdict.

`scripts/ci/classify_changes.py` reads both paths of a rename. The table shows ordinary path selection. An unavailable or incomplete diff that cannot be recovered, `main-red-fix` or `dev-red-fix`, and changes to workflows, shared actions, deployment and release scripts, toolchain settings or CI infrastructure select every job. Most standalone `check_*` scripts select CI script tests alone. `check_old_names.py` selects everything. Platform-specific code under `apps/` or `services/` also selects everything on pull requests.

| Job and flag | Inputs | What must pass |
| --- | --- | --- |
| **CI script tests** (`ci_scripts`) | `crates/`, `apps/lina-*`, `contracts/module-graph.json`, `tests/ci/`, `tests/design-eval/`, `.github/`, `scripts/ci/`, `scripts/dev/`, `scripts/release/`, `scripts/trunk.py`, `agents/product/`, `agents/prompts/base/` and the server installer | `pytest tests/ci`, Rust formatting, [replacement workspace checks](#workspace-and-goal-partitions), `node --test "tests/design-eval/**/*.test.mjs"` and the clean checkout check. **Storage tests (PostgreSQL 18)** run beside it with the [Psyche bridge](../../crates/lina-psyche-bridge/tests/postgres/main.rs) and [`lina-core up`](../../apps/lina-core/tests/real/main.rs) |
| **App (build, test and capture)** (`app`) | Client app sources, OpenAPI YAML, root `Cargo.toml`, `contracts/models/efforts.json`, design tokens and browser setup | All three [app parts](#app-parts) |
| **App glasses lens (simulator)** (`glasses`) | Lens sources, shared words, talk text, models, data, fixtures, API and schema inputs, build configuration, version and browser setup (`_GLASSES_PATHS` and `_GLASSES_FILES`) | `build:glasses`, `test:glasses` under Xvfb and the `glasses-lens` capture |
| **LINA Helper (macOS)** (`helper`) | `services/helper/` and `contracts/masking/` | Python tool tests, Swift tests, `unlock` native checks and the ad-hoc signed app build |
| **Browser task suite** (`browser`) | Either browser package or `scripts/ci/browser-apt.sh` | `npm run check` and `npm test` in `tests/browser/` with Chromium |
| **Browser service** (`browser_service`) | Same as Browser task suite | Install the task fixtures and service, then run `npm run check` and `npm test` in `services/browser/` with Chromium |

The two browser jobs run independently. The service imports task fixtures and the task suite exercises the service. The standalone tests use fixtures in the checkout. The service's `test:gate` still needs `lina-node` with `test-tools`.

### Lint

`Lint` runs independently of detection on every CI run. It checks the following even on a prose-only change.

- Web design tokens and prototype canon, documentation viewer tests and build check, `check_agent_text.sh` and `check_arch_doc_links.py`.
- `check_adr_refs.py`: LINA and Psyche both number their [decision records](../decisions/README.md#naming-a-record) from 1, so documents and the design map write `LINA` or `Psyche` before the number. In code it reads only "decision", "record" and "ADR" followed by a number. A named or linked LINA record must exist.
- The pinned [design map check](../../.design-map/POLICY.md#regenerate-and-check) validates cards, release milestones, live paths, Cargo members, proof fields and the generated [summary](../DESIGN-MAP.md). Map-only changes need no product jobs.
- [Domain boundaries](#domain-boundaries), `check_module_graph.py`, `check_role_baselines.py` ([machine baselines](../core/machines.md#baseline-per-role)), `check_core_loop_stays_deleted.sh` and `check_core_calls.py`.
- `check_ported_notices.py`, `check_old_names.py` (including [the word `channel`](#the-word-channel)), [anti-slop rules](#anti-slop-lint-rules) and `check_changelog.py`. Edits to `CHANGELOG.md` require a workspace version change in `Cargo.toml`. Fragments must follow the [release format](../../changelog.d/README.md).
- `check_action_pins.sh`, `check_blob_size.py` (500 KiB cap with exceptions in `.github/blob-size-allowlist.txt`), `check_rust_toolchain_pin.sh`, the supply-chain diff audit, pinned `ruff check .` and the blocking `check-clean-worktree` action.

### App parts

Every part builds the app. `App tests (unit)` runs `check:personal`, regenerates the API types and checks for a clean diff in `apps/client/src/api`, then runs `npm test`. On forks the name check reports that the secret is unavailable.

`App tests (browser-1)` and `App tests (browser-2)` share the Playwright suite through `--shard`. Both install Chromium and WebKit. `CORE_SPECS` excludes only `numbered-reply.spec.ts` and `oauth.spec.ts`, which start a core through `owner-core.ts`. Each browser part must upload `captures-<part>`. Look for `playwright-failures-<part>` for screenshots and attachments after a failure.

### Advisory checks

These workflows run outside `PR OK`.

- `verify-card.yml` checks the design map and highlights changes to sensitive paths. It updates a summary comment on same-repository pull requests.
- `review-gate.yml` checks the automated review and unresolved threads on the current head. The required `Automated review` status still comes from `codex-review-gate.yml`.
- `lint-workflows.yml` runs actionlint and zizmor on workflow changes. The security check reports medium and high findings.
- `scope-canary.yml` inspects failed CI pushes to `main`. For each failed selective job it replays the path classifier in pull request mode and flags possible omissions on earlier merges. The comparison uses paths alone and cannot reconstruct repair labels.
- `cargo-deny.yml` checks bans and sources when a manifest, lockfile, policy or workflow changes. It checks advisories daily and on root lockfile or policy changes. The three remaining workspace manifests resolve without compiling their sources.
- `app-native.yml` builds, tests, runs Clippy and checks formatting for `apps/native/` on macOS when the workspace or its workflow changes, and on manual runs.
- `codeql-swift.yml` analyzes `services/helper/macos/` on changes there and weekly. A `prepare` job checks the cache and, on a miss, populates and saves only the Swift `ModuleCache` (never TRAP files). The cache key covers the runner image, OS build, architecture, build configuration (`debug` or `release`), Xcode/Swift/CodeQL versions, build scripts (`Package.swift`, `codeql_swift_build.sh`, `codeql_swift_extract.py`), and imported frameworks. The `test` and `release` `analyze` jobs run in parallel after `prepare` (`if: ${{ !cancelled() }}`) with separate CodeQL categories. Each restores `ModuleCache` and falls back to full extraction if the cache is missing or unusable. Every step after `codeql-action/init` clears the tracer variables so `libtrace.dylib` never loads into the step shell or delays finalization. `scripts/ci/codeql_swift_build.sh --extract` re-executes cleanly on `arm64` and stages CodeQL's `resource-dir` under `RUNNER_TEMP` so per-job UUID paths do not invalidate cached modules across runners. It compiles natively in 3-way batch mode and invokes `scripts/ci/codeql_swift_extract.py` through `-driver-use-frontend-path`, mirroring CodeQL 2.27.7's `swift/tools/tracing-config.lua`. It fails closed on missing CodeQL environment variables, a loaded `libtrace.dylib` (or unreadable `lsof` output), extractor layout or `tracing-config.lua` drift, any failing compiler or extractor call, unexpected extractor logs, or any tracked Swift file missing from the source archive or lacking a non-empty per-source TRAP file. The test part runs `swift build --build-tests` without executing the suite, because `LINA Helper (macOS)` under `PR OK` runs the same `swift test` suite on `macos-latest`.
- `ui-qa.yml` runs the browser feature map in `apps/.agents/skills/verify-lina-app/` on `ui`-labelled pull requests.

### Workspace and goal partitions

The root Rust workspace and goal partitions await the new core. The native app has its own Cargo workspace and workflow.
The [replacement workspace](../../crates/Cargo.toml) has a separate lockfile. Changes under `crates/`
or `apps/lina-*/` select **CI script tests**. On those PRs and full runs, the job checks and tests
the workspace, denies Clippy warnings on all targets and runs the core, node and Telegram self-checks
offline. To repeat the checks from `crates/`:

```sh
cargo check --workspace --locked
cargo test --workspace --locked
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo run --locked -p lina-core -- --self-check
cargo run --locked -p lina-node -- --self-check
cargo run --locked -p lina-telegram -- --self-check
```

The formatter checks this workspace and checks each remaining Rust file of the original core,
node and Telegram bridge independently.

### Engine-only tests

Runtime package tests moved with the runtime to Psyche. LINA's engine contracts need the new core, a runtime and a mock gateway.

## Protected document review

Only the owner approves the text. One explicit reply in conversation can cover both editions when the review identifies each file and its exact revision. The owner needs no key, signature or GitHub action. Protection covers the English and Korean editions of the manifesto under `docs/` and at their former root paths, including either side of a rename.

1. The designated delegate checks the original decision, its scope and any withdrawal against the exact text in both editions. Keep that evidence private. A prior decision still applies to identical reviewed text within its scope. Stop if the decision is missing or unclear. Changed protected text needs a new decision.
2. The delegate may use the same administrator account that opened the pull request. Apply `manifesto-approved`. Find its latest `labeled` event ID in the pull request's issue events.
3. From that account, post one new comment in this exact format, replacing the placeholders. Use the full pull request head SHA. Keep private details out of the comment.

   `Owner approval recorded for <repository>#<number> at <head> (<label>, event <id>).`

4. To withdraw a decision, remove its label immediately. Record a new decision only after the owner reviews the document again. A new head or a reapplied label needs a new record after checking the text. An edited or deleted comment no longer counts.

GitHub verifies the current administrator, label event, comment author and revision. It cannot verify the private conversation or distinguish people using the same account. The delegate is responsible for recording the owner's actual decision and checking it again before enabling [auto-merge](delivery.md#auto-merge).

## Pushes to `main` and manual runs

- **Push to `main`.** `quick.yml` runs `Quick lint` and `Quick app types` independently on every push without a concurrency group. Quick repeats the [independent lint checks](#lint), including domain boundaries, and checks personal data. It regenerates the app API, checks the diff and runs `npm run typecheck`. Separately, CI finishes the active run and keeps the newest waiting push.
- **Newest commit.** Twice an hour `main-tip.yml` looks at the newest commit of `main`. If its Quick or CI run was cancelled, it repeats that run once. If there is no run, it starts one. It then refreshes `main green` on open pull requests, because a run repeated with the workflow token may finish without waking the gates.
- **Manual run.** `workflow_dispatch` on CI selects every standalone job and calls `quick.yml` as `Quick proof`. This also applies to `lina-checks-` branches for a [Forge merge candidate](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/storage.md#current-storage-layout). Quick also accepts a direct manual run.

After a passing CI run, `flaky-checks.yml` compares earlier attempts. For push, scheduled and manual runs it also compares failed or cancelled runs of those kinds on the same tree in the last seven days. A pull request run records the branch head, so only its own attempts count. `scripts/ci/flaky_checks.py` records failures and timeouts followed by success in the issue "CI: checks that failed and then passed on the same tree", with the runs and test names from logs. A repeat within seven days can open a separate [issue](#where-ci-files-its-issues). Forge candidate branches starting with `lina-checks-` are excluded.

### Nightly run

Every night at 17:17 UTC (02:17 KST) `ci.yml` runs on the default branch, `main`, including both browser packages and the helper. It has its own concurrency group, so a push cannot replace a waiting nightly run.

Nightly Release is paused until 0.0.1. `release.yml` still runs on manual dispatch, on selected release and version changes in pull requests and on `v*` tags. `Version` checks the version, `Public text` checks the README, changelog and available release notes, and `App` builds and verifies the versioned bundle. The `app` artifact includes npm notices and lasts seven days.

Tags still require release eligibility and a passing latest finished nightly or manual CI run on the trunk plus a passing nightly or manual CI run on the tagged commit (`scripts/release/ci_passed.py`). Push runs never count. Even if these checks pass, **Server release unavailable** fails the tag until packaging, installation and upgrade checks return. No server archive or release page is published.

Auto revert records the first nightly CI failure before requesting a retry. `nightly-ci.yml` reports subsequent results and will report nightly Release failures again when the schedule resumes. It opens or updates "CI: the nightly CI run on main is red" or "CI: the nightly Release run on main is red" with the failed jobs. The next green nightly run of the same workflow closes it. An issue still titled "on dev" from before the switch is the same issue.

### Automatic revert proposals

A first failure has ten minutes to start its retry (`RETRY_GRACE_SECONDS`). If investigation ends without starting one, the existing sweep immediately marks that run red and records `Retry investigated <run id>` on the failed commit, so later refreshes agree. Without that record they treat the run as red once the ten minutes have elapsed. A running or successful second attempt does not turn the first failure into a blocker. A second attempt cancelled before any job started does not hide it, and the ten minutes then count from that cancellation.

A cancelled or timed-out Quick or full CI push to `main` blocks ordinary merges immediately if a job started. A waiting push replaced before any job started has no verdict. A startup failure blocks even with zero jobs. A manual retry keeps the previous red verdict until the retry finishes.

A failed Quick or CI push to `main` gets one retry of the failed jobs. A confirmed failure in either workflow blocks ordinary merges until that workflow passes again. The existing merge gate refreshes open PR heads when results arrive. This refresh is asynchronous. A merge can still complete before the status changes. Check failed refresh runs and rerun them immediately.

After the same job fails twice with the same diagnostic, Auto revert compares the last successful push of that workflow with every subsequent first-parent merge. This also applies to nightly CI failures. `revert-probe.yml` runs only the selected job from Quick or CI against an exact commit, without repository secrets or write access. These runs cannot serve as manual CI evidence for a release.

The first failing merge must fail again in its own run and reproduce the diagnostic on its isolated PR head. Later PRs must pass independently. Migrations, workflow changes, conflicting paths, dependencies, joint failures and uncertain evidence require [manual recovery](delivery.md#when-main-turns-red).

The GitHub App opens a draft restoring only the culprit's files and applies `main-red-fix`. A same-repository `revert/` head selects full PR checks even before the label arrives. Its name grants no gate exception. The failed job must pass on the repair before the App marks it ready and requests protected auto-merge for that exact head. Check the tracking issue if any step stops. An applied migration needs a corrective migration.

### The switch from `dev` to `main`

Land the transition on `dev` first. Once its push checks pass, rename the trunk to `main`.
The following checks stay in effect throughout the switch.

- The CI pull request and push filters and the Release pull request filter name both branches. Quick runs on pushes to `main`. Auto revert, the nightly report and the merge gates compare a run's branch with the repository's default branch.
- The merge gate posts one verdict as both `main green` and `dev green`, and takes `main-red-fix`/`dev-red-fix` and `main-red-approved`/`dev-red-approved` as the same labels, so the ruleset can move from `dev green` to `main green` without a gap.
- Right after the rename `main` has no push run, and the merge that would start one waits for `main green`. Only while `ci.yml` has no push run on `main` at all (running, cancelled or finished), and only when the default branch is `main`, `scripts/ci/codex_review_gate.py` reads main's head commit and passes `main green` if every `ci.yml` push run of this repository on `dev` at that exact commit finished and passed. A missing, running, red, cancelled or mismatched run (another commit, branch, event, workflow or repository) leaves the gate pending. The first push run on `main` ends this for good.

### When CI needs macOS

Module `AGENTS.md` files alone require lint and no product tests. Adding a guide to a source change leaves the source selection intact. The helper job runs `python3 -m unittest discover -s tools/tests -v` from `services/helper/macos/`. A failed test fails the job and `PR OK`. The runtime crate tests (`bun run test:rs`) and type checking of `agent-runtime/lina/` belong to Psyche now that the runtime has left this repository.

Ordinary pull requests run on Linux only. Sensitive changes include helper and masking runtime inputs. These select `LINA Helper (macOS)` directly. Full CI also runs the helper on pull requests, pushes, nightly and manual runs. The separate native app and Swift analysis workflows have their own [triggers](#advisory-checks).

## The tests' Postgres image

The store has moved. CI no longer prepares a Postgres image or runs installed-store tests. The standalone browser jobs and app shards use fixtures.

## Runners and toolchain

CI uses GitHub-hosted `ubuntu-24.04` and `macos-latest` runners. The native app uses `macos-15` and its own `apps/native/rust-toolchain.toml`. `check_rust_toolchain_pin.sh` rejects workflow and script overrides such as `cargo +...`, `rustup toolchain install <version>` and `RUSTUP_TOOLCHAIN=...`.

## Domain boundaries

`scripts/ci/check_module_graph.py` compares Cargo's view of the replacement workspace with
`rust_crates` in [the module graph](../../contracts/module-graph.json). Each package path lists
the local crates it may use, including build, test, optional and platform-specific dependencies.
`rust_dev_crates` lists those that only its tests may use. The Psyche bridge implements the ports in
`lina_contract::backend`, and only its tests start a `lina-api` server.
The node and Telegram bridge depend only on `lina-contract`. Each domain exposes its SDK to
`lina-api` and cannot import another domain. The core assembles the API and the Psyche bridge.

`scripts/ci/check_domain_boundaries.py` checks SQL files and Rust string literals in the replacement
crates. Only the owning crate may name a `lina_<domain>` schema. The bridge can declare the names in
`crates/lina-psyche-bridge/src/schema.rs`. Queries there still follow the same ownership rules.
The checker also looks up unqualified table names in the historical inventory, preferring local
tables and respecting names defined by a query's `WITH` clause.

The same script checks production code under `core/src/<domain>` against these rules.

- **Directions.** Direct `crate::<domain>` references follow the allowed arrows. `talk` uses `goals`, `memory`, `world`, `permissions` and `channels`. `goals` uses `memory`, `world` and `permissions`. `memory` uses `permissions`, `channels` and `capture`. `world` uses `permissions` because every risky call passes `permissions` first. `channels` uses `talk`, `memory` and `permissions`. `capture` uses `memory` and `permissions`.
- **Imports.** Memory may also use `talk::records` and goals may use `talk::goals`. Node code can use only the `lina_core` paths in `NODE_API`.
- **Schemas.** The checker distinguishes reads, writes and function calls in Rust SQL literals. Domain code can name its own schema and `public`, subject to ownership rules. `scripts/ci/domain_sql_names.txt` preserves the inventory through migration `0461`, including historical names and routines. The checker verifies its digest and adds any names from local migrations.
- **Platform modules.** The scheduler owns `public.routines` and `public.fires`. The node registry owns `public.nodes`, `public.node_asks`, `public.node_probes` and `public.machine_roster`. `storage_results` owns `public.storage_results`. These modules can call any domain's code, but their SQL cannot name domain tables and other modules cannot use their tables.
- **Table placement.** Only a real store can verify the effects of executed migrations. That test is outside the static check.

A crossing is known by its file, rule and target, plus the number of SQL literals or definitions naming an SQL target. `.github/domain-boundary-allowlist.txt` lists existing crossings. New, excess and stale entries fail even when another crossing disappears. Run `python3 scripts/ci/check_domain_boundaries.py --shrink` after removing a crossing. Entries marked `# permanent: reason` survive removal. Moving lines preserves the entry. Moving the file changes its path.

The checker follows grouped imports, aliases and ordinary module paths. It excludes test code and cannot expand macros, infer types or follow SQL assembled at run time. It can inspect static definitions in local migrations. The pinned names alone cannot check function bodies in migrations that moved to Psyche.

## The word `channel`

In docs, OpenAPI descriptions and comments, `channel` names only an outside messenger of the [`channels` domain](../core/channels.md). `scripts/ci/check_old_names.py` uses word lists.

- **Known misuses** (`CHANNEL_MISUSE`), such as `notification channel`, `event channel` or `channel bridges`, fail in every file it reads.
- **Any other use** must match a listed form (`CHANNEL_FORMS`), such as `channel message`, `Slack channel` or `public channels`. The domain's own files (`CHANNEL_HOMES`) may also use the bare word.
- **Exceptions** (`CHANNEL_EXCEPTIONS`) are path prefixes with a reason. The changelog, release notes and manifesto are left out as for the old names.

Name the thing itself ("messenger bridges", "the stop sender"), or say `outside channel`. Add a form only when it always means a messenger. Names in code, code spans, code fences and string literals are not read, so `mpsc::channel()` passes but a comment about `the event channel` written without code marks fails.

It misses prose between an unpaired backtick and the next one in the same paragraph, prose after a fence that is never closed, a misuse worded like a listed form, a bare `channel` about something else in the domain's own files, file types without a comment pattern in `COMMENTS`, and other languages, including Korean docs.

## Anti-slop lint rules

`scripts/ci/check_anti_slop.py` scans TypeScript tests and product code in the client, web and glasses apps, plus Rust sources in the replacement workspace and the original core, node and Telegram service. Generated API code and the web kit are excluded from the product scan.

- **Two-tier severity.** Use `error` only for patterns with zero honest counter-examples (focused `.only` tests, snapshot assertions, `#[ignore]` in Rust, `todo!` and `unimplemented!` in production Rust). Use `warn` for judgment calls (`sleep-in-test`, `unannotated-skip`, `broad-module-mock`, `empty-catch`, `unsafe-any-cast`). Pass `--strict` locally to fail on warnings as well.
- **Adding a rule.** When a recurring PR review finding warrants automation, add a typed `Rule` entry to `RULES` in `scripts/ci/check_anti_slop.py` and add paired positive (must-catch) and negative (must-allow) fixtures to `RULE_FIXTURES` in `tests/ci/test_check_anti_slop.py`. `pytest tests/ci` enforces that every rule ID in `RULES` carries both fixture kinds.
