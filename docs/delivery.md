# Delivery

How a change reaches `dev` under GitHub required checks:

1. **Issue.** Include `## Summary`, observable `## Done when` boxes, `## Context` (`Depends on: #n` or `none`), and `Size: S|M|L` ([template repo](https://github.com/lina-system/.github/tree/main/ISSUE_TEMPLATE)).
2. **Start.** Only start an issue whose `Blocked by` dependencies are closed. Wait for chained dependencies to merge into `dev`.
3. **Labels & milestones.** Set milestone (`MN <name>`, `Upkeep (rolling)`, or `Later`), kind, and size at open ([versioning](versioning.md)). Urgent blockers carry `priority/1` with a one-line reason.
4. **Pull request.** One PR per issue into `dev` from `<type>/<issue>-<slug>`, body with `Closes #<n>`, checked `## Done when`, and `## Verification` (commands + real output). User-visible changes add a single bullet in `changelog.d/<issue>.md`; otherwise add `no-changelog`. Small one-line fixes/typos may carry `no-issue`.
5. **Parallel work.** Avoid concurrent edits on the same storage/wire/command contract; everything else runs in parallel.
6. **Required checks.** `Lint`, `Rust tests (Linux)`, `Rust tests (Linux arm64)`, `Rust tests (macOS)`, `CI script tests`, `LINA Helper (macOS)`, `App (build, test and capture)`, `App build (Linux arm64)`, `Engine contract`, `Engine contract (goal)`, `Codex review`, `Linked issue`, `dev green`, and `Manifesto freeze` (see [ci.md](ci.md)). UI PRs (`ui` label) also run browser QA against `app/.agents/skills/verify-lina-app/`. Codex reviews follow `## Code Review Rules` in [AGENTS.md](../AGENTS.md).
7. **Merge.** Only merge when every required check and `dev` CI are green (`gh pr merge --merge` into the merge queue, never `--admin`). Never merge over red `dev` except via `dev-red-fix` (passing a check red on `dev` without adding reds) or explicit owner `dev-red-approved` label. Never push past intended red checks.
8. **Post-merge.** Unresolved P2/P3 findings either fix/decline in one small follow-up round or file a normal issue; never file bundle follow-up issues. If `dev` turns red, fix or revert immediately.
9. **Release.** Milestones close only when the owner approves the `alpha.N` tag that closes them (`alpha.4` closes M2, M3 and M4; [versioning](versioning.md)).
