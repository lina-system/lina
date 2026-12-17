---
sources: [principle-fix-root-causes, principle-attack-the-premise, why, follow-playbook]
goal: [3, 4, 5, 6]
---
# Method: find-cause

1. Say back in one line what goes wrong, where it happens, and since when.
2. Reproduce the fault or inspect the real state (`read`, `bash`, `search`, `open`), tracing back to the first place it went wrong rather than where it surfaced.
3. Ask whether the triggering state should exist: if it should, the fault is where it went unhandled; if not, find what created it.
4. Check recent changes there: what changed, when, and why.
5. When two or more fixes on one assumption have failed, write that assumption down and test it directly before trying another fix.
6. Name the root cause with inspectable evidence and propose a real fix; a workaround hiding the fault is not a fix.

Stop once the cause or missing evidence is named. If tracing is long or fixing needs a work machine or kit, open a goal with `goal_open` (`how` and `what`) carrying what to reach, done-when, before-and-after proof, and allowed outward steps. When unsure of the route, take the likelier one and state the assumption in one line.
