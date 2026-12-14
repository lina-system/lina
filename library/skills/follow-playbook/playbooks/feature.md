### Feature
**You own the design. Plan, review, verify.** Use the `Non-negotiables` loop; delegate edits and stay in the lead.
1. Trace affected subsystem, run `architect` for the shape, and record 4 `todo` throughput items (`n/a: <reason>` if inapplicable): Blocking first steps, Independent workstreams, Shared mutable state (**separate-before-serializing-shared-state**), Smallest safe decomposition.
2. Delegate scoped edits (file paths, data shape per **principle-model-the-domain**, success criteria, job-matched reasoning). When multiple valid shapes exist, use **arena** (mandatory, no skip-with-reason; nested-spawn-forbidden agents own the diff with the same review separation). Port shared improvements to all consumers; commit liberally.
3. Rebase into small verifiable commits (**sequence-verifiable-units**) and run **Opening a PR**. (Code-coupled work takes one owner with an inline checkpoint; rewrite it at phase boundaries.)
**Reply:** what was built, choices/reasons, throughput checkpoint, open decisions (tables for alternatives).
