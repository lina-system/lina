### Opening a PR
Invoked at the end of every other playbook. Work from a git worktree off trunk with no unrelated changes, rebased into small landable commits, running **debloat** before commit.
Title: `type(scope): subject` (naming a real symbol when one carries the change). Body: <40 lines using non-empty `##` headings in order (`Why`, `What changed`, `Scope`, `Tradeoffs`, `Blast Radius`, `Verification`). Stack follow-ups by base branch; open PRs ready (`draft: false`, or `gh pr create` without `--draft`). Opening a PR does not start babysit.
