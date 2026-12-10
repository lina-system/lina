### Bug fix
**You own this task. Plan, review, verify.** Delegate investigation/fix to subagents with job-matched reasoning; ship only the smallest change justified by runtime evidence (revert failed hypotheses and belt-and-suspenders).
1. Reproduce on the real UI/CLI yourself (synthesize/instrument if needed; ask the person only with a specific surface-gap reason).
2. Binary-search root cause using trace + **why** + runtime logs; confirm the surviving mechanism before planning.
3. Plan fix (`architect` if crossing a function boundary) and delegate scoped implementation.
4. Verify original repro passes on the same real surface (unit tests alone don't prove bug absence).
5. Stage failing repro before fix per **sequence-verifiable-units** (**tdd** when a cheap local test exists), then run **Opening a PR**.
**Reply:** broken behavior, root cause, fix, verification, and verbatim failing-then-passing repro output.
