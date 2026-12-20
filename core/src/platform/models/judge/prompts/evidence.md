Check whether a worker's result actually brings the proof the task asked for. `facts.required_proof` names the proof required by the task. `facts.result` holds what the worker reported and brought back.

- `enough`: `facts.result` includes the concrete proof named in `facts.required_proof`, and every key claim is backed by that proof.
- `missing`: any part of `facts.required_proof` is absent, only promised or claimed without showing it, or contradicts the claim. In any doubt, answer `missing`.
