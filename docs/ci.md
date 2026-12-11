# CI

GitHub Actions workflows live in `.github/workflows/`.

- `ci.yml` ("CI"): runs on pull requests into `dev` and `main`, merge-queue entries (`merge_group`), pushes to `dev`, and `workflow_dispatch`. The first job (`detect`) runs `scripts/ci/classify_changes.py` so unaffected lanes skip cleanly, and `scripts/ci/queue_tested.py` so a merge-queue entry skips jobs that already passed on an identical pull-request tree.
- `engine.yml` ("Engine"): runs on `engine/`, `crates/lina-mock-magpie/`, or `.github/workflows/engine.yml` changes ([core/engine.md](core/engine.md)).
- `app-native.yml` ("App native"): checks the `app/native/` workspace skeleton on macOS.
- `cargo-deny.yml` ("Rust dependency policy"): checks `deny.toml` bans and sources on pull requests, and advisories daily or on lockfile changes.
- `codeql-swift.yml` ("Swift static analysis"): static Swift analysis for `helper/macos/` (non-required).
- `codex-review-gate.yml` ("Merge gates") and `merge-gate-signal.yml` ("Merge gate signal"): set the `Automated review`, `Linked issue`, `dev green`, and `Manifesto freeze` commit statuses via `scripts/ci/codex_review_gate.py`.
- `ui-qa.yml` ("UI QA"): runs browser QA against `app/.agents/skills/verify-lina-app/` on `ui`-labelled pull requests.

## Required checks on `dev` and `main`

Skipped checks count as passed so unrelated diffs do not block. The ruleset requires these 13 checks by exact name.

| Check | Source | Green when |
| --- | --- | --- |
| **Lint** | `ci.yml` | `check_migration_numbers.py`, `check_migration_data.py`, `check_agent_text.sh`, `check_ported_notices.py`, `check_skill_homes.py`, `check_old_names.py`, `check_action_pins.sh`, `check_core_loop_stays_deleted.sh`, `check_blob_size.py` (500 KiB cap; exceptions in `.github/blob-size-allowlist.txt`), `check_rust_toolchain_pin.sh`, the supply-chain diff audit, and `ruff check .` pass. |
| **Rust tests (Linux)** | `ci.yml` | `cargo fmt --check`, `cargo clippy -- -D warnings`, and `cargo test --workspace` via `scripts/ci/cargo_test_parallel.py --jobs 1` (fails on any `#[ignore]`). |
| **Rust tests (macOS)** | `ci.yml` | `cargo test --locked --package lina-core` on macOS (Homebrew Postgres with pgvector, no locale) when `helper/`, macOS paths, or `rust-toolchain.toml` change, on `dev-red-fix`, or on `dev` push. |
| **CI script tests** | `ci.yml` | `pytest tests/ci` passes when `tests/ci/`, `scripts/ci/`, or `.github/` change. |
| **Library script tests** | `ci.yml` | `check_library_tests.py` passes, and `node --test`, `bun test`, and `statechart` (with pinned TLC and Lean) pass when `library/`, `scripts/ci/check_library_tests.py`, or `.github/` change. |
| **LINA Helper (macOS)** | `ci.yml` | Swift tests, `unlock` native checks, and helper app build pass when `helper/` or `.github/` change. |
| **App (build, test and capture)** | `ci.yml` | In `app/`: `check:personal`, `npm run generate` (clean git diff on `src/api`), `npm test`, `npm run build`, and Playwright captures pass. |
| **Engine contract** | `ci.yml` | `cargo_test_parallel.py --jobs 1 --package lina-core --features engine` passes `engine_contract`, `engine_talk`, `contract`, and `engine_api` against a built `lina-engine`. |
| **Engine contract (goal)** | `ci.yml` | `cargo_test_parallel.py --jobs 1 --package lina-core --features engine` passes `goal_suite`, `todo_suite`, and `voice` against a built `lina-engine`. |
| **Automated review** | `codex-review-gate.yml` | No unresolved P0 or P1 automated review findings on the current head. |
| **Linked issue** | `codex-review-gate.yml` | Pull request body closes an open issue in this repository or carries the `no-issue` label. |
| **dev green** | `codex-review-gate.yml` | Latest `dev` push CI run passed, or the pull request carries `dev-red-fix` (fixing dev's red without adding new failures) or `dev-red-approved`. |
| **Manifesto freeze** | `codex-review-gate.yml` | `MANIFESTO*.md` is untouched or the pull request carries `manifesto-approved`, and `ARCHITECTURE*.md` is untouched or the pull request carries `architecture-approved`. |

## Merge queue and `dev` push split

The `dev` merge queue verifies every merge commit before it lands on `dev`, so `ci.yml` splits work across events instead of running the same jobs twice.

- **Pull request and `merge_group`:** run `Lint`, `Rust tests (Linux)`, `Engine contract`, `Engine contract (goal)`, `CI script tests`, `Library script tests`, `LINA Helper (macOS)`, `App (build, test and capture)`, `App glasses lens (simulator)`, and `Rust tests (macOS)` on macOS-specific changes. In `merge_group`, `scripts/ci/queue_tested.py` skips any lane job that already passed on an identical pull-request tree.
- **Push to `dev`:** skips the merge-queue jobs above and runs post-merge verification and release builds only: `Rust tests (macOS)`, `Rust tests (Linux arm64)`, `Linux binaries (x64)`, and `Linux binaries (arm64)`. A pull request with the `dev-red-fix` label also runs these four jobs so a fix proves itself before merging.
- **`workflow_dispatch`:** runs every job as a full manual sweep.

## Runners and toolchain

- Every workflow runs on GitHub-hosted runners only (`ubuntu-24.04`, `ubuntu-24.04-arm`, `macos-latest`, and `macos-15`).
- Rust toolchains are pinned per workspace: `rust-toolchain.toml` (`1.100.1`) for the core workspace, `engine/rust-toolchain.toml` (`nightly-2026-11-08`) for the engine, and `app/native/rust-toolchain.toml` (`1.99.1`) for the native app skeleton. `check_rust_toolchain_pin.sh` fails if a workflow or script overrides the toolchain with `cargo +...`, `rustup toolchain install <version>`, or `RUSTUP_TOOLCHAIN=...`.
- Release notes and public text check: `node app/scripts/check-personal-data.ts --files README.md CHANGELOG.md`.
- Release archives in `release.yml`: `lina-core-<version>-linux-x86_64.tar.gz` and `lina-core-<version>-linux-arm64.tar.gz` (`lina-core`, `lina-node`, `lina-telegram`, `lina-engine`, `skills/`, `store/initdb`, `licenses/`), `lina-engine-<version>-macos-arm64.tar.gz` (`lina-engine`, `licenses/`), and `lina-app-<version>.tar.gz` (`app/`, `licenses/`), plus `SHA256SUMS` and build provenance attestations.

<!-- deliberate old-name negative test: lina-runner -->
