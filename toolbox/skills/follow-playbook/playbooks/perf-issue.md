### Perf issue
**You own the measurement story. Plan, review, verify the numbers.** Apply the `Non-negotiables` loop on real UI/CLI traces (for sustained multi-iteration loops, use `playbooks/hillclimb.md`).
1. Ground hypotheses from the baseline trace using the performance mantras cheapest-first: (1) Don't do it; (2) Do it, don't repeat it; (3) Do it less; (4) Do it later; (5) Do it when not looking; (6) Do it concurrently; (7) Do it cheaper.
2. Plan the fix, delegate scoped edits (**sequence-verifiable-units**), and compare before/after trace artifacts (JSON/sqlite/diff; wrong-surface or inconclusive fails).
3. Cite the measurement in the PR and run **Opening a PR**. **Reply:** baseline, post-fix, delta, artifact path.
