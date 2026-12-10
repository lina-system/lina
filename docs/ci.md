# CI

GitHub Actions workflows live in `.github/workflows/`:
- `ci.yml` ("CI"): runs on PRs into `dev` and `main`, pushes to `dev`, and `workflow_dispatch`. The first job (`detect`) runs `scripts/ci/classify_changes.py` so unaffected lanes skip cleanly. Non-required jobs in `ci.yml` include `Diff checks` (`check_blob_size.py` 500 KiB cap with exceptions in `.github/blob-size-allowlist.txt`, `check_rust_toolchain_pin.sh`, and supply-chain scan), `App glasses lens (simulator)`, and Linux binary builds.
- `engine.yml` ("Engine"): runs on `engine/`, `crates/lina-mock-magpie/`, or `.github/workflows/engine.yml` changes ([core/engine.md](core/engine.md)).
- `app-native.yml`: checks the `app/native/` workspace skeleton on macOS.
- `cargo-deny.yml`: checks `deny.toml` bans and sources (and advisories on daily or lockfile changes).
- `codeql-swift.yml`: CodeQL Swift analysis for `helper/macos/` (non-required).
- `codex-review-gate.yml` ("Merge gates") and `merge-gate-signal.yml`: set `Codex review`, `Linked issue`, `dev green`, and `Manifesto freeze` commit statuses via `scripts/ci/codex_review_gate.py`.
- `ui-qa.yml`: runs browser QA against `app/.agents/skills/verify-lina-app/` on `ui`-labelled PRs.

## Required checks on `dev` and `main`

Skipped checks count as passed so unrelated diffs do not block. The ruleset requires these 14 checks by exact name:

| Check | Source | Green when |
| --- | --- | --- |
| **Lint** | `ci.yml` | `ruff check .`, `check_migration_numbers.py`, `check_migration_data.py`, `check_agent_text.sh`, `check_ported_notices.py`, `check_skill_homes.py`, `check_old_names.py`, `check_action_pins.sh`, and `check_core_loop_stays_deleted.sh` pass. |
| **Rust tests (Linux)** | `ci.yml` | `cargo fmt --check`, `cargo clippy -- -D warnings`, and `cargo test --workspace` via `scripts/ci/cargo_test_parallel.py` (fails on any `#[ignore]`). |
| **Rust tests (Linux arm64)** | `ci.yml` | Clippy and `cargo test --locked --workspace` on the arm64 runner. |
| **Rust tests (macOS)** | `ci.yml` | `cargo test` of `lina-core` on macOS (Homebrew Postgres with pgvector) when `helper/` or macOS paths change, or on `dev` push. |
| **CI script tests** | `ci.yml` | `pytest tests/ci` when `tests/ci/`, `scripts/ci/`, or `.github/` change. |
| **LINA Helper (macOS)** | `ci.yml` | Swift tests, `unlock` native checks, and helper build pass when `helper/` changes. |
| **App (build, test and capture)** | `ci.yml` | In `app/`: `check:personal`, `npm run generate` (clean git diff on `src/api`), `npm test`, `npm run build`, and Playwright captures pass. |
| **App build (Linux arm64)** | `ci.yml` | In `app/`: `npm test` and `npm run build` pass on the arm64 runner. |
| **Engine contract** | `ci.yml` | `cargo_test_parallel.py --features engine --package lina-core` passes `engine_contract`, `engine_talk`, `contract`, and `engine_api` against a built `lina-engine`. |
| **Engine contract (goal)** | `ci.yml` | `cargo_test_parallel.py --features engine --package lina-core` passes `goal_suite`, `todo_suite`, and `voice` against a built `lina-engine`. |
| **Codex review** | `codex-review-gate.yml` | No unresolved P0 or P1 Codex review comments on the current head. |
| **Linked issue** | `codex-review-gate.yml` | PR body closes an issue or carries the `no-issue` label. |
| **dev green** | `codex-review-gate.yml` | Latest `dev` CI push run passed (or the PR carries `dev-red-fix` or `dev-red-approved`). |
| **Manifesto freeze** | `codex-review-gate.yml` | `MANIFESTO*.md` is untouched or the PR carries `manifesto-approved`, and `ARCHITECTURE*.md` is untouched or the PR carries `architecture-approved`. |

## Other checks in `ci.yml`

- **Library script tests** (on `ubuntu-24.04`) runs when `library/` or `.github/` change. It runs `check_library_tests.py`, which fails when a script under `library/skills` has no test and is not listed with a reason. It then runs the tests of the skills' scripts: `node --test` for the `.mjs` tests, `bun test` for `follow-playbook`, and `npm test` for `statechart`, with the TLC and the Lean that `statechart` pins.

## Runners and toolchain

- Self-hosted Linux runners (`lina-ci`, `lina-ci-heavy`) run x64 and arm64 jobs when the actor is in `LINA_CI_TRUSTED_ACTORS` and the job key is in `LINA_CI_SELF_HOSTED_JOBS`; otherwise jobs run on GitHub runners (`ubuntu-24.04`, `ubuntu-24.04-arm`, `macos-latest`).
- Rust toolchains are pinned in toolchain files per workspace: `rust-toolchain.toml` (`1.100.1`) for the core workspace, `engine/rust-toolchain.toml` (`nightly-2026-11-08`) for the engine, and `app/native/rust-toolchain.toml` (`1.99.1`) for the native app skeleton. `check_rust_toolchain_pin.sh` fails if a workflow or script overrides the toolchain with `cargo +...`, `rustup toolchain install <version>`, or `RUSTUP_TOOLCHAIN=...`.
- Release notes and public text check: `node app/scripts/check-personal-data.ts --files README.md CHANGELOG.md`.
- Release archives in `release.yml`: `lina-core-<version>-linux-x86_64.tar.gz` and `lina-core-<version>-linux-arm64.tar.gz` (`lina-core`, `lina-node`, `lina-telegram`, `lina-engine`, `skills/`, `store/initdb`, `licenses/`), `lina-engine-<version>-macos-arm64.tar.gz` (`lina-engine`, `licenses/`), and `lina-app-<version>.tar.gz` (`app/`, `licenses/`), plus `SHA256SUMS` and build provenance attestations.
