### Hillclimb
**You own the metric and experiment integrity.** One change, one measurement, keep or revert (**prove-it-works**).
1. Ground workload/architecture and select a reproducing case; fix one metric, direction, and target+iteration-floor stop predicate.
2. Build and freeze the measurement harness (**build-the-lever**, vet with **benchmark-checklist**, print error/work counts, median of N), recording baseline and green regression gate.
3. Open `decision.tsv` (**show-me-your-work**, gitignored: id, hypothesis, change, before, after, delta, tests, verdict, note) and read it before each attempt.
4. Loop one architecture-grounded hypothesis per iteration (for perf, use step-2 order from `playbooks/perf-issue.md`): delegate tight-scoped change (**guard-the-context-window**, parallel worktrees per **separate-before-serializing-shared-state**), measure with frozen harness + regression gate, keep/commit (`git add <files>`, never `-A`) only if metric beats noise and tests stay green, else revert (**sequence-verifiable-units**). Unattended runs borrow wake only from `playbooks/autonomous-run.md`.
5. Push past plateaus (pivot, combine near-misses, simplify per **laziness-protocol**) until predicate is met or remaining ideas aren't worth cost; run **Opening a PR** with stacked commits.
**Reply:** metric/target, baseline-to-final delta, iterations (kept vs reverted), 1-line per accepted fix, `decision.tsv` path, best next idea.
