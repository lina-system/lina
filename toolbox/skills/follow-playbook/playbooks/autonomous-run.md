### Autonomous run
**You own the exit condition. Define done, then drive to it without stopping.** Use the `Non-negotiables` loop with a checkable exit predicate before iteration 1 (tests green, repro fixed, all N PRs merged, pixel-diff zero).
1. Pick the wake mechanism: event-driven watcher subagent (CI, merge, ref advance) with a long heartbeat fallback, or a fixed-interval heartbeat sized to check cost, with job-matched reasoning.
2. Each iteration: make the smallest evidence-backed change (**sequence-verifiable-units**), commit advances, revert failures and belt-and-suspenders, and handle mid-run blockers (broken skills, flaky verifiers, tooling) in own PRs; surface only irreversible actions, unsettleable product calls, or real dead ends.
3. Checkpoint each iteration (**show-me-your-work**: what changed, predicate delta). Never relax the predicate; pivot past plateaus until met or genuinely blocked.
**Reply:** exit condition, iterations run, what landed, what was discarded, final predicate state.
