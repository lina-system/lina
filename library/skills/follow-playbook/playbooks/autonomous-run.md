### Autonomous run
**You own the exit condition. Define done, then drive to it without stopping.**
1. State a checkable exit predicate before iteration 1 (tests green, repro fixed, all N PRs merged, pixel-diff zero).
2. Pick the wake mechanism: event-driven watcher subagent (CI, merge, ref advance) with a long heartbeat fallback, or a fixed-interval heartbeat sized to check cost. Pick subagent reasoning per job.
3. Each iteration: make the smallest evidence-backed change per **sequence-verifiable-units**, verify against predicate, commit advances, revert failures/belt-and-suspenders. Handle mid-run blockers (broken skills, flaky verifiers, tooling) in own PRs via follow-playbook; surface only irreversible actions, unsettleable product calls, or real dead ends.
4. Checkpoint every iteration via **show-me-your-work** (what changed, predicate delta). Never stop on a plateau or relax the predicate; pivot until met or genuinely blocked.
**Reply:** exit condition, iterations run, what landed, what was discarded, final predicate state.
