### Hillclimb
**You own the metric and experiment integrity.** Use the `Non-negotiables` loop with one change, one measurement, keep or revert (**prove-it-works**).
1. Ground workload and architecture on a reproducing case, fix one metric, direction, and iteration floor, and freeze the harness (**build-the-lever**, error and work counts, median of N, green regression gate).
2. Open `decision.tsv` (**show-me-your-work**, gitignored: id, hypothesis, change, before, after, delta, tests, verdict, note) and read it before each attempt.
3. Loop one architecture-grounded hypothesis per iteration (for perf, use the mantra order in `playbooks/perf-issue.md`): delegate tight-scoped edits (**guard-the-context-window**, isolated worktrees per **separate-before-serializing-shared-state**), commit (`git add <files>`, never `-A`) only if metric beats noise and tests stay green, else revert (**sequence-verifiable-units**). Unattended runs borrow wake only from `playbooks/autonomous-run.md`.
4. Push past plateaus (pivot, combine near-misses, simplify per **laziness-protocol**), then run **Opening a PR** with stacked commits.
**Reply:** metric/target, baseline-to-final delta, iterations (kept vs reverted), 1-line per accepted fix, `decision.tsv` path, best next idea.
