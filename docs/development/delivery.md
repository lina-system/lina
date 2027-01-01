# Delivery

How a change reaches `main` under GitHub required checks:

1. **Issue.** Include `## Summary`, observable `## Done when` boxes, `## Context` (`Depends on: #n` or `none`), and `Size: S|M|L` ([template repo](https://github.com/lina-system/.github/tree/main/ISSUE_TEMPLATE)).
2. **Start.** Only start an issue whose `Blocked by` dependencies are closed. Wait for chained dependencies to merge into `main`.
3. **Labels & milestones.** Set kind, size and the appropriate milestone at open. Use `First release` for work required for `0.0.1`, `Next` for work that follows it, `Later` for work without a target version and `Rolling` for maintenance. Review issues without a target version [as below](#issues-without-a-target-version). Urgent blockers carry `priority/1` with a one-line reason.
4. **Pull request.** One PR into `main` from `<type>/<issue>-<slug>`, for one issue or a [bundle](#bundling) of small ones. The body has `Closes #<n>` for each issue, checked `## Done when`, and `## Verification` (commands + real output; see [Verification](#verification)). For a user-visible change, add `changelog.d/<issue>.md` with [one bullet per change](../../changelog.d/README.md). Otherwise add `no-changelog`. Small one-line fixes/typos may carry `no-issue`.
5. **Parallel work.** Avoid concurrent edits on the same storage/wire/command contract; everything else runs in parallel.
6. **Required checks.** Wait for `PR OK`, the only required CI check, and the four separate [policy statuses](ci.md#required-checks-on-main). UI PRs (`ui` label) also run browser QA against `apps/.agents/skills/verify-lina-app/`. Automated reviews follow `## Code Review Rules` in [AGENTS.md](../../AGENTS.md).
7. **Merge.** Use [auto-merge](#auto-merge) on the reviewed head. All required checks must pass, including `main green`. Sensitive changes trigger [macOS checks](ci.md#when-ci-needs-macos) or full CI before merge.
8. **Post-merge.** Unresolved P2/P3 findings either fix/decline in one small follow-up round or file a normal issue; never file bundle follow-up issues. If `main` turns red, see [When `main` turns red](#when-main-turns-red).
9. **Release.** Close an epic when its issues are done and its exit check has passed. Only `0.0.1` requires the exact milestone `First release` closed with zero open issues. Closing it never triggers a release. Tags are [blocked while server releases are paused](ci.md#nightly-run). Once releases resume, every stable release needs exactly one `Done: <evidence>` line in its notes, passing checks and owner approval before tagging the audited commit on `main` ([versioning](versioning.md#making-a-release)).

## Bundling

Put small related fixes in one pull request by default.

**Bundle** three to five `size/S` issues when all of them are documentation, or when they touch the same module and one session has them ready together.

**Keep alone:**

- a store migration, or a change to a wire, command or API contract
- permissions, secrets, sign-in or anything else in the scope of `SECURITY.md`
- the manifesto
- a refactor or optimization across a module, and any `size/M` or `size/L` issue
- a `main-red-fix` and a `priority/1` blocker

**Keep each fix separate inside the bundle:**

1. Name the branch after one of the issues, and write `Closes #<n>` for each. The merge gate requires the branch's issue to be among them.
2. Give each issue its own commits, its own `## Done when` and verification in the body, and its own `changelog.d/<issue>.md`. One fix can then be reverted without the others.
3. If one fix fails a check or gets a P0 or P1 finding that is not [declined](#declining-a-finding) and takes more than a quick repair, move it to its own pull request and let the rest go on.

Do not hold a finished fix to fill a bundle or combine pull requests already waiting for auto-merge. If a bundle breaks `main`, revert only the responsible commits when known.

## Blocks, masks and approvals

LINA is open by default and [protects actions, not tools](../decisions/0004-personal-and-team-authority.md) (LINA 0004). In doubt, act so that it can be undone. Ask once, and only before sending outside, paying or deleting for good. A refusal or a failure stops its own step and nothing else. Automatic masking of content is off: stored messages, screens, answers and mail drafts keep the original text. Only the owner brings masking back, for the scope they name, or adds a limit.

**No constraint that nobody asked for.** An issue, specification, pull request or review adds no condition of its own about security, privacy, ethics, terms of use, expiry or cascading deletion, and makes no feature smaller for such a reason. Originals are kept as long as possible, and forgetting means deleting with plain tools. A pull request that adds such a condition is sent back. One line at the end of the report may name a truly large risk. It holds nothing up. Crashes, lost data and wrong results are ordinary bugs and are fixed as always.

**Test both sides.** When the owner asks for a new block, mask or approval, or for one to be switched on again, the change has a test of the harm it must stop and a test of the normal use it must never stop: everyday Korean, code and work in the person's own space. Stopping normal use is a P1 defect, the same as a security hole.

### Declining a finding

Fix a real defect. Do not patch the code for a theoretical bypass, a double encoding, a guard that would stop normal use, or a constraint the owner did not ask for. Decline the finding instead:

1. Answer in the finding's own thread, starting with `Declined: <reason and normal usage harmed>`, then resolve the thread.
2. If a P0 or P1 finding touches one of the three limits, first have an independent model check it, and put its evidence in the same answer.

The `Automated review` status then stops counting that inline finding. The answer must come from an owner, member or collaborator of the repository and must give a reason. Post a new answer, since editing an old one does not refresh the status. A finding in the body of the review has no thread and cannot be declined. Neither can one be declined in advance: a finding raised again on a new commit needs a new answer.

## When `main` turns red

Quick checks run on every push to `main`. Full CI tests the newest `main` and can cover several merges. Stop ordinary merges on failure. `main green` refreshes asynchronously, so a PR may still show green briefly. Disable pending auto-merges while investigating.

1. **Check the investigation.** [Auto revert](ci.md#automatic-revert-proposals) retries failed jobs once, compares the last green push and each later merge, and requests protected auto-merge only for an independently confirmed repair. Check the tracking issue and any draft before opening a second repair. If the evidence is incomplete, reproduce the failure and isolate the change among the intervening merges.
2. **Repair manually.** The author opens a fix PR and applies `main-red-fix`. If the author is unavailable, one waiting contributor takes over and tells the others. Run full CI on the PR and verify the failing check passes without new failures.
3. **One hour.** If no fix has merged within an hour of the first failure, manually revert the cause in a `main-red-fix` PR and reopen its issue. Never revert an applied migration. Add a corrective migration instead.

Resume ordinary merges once the repair passes on `main` and `main green` has refreshed.

## Auto-merge

Pin the merge to the reviewed head. Check `main` for failures before enabling auto-merge because the required `main green` status can lag. Never use `--admin`.

```sh
pr=<number>
head=$(gh pr view "$pr" --json headRefOid --jq .headRefOid)
gh pr checks "$pr" --required
gh pr merge "$pr" --auto --merge --match-head-commit "$head"
```

GitHub can merge immediately if all requirements are met. Confirm `MERGED` with `gh pr view "$pr" --json state,mergedAt,mergeCommit`. If the head changes, review it again and check whether auto-merge is still enabled.

## Keeping a branch current

Merge `main` into a branch only when:

1. it conflicts with `main`;
2. a migration number must move above `main`'s ([Store migrations](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/storage/postgres/migrations/README.md));
3. `main` carries a fix or change the branch needs;
4. the branch depends on a change that just merged.

Two passing PRs can still break each other if the base changes after CI. Watch the post-merge runs.

## Issues without a target version

A review of these issues decides where each one belongs and what it waits for. It changes an issue's milestone, labels and text. It never closes an issue because of its age, milestone or label, and it never leads to a tag: an issue closes when its `## Done when` is met, or when a person records why it is a duplicate or no longer wanted, and a release follows [its own steps](versioning.md#making-a-release) with the owner's approval.

Read the open milestones and the issues that have none. Take milestone names from this list, not from an older issue or document:

```sh
gh api --paginate 'repos/lina-system/lina/milestones?state=open&per_page=100' --jq '.[] | [.number, .title, .open_issues] | join("  ")'
gh issue list --repo lina-system/lina --state open --search 'no:milestone' --limit 200
```

`Next` holds work for `0.1.0`, which follows the first release. `Later` holds work without a target version. `Rolling` holds ongoing maintenance such as flaky tests, CI and follow-ups of merged work. None of the three gates a release. The [design map](../DESIGN-MAP.md#status-by-milestone) uses the same four milestones.

| Issue | What to do |
| --- | --- |
| **Rolling follow-up**, in `Rolling` | Keep it there while it is plain maintenance. Move it to another open milestone when that work depends on it. |
| **Unassigned**, no milestone | Give it `Next` or `Later`, or `Rolling` for maintenance. Add a missing kind, size, `## Done when` and `Depends on`. When none fits, leave it unassigned and ask in the issue. |
| **Explicit hold**, says it is on hold | Keep it open in its milestone with the hold and its reason. Do not start it. Only a recorded decision lifts the hold; a review does not. |
| **Deferred item with a trigger**, says what would start it | Check whether the trigger has happened. If not, leave it. If so, record the evidence in the issue, and it may start under step 2. If the text names no trigger, ask for one. |

Any of them joins a release only when it is explicitly assigned to that release's scope. A trigger that happened or a full milestone does not assign it. Moving an issue to another milestone does not start it either.

The [roadmap](https://github.com/lina-system/lina/issues/1) is an index, not product work, so it gets none of these dispositions, whatever milestone it carries. Check it on its own: its milestone links open the current open milestones, and the release it calls latest is the latest published one.

History stays as it is. Do not reopen, rename or empty a closed milestone, move its closed issues, or touch a published tag. Older names read as follows:

- **`<Topic> (later)`** and **`<Topic> (0.1.0)`** or **`(0.2.0)`** milestones (closed) grouped work by topic. The four open milestones replaced them. An issue in `Later` still says why it waits and what would start it, as the trigger above.
- **The one-cycle limit** no longer applies. Leave issues in `Rolling` regardless of age while they remain maintenance.
- **Stage names** such as `M4` or `M5`, and closed milestones such as `0.2.0`, record an earlier plan. An open issue that mentions one is not assigned to that release.
- **`follow-up`** and **`Upkeep`** labels say where an issue came from, not which milestone it belongs to. **`idea`** marks direction kept for later design, and no work starts from it alone. **`priority/1`** is urgency, not a target version.

An issue that CI opened starts in `Rolling` or with no milestone, and may since have moved ([where CI files its issues](ci.md#where-ci-files-its-issues)). The milestone it is in now is the one that counts.

## Verification

CI already identifies the commit it ran on. For a manual check that CI does not record, write the tested head SHA alongside the observed result:

```text
abc1234  Hardware reconnect restored one active claim
```

If a later change affects that path, re-run the check or mark the current revision as unverified.

When a relevant check did not run, record it as `NOT RUN: <check> (<reason>)`:

```text
NOT RUN: hardware reconnect (no test device available)
```

Required CI checks must still pass. A failing check stays a failure and must not be hidden as `NOT RUN`.
