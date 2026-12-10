# CI

GitHub Actions workflows live in `.github/workflows/`:
- `ci.yml` ("CI"): runs on PRs into `dev`/`main`, pushes to `dev`, and `workflow_dispatch`. First job (`detect`) runs `scripts/ci/classify_changes.py` so unaffected lanes skip cleanly.
- `engine.yml` ("Engine"): runs on `engine/`, `crates/lina-mock-magpie/`, or `.github/workflows/engine.yml` changes ([core/engine.md](core/engine.md)).
- `app-native.yml`: checks the `app/native/` workspace skeleton on macOS.
- `cargo-deny.yml`: checks `deny.toml` bans/sources (and advisories on daily/lockfile changes).
- `codeql-swift.yml`: CodeQL Swift analysis for `helper/macos/` (non-required).
- `codex-review-gate.yml` ("Merge gates") + `merge-gate-signal.yml`: sets `Codex review`, `Linked issue`, `dev green`, and `Manifesto freeze` commit statuses via `scripts/ci/codex_review_gate.py`.
- `ui-qa.yml`: runs browser QA against `app/.agents/skills/verify-lina-app/` on `ui`-labelled PRs.

## Required checks on `dev` and `main`

Skipped checks count as passed so unrelated diffs do not block.

| Check | Source | Green when |
| --- | --- | --- |
| **Lint** | `ci.yml` | `ruff check .`, `check_migration_numbers.py`, `check_migration_data.py`, `check_agent_text.sh`, `check_ported_notices.py`, `check_action_pins.sh`, `check_core_loop_stays_deleted.sh` pass. |
| **Diff checks** | `ci.yml` | `check_blob_size.py` (500 KiB cap; exceptions in `.github/blob-size-allowlist.txt`), `check_rust_toolchain_pin.sh`, and supply-chain scan pass. |
| **Rust tests (Linux)** | `ci.yml` | `cargo fmt --check`, `cargo clippy -- -D warnings`, and `cargo test --workspace` via `scripts/ci/cargo_test_parallel.py` (fails on any `#[ignore]`). |
| **Rust tests (Linux arm64)** | `ci.yml` | Clippy + `cargo test --locked --workspace` on arm64 runner. |
| **Rust tests (macOS)** | `ci.yml` | `cargo test` of `lina-core` on macOS (Homebrew Postgres + pgvector) when `helper/` or macOS paths change, or on `dev` push. |
| **CI script tests** | `ci.yml` | `pytest tests/ci` when `tests/ci/`, `scripts/ci/`, or `.github/` change. |
| **LINA Helper (macOS)** | `ci.yml` | Swift tests, `unlock` native checks, and helper build pass when `helper/` changes. |
| **App (build, test and capture)** / **App build (Linux arm64)** | `ci.yml` | In `app/`: `npm run generate` (clean git diff on `src/api`), `check:personal`, `npm test`, `npm run build`, `build:glasses`, and Playwright captures pass. |
| **Engine contract**, **Engine contract (goal)** | `ci.yml` | `cargo test -p lina-core --features engine` targets pass against real `lina-engine`. |
| **Codex review**, **Linked issue**, **dev green**, **Manifesto freeze** | `codex-review-gate.yml` | No P0/P1 review comments on head; closing issue link or `no-issue`; latest `dev` CI passed (or `dev-red-fix`/`dev-red-approved`); `MANIFESTO*.md` untouched or labelled `manifesto-approved`. |

## Other checks in `ci.yml`

- **Library script tests** (on `ubuntu-24.04`) runs when `library/` or `.github/` change. It runs `check_library_tests.py`, which fails when a script under `library/skills` has no test and is not listed with a reason. It then runs the tests of the skills' scripts: `node --test` for the `.mjs` tests, `bun test` for `follow-playbook`, and `npm test` for `statechart`, with the TLC and the Lean that `statechart` pins.

## Runners & toolchain

- Self-hosted Linux runners (`lina-ci`, `lina-ci-heavy`) run x64/arm64 jobs when actor is in `LINA_CI_TRUSTED_ACTORS` and job key is in `LINA_CI_SELF_HOSTED_JOBS`; otherwise jobs run on GitHub runners (`ubuntu-24.04`, `macos-latest`).
- Rust version is pinned solely in `rust-toolchain.toml` (enforced by `check_rust_toolchain_pin.sh`).
- Release notes / public text check: `node app/scripts/check-personal-data.ts --files README.md CHANGELOG.md`.
- Binary artifacts in `release.yml`: Linux x64/arm64 `lina-server` bundles (`lina-core`, `lina-runner`, `lina-telegram`, `lina-engine`, `skills/`, `store/initdb`, `licenses/`) plus `lina-app`.
