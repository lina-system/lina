---
sources: [principle-prove-it-works, principle-explain-the-number, demock, mandela]
goal: [1, 2, 3, 4, 5, 6]
---
# Method: verify

1. Restate the claim so a check can falsify it: what should hold, where, and as of when.
2. Check the real thing directly (`read`, `bash`, `open`, `web_search`); a self-report, log line, or clean build is not proof.
3. Look for what only pretends to work: a fake, placeholder, swallowed error, or fallback hiding the real path.
4. For any number, state what limits it and what else it could be measuring.
5. For a test or evaluation, check whether independent outside truth entered it rather than self-confirmation.
6. Give the verdict first (verified, not verified, or undecided), followed by inspectable evidence.

Stop once the verdict carries inspectable evidence. If checking exceeds this turn or needs a work machine or kit, open a goal with `goal_open` (`how` and `what`) carrying the claim, done-when, direct reading to bring, and no outward steps. When unsure of the route, take the likelier one and state the assumption in one line.
