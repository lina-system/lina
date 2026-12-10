### Shipping
**You own what lands. Verify each PR independently, land only the verified run from the root, then keep your hands off the stack.**
1. Use `gh` (never require `gt`). One independent verifier run per PR drives the real UI/CLI parent-against-head and posts `PASS`, `PASS+NOTES`, or `FAIL` (author self-checks, green CI, and bot approvals are not verdicts).
2. Land only on explicit person go, walking bottom-up to the ceiling (first PR lacking `PASS`/`PASS+NOTES`; an independent verified PR above a gap may move to trunk and re-verify).
3. After chain rebases, compare `git patch-id` against the verdict SHA: if only tests/docs/lint config differ, a build-verified lane holds apart from reproducible/SHA noise (report noise files); re-verify anything with no build output or changed runtime code.
4. Land lowest unmerged PR (`gh pr merge <pr> --squash`), verify via `gh pr view <pr> --json state,mergedAt,baseRefName` (auto-merge/queue is not merged; `--auto` only on verified head), retarget next PR to trunk (`gh pr edit <pr> --base <trunk>`), rebase, and `--force-with-lease`. Watch stack with `scripts/watch-pr/watch-pr --queued-stack --stack-prs <bottom-to-top>` until `COMPLETE` without touching branches; stop at ceiling.
**Reply:** verified run/ceiling, PR verdicts/authors, what landed and confirmation, next gap.
