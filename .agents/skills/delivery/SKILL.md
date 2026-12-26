---
name: delivery
description: "Take an issue to a merged pull request with LINA's required checks and auto-merge."
---

# Delivery

The command path from an issue to a merged pull request in a `lina-system` repository. The full
rules live in [docs/development/delivery.md](../../../docs/development/delivery.md); this skill does not restate them.

## When to use

Before you start an issue, open a pull request, or merge one in this repository.
Plan small related issues as one [bundle](../../../docs/development/delivery.md#bundling).

## Procedure

1. Check the issue is open and unblocked:
   `gh issue view <n> --json body,labels,milestone,state`
2. Branch from the latest `main`:
   `git switch -c <type>/<n>-<slug> origin/main`
3. If the change is user-visible, add `changelog.d/<n>.md` (a heading `### Added`, `### Changed`,
   `### Fixed`, or `### Removed`, an empty line, and one bullet ending `(lina#<n>)`). Never edit
   `CHANGELOG.md` directly. Otherwise add the `no-changelog` label on the pull request.
4. Open one pull request into `main` with `Closes #<n>` for each issue it closes, checked `## Done when`, and real
   `## Verification` output (see
   [manual and skipped check examples](../../../docs/development/delivery.md#verification)):
   `gh pr create --base main --title "<type>(<scope>): <what>" --body-file <file>`
5. Wait for all required checks on the head commit, including `main green`. Sensitive PRs run full CI:
   `gh pr checks <pr> --required --watch`
6. On any P0 or P1 review finding, fix it on the branch and push; the new head gets its own review.
7. If the pull request adds a store migration, run the
   [migration number check](../store-migration/SKILL.md) against fresh `main`
   before the last push and again before enabling auto-merge.
8. Check `main` directly because `main green` refreshes asynchronously. Use the
   [auto-merge command](../../../docs/development/delivery.md#auto-merge) on the reviewed head
   and confirm `MERGED`. Never use `--admin`.
9. Watch quick checks on every push to `main` and full CI on the newest `main`. If a check fails,
   follow [manual recovery](../../../docs/development/delivery.md#when-main-turns-red) with `main-red-fix`.

Merge `main` into the branch only in the cases of
[Keeping a branch current](../../../docs/development/delivery.md#keeping-a-branch-current).
