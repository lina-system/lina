# Delivery

How a change reaches `main` under GitHub required checks:

1. **Issue.** Include `## Summary`, observable `## Done when` boxes, `## Context` (`Depends on: #n` or `none`), and `Size: S|M|L` ([template repo](https://github.com/lina-system/.github/tree/main/ISSUE_TEMPLATE)).
2. **Start.** Only start an issue whose `Blocked by` dependencies are closed. Wait for chained dependencies to merge into `main`.
3. **Labels & milestones.** Set milestone (a version such as `0.2.0`, `Upkeep (rolling)`, or a topic's `<Topic> (later)`), kind, and size at open ([versioning](versioning.md)). Urgent blockers carry `priority/1` with a one-line reason.
4. **Pull request.** One PR per issue into `main` from `<type>/<issue>-<slug>`, body with `Closes #<n>`, checked `## Done when`, and `## Verification` (commands + real output; see [Verification](#verification)). For a user-visible change, add `changelog.d/<issue>.md` with [one bullet per change](../../changelog.d/README.md). Otherwise add `no-changelog`. Small one-line fixes/typos may carry `no-issue`.
5. **Parallel work.** Avoid concurrent edits on the same storage/wire/command contract; everything else runs in parallel.
6. **Required checks.** See [CI](ci.md#required-checks-on-main) for the checks that `Lint` runs and the other required jobs. UI PRs (`ui` label) also run browser QA against `apps/.agents/skills/verify-lina-app/`. Automated reviews follow `## Code Review Rules` in [AGENTS.md](../../AGENTS.md).
7. **Merge.** Only enqueue when every required check and `main` CI are green on the current head, with the [enqueue command](#enqueue); never `--admin`. A branch that adds a migration first passes the [migration number check](../../.agents/skills/store-migration/SKILL.md#before-the-last-push-and-before-enqueueing). Never merge over red `main` except via `main-red-fix` (passing a check red on `main` without adding reds) or explicit owner `main-red-approved` label. The gate still takes `dev-red-fix` and `dev-red-approved` as the same labels. Never push past intended red checks.
8. **Post-merge.** Unresolved P2/P3 findings either fix/decline in one small follow-up round or file a normal issue; never file bundle follow-up issues. If `main` turns red, see [When `main` turns red](#when-main-turns-red).
9. **Release.** An epic closes when its issues are done and its exit check passed; during the alpha `0.1.0-alpha.N` is tagged, with the owner's approval, after an epic of milestone `0.1.0` closes, and after it `0.M.P` once its milestone closes ([versioning](versioning.md)).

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
