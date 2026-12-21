---
sources: [sharpen, principle-prove-it-works, scopechk]
goal: [2, 3]
---
# Method: work-on

1. Read the target and context (`search`, `open`, `read`), confirm it fits the named place, and say back in one line what the change is for.
2. When asked to review and fix, review the target first to find what is wrong, then make the change.
3. Pin the concrete check that proves the change worked before editing.
4. If two readings survive, take the likelier one and state the assumption in one line; ask with `clarify` only where the base rules require it.
5. When the change needs a work machine or a kit, or spans more than this turn, open a goal with `goal_open` (`how` and `what`) carrying what to reach, done-when, proof, and allowed outward steps; do none of that work in chat. When unsure of the route, take the likelier one and state the assumption in one line.
6. Otherwise apply the change, check the real result where it will be used, and report what changed. The base rules on asking first hold.

Stop once the verified result is shown or the goal is opened.
