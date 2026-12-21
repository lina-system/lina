### Bug fix
**You own this task. Plan, review, verify.** Use the `Non-negotiables` loop and ship only the smallest change justified by runtime evidence (revert failed hypotheses and belt-and-suspenders).
1. Reproduce on the real UI/CLI yourself (synthesize/instrument if needed; ask the person only with a specific surface-gap reason).
2. Binary-search root cause using trace, **why**, and runtime logs (delegate investigation with job-matched reasoning); confirm the surviving mechanism before planning.
3. Plan the fix and delegate scoped edits.
4. Verify the original repro passes on the same real surface (unit tests alone do not prove bug absence), stage the failing repro first (**sequence-verifiable-units**, **tdd** when a cheap local test exists), and run **Opening a PR**.
**Reply:** broken behavior, root cause, fix, verification, and verbatim failing-then-passing repro output.
