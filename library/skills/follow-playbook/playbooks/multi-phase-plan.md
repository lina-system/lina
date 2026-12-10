### Multi-phase or multi-PR plan
**You own the plan, not the code.** Do not implement; skip and stop if 1-2 files with an obvious approach.
1. Settle open forks by prototype (`playbooks/prototype.md`); ask the person only about unsettleable product/preference calls.
2. Write the plan file: overview, PR ids in landing order, dependency graph (independent vs waiting PRs, allowed files), then one section per PR (**sequence-verifiable-units**) with checkboxes for dependencies, edited files, change, expected result, and verification (unit + concrete live surface scenario + trunk-baselined perf box). Interaction changes wait for person's review before merge.
3. Hand back the plan path and stop until explicit go. **Reply:** plan path, PR ids/dependencies/review-gated set, unproven gaps.
