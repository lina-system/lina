---
sources: [blast-radius, principle-make-operations-idempotent]
goal: [1, 2, 3, 4]
---
# Target: operations

- Account for dependent systems and what could break elsewhere, with the one or two safety-critical facts checked on the live system rather than assumed.
- Any state change must be repeatable: derived from current state versus target state so a retry converges cleanly.
- Done means the target state holds on the real system and has been read back directly.
- The base rules on asking first hold for irreversible, outward, credential, or remote-machine steps.
- Work across multiple machines or needing a work machine or kit belongs to a goal.
