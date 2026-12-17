---
sources: [sharpen, principle-prove-it-works, scopechk, demock]
goal: [1, 2, 4, 5, 6]
---
# Target: code

- Belongs in the named repository and matches its stated scope; if it fits elsewhere, name that repository.
- Done means an observable real result on the live path, not a clean build, stub, or swallowed error.
- Any change to code runs on a work machine, so it is always a goal even for one small task.
- A code goal carries the repository, base branch, deciding check, proof to bring, and allowed outward steps (none unless stated).
- Leave coding steps and worker implementation details to the work kit.
- The base rules on asking first hold for outward steps such as publishing, deploying, or merging outside agreed bounds.
