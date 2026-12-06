# Delivery

How a change reaches `dev`. GitHub enforces the required checks; the rest is the rule.

1. **Issue.** `## Summary`, `## Done when` (observable checks, as `- [ ]` boxes), `## Context` with `Depends on: #n` (or `none`), `Size: S|M|L`, and an optional `Tool: <claude|claude-fable|agy|cursor> — <reason>` line. Waits between issues are recorded as GitHub issue dependencies (Blocked by). The forms are in [lina-system/.github](https://github.com/lina-system/.github/tree/main/ISSUE_TEMPLATE).
2. **Start** an issue only when its Blocked by list (GitHub issue dependencies) has no open issue and it is in the current sprint. A chained issue starts after the one before it merged into `dev`.
3. **Size and tool** follow the `issue_labels` rules of [lina-system/.github](https://github.com/lina-system/.github/blob/main/scripts/issue_labels.py). Every issue that is not a parent or the Roadmap carries one of four tool labels:
   - `claude`: Claude Code on its Opus-led seat, the default (size M, no size, risky scopes, and small issues with an open design decision, a migration or a security mark).
   - `claude-fable`: Claude Code on its Fable-led seat (research, ideas, new Rust core slices, scaffolds, size L, and at size M or above an open design decision, a migration or a security mark).
   - `agy`: Antigravity — documents (Neon alone) and wide refactors on an existing pattern (Orchestrator).
   - `cursor`: Cursor — size S.

   A `Tool: <claude|claude-fable|agy|cursor> — <reason>` line overrides the rule (ignored without a reason). The seat is decided on the issue, never at hand-off or in the pull request. Wide work outside the automatic refactor rule can be sent to `agy` by hand with a `Tool:` line when three conditions hold: a reference to copy exists in the repository, the work splits into independent pieces, and done is machine-checkable.
4. **One pull request per issue**, into `dev`, from branch `<type>/<issue>-<slug>` (`ci/61-delivery-procedure`). The body has `Closes #<issue>`, the issue's `## Done when` with each box checked (or `N/A: <reason>`), and `## Verification` (commands run and what you saw). A change users see adds one line under `## [Unreleased]` in `CHANGELOG.md`; any other change carries the `no-changelog` label. A typo or one-line CI fix may skip the issue with the `no-issue` label.
5. **Parallel.** Only two things hold back new work: an open issue in its Blocked by list, or work already running on the same contract (storage or config format, command name, shared module, safety path). Otherwise open as many as the work machines have room for, the issues the most others wait on first. Open pull requests, the CI queue and a red `dev` do not hold back new work; a red `dev` stops merging only (step 7).
6. **Required checks** on the head commit:

   | Check | Green when |
   | --- | --- |
   | Lint | `ruff check .` passes, and `scripts/ci/check_migration_numbers.py`, `scripts/ci/check_agent_text.sh` and `scripts/ci/check_action_pins.sh` pass |
   | Rust tests (Linux) | format, Clippy and `cargo test --workspace` passed on Linux. Skipped (green) for a change to `app/` alone |
   | Rust tests (macOS) | passed on a push to `dev`, a manual run, or a pull request or queue entry for a change under `helper/`, `crates/lina-turn-host/`, or `.github/`, a path whose name contains `macos`, `darwin`, `launchd`, or `keychain`, a test file with a `platforms()` call that runs on macOS and not on Linux, or the `dev-red-fix` label, or when `detect` failed. Skipped (green) otherwise |
   | CI script tests | `tests/ci` passed when `tests/ci/`, `scripts/ci/`, `hermes_cli/codex_review_gate.py` or `.github/` changed, on every push to `dev` and every manual run, or when `detect` failed. Skipped (green) otherwise |
   | LINA Helper (macOS) | Swift and native checks passed; skipped (green) when `helper/` did not change |
   | Codex review | Codex's newest review of this head left no P0/P1 finding; a clean second review of the same head (`@codex review`) clears an earlier one's findings |
   | Linked issue | the body closes an open issue of this repository (the branch number among them), or `no-issue` |
   | dev green | the latest `dev` push CI passed; or this is a `dev-red-fix` pull request on whose head at least one check red on `dev` passes (skipped is not passing) and nothing new is red; or the owner approved (step 7). A dev push run that is being re-run is not green until that attempt ends, whatever its earlier attempt said, and a first attempt that is still running is skipped as before |
   | Manifesto freeze | the pull request leaves `MANIFESTO.md` and `MANIFESTO.ko.md` alone, or carries `manifesto-approved` ([ci.md](ci.md#manifesto)) |
   | Manifesto spirit | the reviewer found no concrete conflict with the manifesto in this head's diff ([ci.md](ci.md#manifesto)) |

   Merge gates posts those statuses and `Manifesto freeze` on `pull_request_review` (submitted), `issue_comment` (created, edited), `workflow_run` of CI, `workflow_run` of Merge gate signal (pull request types `opened`, `synchronize`, `reopened`, `edited`, `labeled`, `unlabeled`, base `dev`), and `merge_group`. Details: [ci.md](ci.md). Codex follows `## Code Review Rules` in [AGENTS.md](../AGENTS.md).

   A push of `ci.yml` to `dev` took 53 min 48 s before #1715 (run 47276642274, 2026-12-04T05:49:04Z to 2026-12-04T06:42:52Z) and 14 min 2 s as of run 47324609078 (2026-12-04T11:22:17Z to 2026-12-04T11:36:19Z). Every Python suite runs by itself only when its own files change, and can be started by hand; the store's migration rules are checked by the core's Rust tests. No slice builds a Rust binary: `Parity tests`, which is not a required check, builds the turn host, the store reader and the `lina` entry once and runs the Python tests that need one, for a change to those three crates or to the Python files those tests run on ([ci.md](ci.md)).

   LCM-X (`lcm-x.yml`) and Honcho (`honcho.yml`) are not required checks. Each runs by itself only on a pull request that changes its own files, never because the Rust core, the store's migrations, the runner or the app contract changed; anyone can start it by hand ([ci.md](ci.md)).

   A pull request that changes a screen (label `ui`) also gets one browser QA pass against the feature map. A defect (it breaks Intended behavior or a `Done when` item) blocks the merge like a P1; improvement ideas go into one issue per sprint. Details: [lina-system/lina-app#16](https://github.com/lina-system/lina-app/issues/16).
7. **Merge only when green**: every check on the head and the latest `dev` push CI. Then put it in the merge queue (`gh pr merge --merge`). The queue merges `dev`, the pull requests ahead of it and this one, and runs the Rust tests on Linux, the Linux slices when a Python-tree file changed, the macOS tests (Rust on the `macos` lane, Python on `macos_python`), and LINA Helper when `helper/` changed. It merges only what passes, as a merge commit. The branch is deleted. Never `--admin` (it bypasses the queue) or any other bypass. If Codex is down, `Codex review` stays pending: wait.
   - While `dev` is red, only the pull request that fixes it merges (label `dev-red-fix`: at least one check red on `dev` passes on its head, skipped is not passing, and nothing new is red). Every other pull request waits for `dev` to turn green; starting new work does not wait. The queue applies the same rule: the gate sets the pull request's `dev green` verdict on the queue commit too.
   - No intended red: a new check lands in the same pull request as the fix that makes it pass, or is switched on after that fix merged.
   - The one exception, merging while `dev` stays red: before merging, show Jun why the red must stay, when it turns green and what it blocks meanwhile, and get his approval. He records it with the `dev-red-approved` label. Without it there is no merge over a red `dev` except `dev-red-fix`.
8. **After merge.** Follow-up bundle issues (`chore(<area>): review follow-ups`) are no longer filed. Unresolved P2/P3 findings follow the post-merge round below (the path itself is #539): fix or decline them in one small follow-up round, or file any remaining finding as one ordinary issue with a milestone, a size and a tool label. If `dev` turns red, fix the cause or revert the pull request.
9. **Sprint close.** The owner checks the sprint; only the owner opens the next one. Releases need the owner's approval.

| Step | Now (hermes-ops) | From #63 |
| --- | --- | --- |
| Pick what to open | `lina-next` | `lina work next` |
| Small issue | `quick-issue` | |
| Merge | `lina-merge <owner/repo> <pr> [--wait <min>]` | `lina work merge <repo> <pr>` |
| Audit closed issues | | `lina work audit` |
| P2/P3 follow-ups | | #539 (step 8) |

`lina work merge --branch` opens or updates the PR. With `work.land_merge` off (the default), exit `0` on an open PR means its gates passed and it awaits review. With `work.land_merge: true`, or when calling `lina work merge <repo> <pr>` directly, exit `0` means the PR merged and its post-merge steps completed. Exit `1` means refusal or failure, `2` means invalid usage, and `75` means waiting.

After the queue merges the PR, rerun the same `--branch` command. It checks the linked issues' `Done when` boxes, closes those issues, and files outstanding review follow-ups. A repeat run skips completed updates, even if the remote branch has been deleted.

**P2/P3 follow-ups (#539, path not built yet).** P2/P3 findings never block a merge, so a pull request stays short. Bundle issues are no longer filed. Right after the merge, the same worker run that wrote the pull request (it still holds the context) gets one follow-up round: fix the small P2/P3 findings, or answer each with `won't fix: <reason>`. The result is one small follow-up pull request through the usual path, blocked only by P0/P1; its own P2/P3 findings are fixed in it or declined, and never start a second round. A finding neither fixed nor declined in that round becomes one ordinary issue with a milestone, a size and a tool label. The path itself is tracked in #539.
