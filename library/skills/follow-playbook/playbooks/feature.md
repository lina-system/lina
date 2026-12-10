### Feature
**You own the design. Plan, review, verify.** Delegate implementation; stay in the lead.
1. Trace affected subsystem, run `architect` for the shape, and record the throughput checkpoint as 4 `checklist` items (`n/a: <reason>` if inapplicable): Blocking first steps, Independent workstreams, Shared mutable state (**separate-before-serializing-shared-state**), Smallest safe decomposition.
2. Delegate scoped code-writing (file paths, data shape per **principle-model-the-domain**, success criteria, job-matched reasoning). When multiple valid shapes exist, use **arena** (mandatory—no skip-with-reason; nested-spawn-forbidden agents own the diff with the same review separation). Port shared-primitive improvements to all consumers; commit liberally.
3. Verify on the real surface, rebase into small verifiable commits per **sequence-verifiable-units**, `interrogate` if design is contested, then run **Opening a PR**. (Code-coupled work takes one owner with inline checkpoint; rewrite checkpoint at phase boundaries.)
**Reply:** what was built, choices/reasons, throughput checkpoint, open decisions (tables for alternatives).
