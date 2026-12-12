### Worktree and simulator cleanup
1. Record `df -h /`, then run `scripts/worktree-audit.sh [-b <pr-base-ref>] [repo-path]` (**principle-build-the-lever**, **principle-encode-lessons-in-structure**; background transcript scan).
2. Bucket is advice only; cross-check pinned/active chats (**principle-prove-it-works**). Fan subagents out to inspect `verify-recent-chat` or doubtful rows in the earlier records (**principle-guard-the-context-window**), checking sibling arena/repro worktrees.
3. Pause on irreversible loss (`wip:N`, `scratch:N`, or in-use); clean merged non-in-use worktrees proceed per Autonomy (`git worktree remove --force <path>`, `rm -rf` leftovers, `git worktree prune`), then confirm `df -h /`.
4. Ask before deleting simulators/caches (`xcrun simctl --set testing delete all`, `xcrun simctl delete unavailable`, `xcrun simctl runtime delete <id>`, `DerivedData`, `iOS DeviceSupport`, Cursor backups/snapshots, package caches).
**Reply:** `df -h /` before/after, pruned worktrees, 1-line reason for each kept item.
