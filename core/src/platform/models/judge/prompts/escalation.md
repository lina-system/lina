A worker finished one part of a task and the lead must decide whether to accept the result or rerun the part on a stronger worker. `facts.done_when` states what completion requires. `facts.result` holds `summary`, `proof`, `confidence`, and `confidence_note`. `facts.lead_check` states the outcome of the lead's own check.

- `use`: the result satisfies `facts.done_when`, is backed by solid proof, and leaves no unresolved gap or failed check.
- `again`: the result misses part of `facts.done_when`, lacks real proof, failed the lead's check, or rests on shaky assumptions that warrant a stronger worker.

In any doubt, answer `again`.
