# Delivery

How a change reaches `main` under GitHub required checks:

1. **Issue.** Include `## Summary`, observable `## Done when` boxes, `## Context` (`Depends on: #n` or `none`), and `Size: S|M|L` ([template repo](https://github.com/lina-system/.github/tree/main/ISSUE_TEMPLATE)).
2. **Start.** Only start an issue whose `Blocked by` dependencies are closed. Wait for chained dependencies to merge into `main`.
3. **Labels & milestones.** Set milestone (`Upkeep (rolling)`, a topic's `<Topic> (later)`, or a version's when that release's scope includes the issue), kind, and size at open ([versioning](versioning.md#version-numbers)). An issue without a target version is reviewed [as below](#issues-without-a-target-version). Urgent blockers carry `priority/1` with a one-line reason.
4. **Pull request.** One PR into `main` from `<type>/<issue>-<slug>`, for one issue or a [bundle](#bundling) of small ones. The body has `Closes #<n>` for each issue, checked `## Done when`, and `## Verification` (commands + real output; see [Verification](#verification)). For a user-visible change, add `changelog.d/<issue>.md` with [one bullet per change](../../changelog.d/README.md). Otherwise add `no-changelog`. Small one-line fixes/typos may carry `no-issue`.
5. **Parallel work.** Avoid concurrent edits on the same storage/wire/command contract; everything else runs in parallel.
6. **Required checks.** See [CI](ci.md#required-checks-on-main) for the checks that `Lint` runs and the other required jobs. UI PRs (`ui` label) also run browser QA against `apps/.agents/skills/verify-lina-app/`. Automated reviews follow `## Code Review Rules` in [AGENTS.md](../../AGENTS.md).
7. **Merge.** Only enqueue when every required check and `main` CI are green on the current head, with the [enqueue command](#enqueue); never `--admin`. A branch that adds a migration first passes the [migration number check](../../.agents/skills/store-migration/SKILL.md#before-the-last-push-and-before-enqueueing). Never merge over red `main` except via `main-red-fix` (passing a check red on `main` without adding reds) or explicit owner `main-red-approved` label. The gate still takes `dev-red-fix` and `dev-red-approved` as the same labels. Never push past intended red checks.
8. **Post-merge.** Unresolved P2/P3 findings either fix/decline in one small follow-up round or file a normal issue; never file bundle follow-up issues. If `main` turns red, see [When `main` turns red](#when-main-turns-red).
9. **Release.** An epic closes when its issues are done and its exit check passed; during the alpha `0.1.0-alpha.N` is tagged, with the owner's approval, after an epic of `0.1.0` closes, and after it `0.M.P` once its version's milestones close ([versioning](versioning.md#making-a-release)).

## Bundling

Each pull request gets its own full CI run in the merge queue, and an entry that leaves the queue restarts the runs behind it. Put small related fixes in one pull request by default.

**Bundle** three to five `size/S` issues when all of them are documentation, or when they touch the same module and one session has them ready together.

**Keep alone:**

- a store migration, or a change to a wire, command or API contract
- permissions, secrets, sign-in or anything else in the scope of `SECURITY.md`
- the manifesto and the architecture
- a refactor or optimization across a module, and any `size/M` or `size/L` issue
- a `main-red-fix` and a `priority/1` blocker

**Keep each fix separate inside the bundle:**

1. Name the branch after one of the issues, and write `Closes #<n>` for each. The merge gate requires the branch's issue to be among them.
2. Give each issue its own commits, its own `## Done when` and verification in the body, and its own `changelog.d/<issue>.md`. One fix can then be reverted without the others.
3. If one fix fails a check or gets a P0 or P1 finding that takes more than a quick repair, move it to its own pull request and let the rest go on.

Do not hold a finished fix to fill a bundle, and do not combine pull requests that already wait in the queue. When a bundle turns `main` red, the automatic proposal reverts all of it. Reverting only the commits that caused the failure is enough when they are known.

## When `main` turns red

The failing `main` push run names the commit where a check first went red; the pull request merged there is the cause.

1. **Owner.** The lane or session that merged the cause opens a `main-red-fix` pull request first, before any other work.
2. **One hour.** If no fix has merged within an hour of the first red run, that owner reverts the cause in a `main-red-fix` pull request instead, and reopens its issue.
3. **No owner.** If the session that merged the cause has ended or does not answer, one of the lanes waiting on `main green` takes it on the same terms, and says so to the others first so only one takes it.

Everyone else leaves their pull requests armed for `main green` and does not bisect or fix the same red in parallel.

## Enqueue

`gh pr merge` is refused in this repository ("Auto merge is not allowed for this repository"). A pull request lands through the merge queue with the GraphQL mutation `enqueuePullRequest`, pinned to the head whose required checks you verified. If the head moved since, `expectedHeadOid` makes GitHub refuse the request.

```sh
pr=<number>
read -r id head < <(gh pr view "$pr" --json id,headRefOid --jq '[.id, .headRefOid] | @tsv')
gh pr checks "$pr" --required        # every required check passes on $head
gh api graphql -f id="$id" -f oid="$head" -f query='
  mutation($id: ID!, $oid: GitObjectID!) {
    enqueuePullRequest(input: {pullRequestId: $id, expectedHeadOid: $oid}) {
      mergeQueueEntry { state position }
    }
  }'
```

Entering the queue is not merging. Confirm the result later with `gh pr view "$pr" --json state,mergedAt,mergeCommit`: `state` is `MERGED` once the queue landed it. `OPEN` after the entry disappeared means the queue removed it; read the failed merge-group run before enqueueing again.

## Keeping a branch current (trial)

From 2026-12-17 the owner trials this rule: do not merge `main` into a branch just to be current. Merge `main` into it only when:

1. it conflicts with `main`;
2. a migration number must move above `main`'s ([Store migrations](../../storage/postgres/migrations/README.md));
3. `main` carries a fix or change the branch needs;
4. the branch depends on a change that just merged.

The merge queue still tests the merged tree, so a branch that is behind `main` is not unchecked. The owner ends the trial and restores "merge `main` into the branch before merging" if queue removals caused by merged-tree clashes rise above the 6 of 54 removals measured before the trial.

## Issues without a target version

A review of these issues decides where each one belongs and what it waits for. It changes an issue's milestone, labels and text. It never closes an issue because of its age, milestone or label, and it never leads to a tag: an issue closes when its `## Done when` is met, or when a person records why it is a duplicate or no longer wanted, and a release follows [its own steps](versioning.md#making-a-release) with the owner's approval.

Read the current topics and the issues that have none. Take topic names from this list, not from an older issue or document:

```sh
gh api --paginate 'repos/lina-system/lina/milestones?state=open&per_page=100' --jq '.[] | [.number, .title, .open_issues] | join("  ")'
gh issue list --repo lina-system/lina --state open --search 'no:milestone' --limit 200
```

`Upkeep (rolling)` is maintenance that never finishes as a whole: flaky tests, CI, and follow-ups of merged work. A `<Topic> (later)` milestone groups work toward one outcome that has no version yet. Neither is a release.

| Issue | What to do |
| --- | --- |
| **Rolling follow-up**, in `Upkeep (rolling)` | Keep it there while it is plain maintenance. Move it to an open topic when that topic's outcome depends on it. |
| **Unassigned**, no milestone | Give it the open topic whose outcome it serves, or `Upkeep (rolling)` for maintenance. Add a missing kind, size, `## Done when` and `Depends on`. When no topic fits, leave it unassigned and ask in the issue. |
| **Explicit hold**, says it is on hold | Keep it open in its topic with the hold and its reason. Do not start it. Only a recorded decision lifts the hold; a review does not. |
| **Deferred topic item with a trigger**, says what would start it | Check whether the trigger has happened. If not, leave it. If so, record the evidence in the issue, and it may start under step 2. If the text names no trigger, ask for one. |

Any of them joins a release only when it is explicitly assigned to that release's scope. A trigger that happened, a finished topic or a full milestone does not assign it. Moving an issue to a topic does not start it either.

The [roadmap](https://github.com/lina-system/lina/issues/1) is an index, not product work, so it gets none of these dispositions, whatever milestone it carries. Check it on its own: its topic links open the current open milestones, and the release it calls latest is the latest published one.

History stays as it is. Do not reopen, rename or empty a closed milestone, move its closed issues, or touch a published tag. Older names read as follows:

- **`Later`** (closed) was the one place for all unscheduled work. The `(later)` topics replaced it. Its rule that an issue says why it waits and what would start it still helps, as the trigger above.
- **The one-cycle limit** in the description of `Upkeep (rolling)`, with a sweep before each alpha tag, comes from an earlier version of this page. It is no longer a rule: an old item is not closed or moved for its age, and open upkeep does not hold back a tag.
- **Stage names** such as `M4` or `M5`, and closed milestones such as `0.2.0`, record an earlier plan. An open issue that mentions one is not assigned to that release.
- **`follow-up`** and **`Upkeep`** labels say where an issue came from, not which milestone it belongs to. **`idea`** marks direction kept for later design, and no work starts from it alone. **`priority/1`** is urgency, not a target version.

An issue that CI opened starts in `Upkeep (rolling)` or with no milestone, and may since have moved to a topic ([where CI files its issues](ci.md#where-ci-files-its-issues)). The topic it is in now is the one that counts.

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
