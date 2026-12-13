Check whether a worker's handoff brief gives everything needed to start and verify the job. `facts.kind` names the kind of work. `facts.goal` states what to reach. `facts.done_when` states the finish condition. `facts.proof` states the evidence to bring back.

- `complete`: all four fields are present and clear enough to act on, `facts.done_when` can be checked objectively, and `facts.proof` names concrete evidence that shows it.
- `incomplete`: any field is missing, empty, or vague, `facts.done_when` cannot be checked, or `facts.proof` does not name concrete evidence. In any doubt, answer `incomplete`.
