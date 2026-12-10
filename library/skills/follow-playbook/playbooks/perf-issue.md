### Perf issue
**You own the measurement story. Plan, review, verify the numbers.** (For sustained multi-iteration loops, use `playbooks/hillclimb.md`.)
1. Capture a baseline trace on the real UI/CLI and vet every number with **benchmark-checklist**.
2. Ground hypotheses from trace using the performance mantras cheapest-first, stopping once target is met: (1) Don't do it; (2) Do it, don't repeat it; (3) Do it less; (4) Do it later; (5) Do it when not looking; (6) Do it concurrently; (7) Do it cheaper.
3. Plan fix (`architect` if crossing a function boundary), delegate scoped implementation, capture post-fix trace (**sequence-verifiable-units**), and compare artifacts (JSON/sqlite/diff; wrong-surface or inconclusive fails).
4. Cite measurement in PR and run **Opening a PR**. **Reply:** baseline, post-fix, delta, artifact path.
