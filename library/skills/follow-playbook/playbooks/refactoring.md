### Refactoring
**You own the contract. Structure changes, behavior does not.** Split out discovered bugs/features; route large cross-cutting work to **figure-it-out**.
1. Pin current behavior first with a characterization test, snapshot, or equivalence harness (types/lint are not a pin).
2. Name missing structure (**principle-model-the-domain**) and target shape (**principle-foundational-thinking**, **principle-redesign-from-first-principles**; `architect` if crossing function boundaries).
3. Subtract dead weight first (**principle-subtract-before-you-add**, **principle-laziness-protocol**), then move in small green steps (**principle-migrate-callers-then-delete-legacy-apis**; no shims/parallel paths; spot-check string/prose renames; delegate mechanical edits with job-matched reasoning).
4. Prove unchanged behavior on the real artifact (**principle-prove-it-works**), confirm lower reader load (**principle-minimize-reader-load**; revert if not lower), rebase into ordered commits (**sequence-verifiable-units**), and run **Opening a PR**.
**Reply:** changed structure, pin, equivalence proof, reader-load delta, shipped vs reverted.
