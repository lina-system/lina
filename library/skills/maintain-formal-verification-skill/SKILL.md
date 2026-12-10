---
name: maintain-formal-verification-skill
description: "Bring a project's formal verification back in line with the code after the code changes: find the commits that touched verified code, update the model, harness, or properties to describe the code as it is now, rerun, and say whether each failure is drift in the verification or a bug in the code. Use for /maintain-formal-verification-skill, \"is the model still true to the code\", or after merges and refactors that touched verified code without rechecking it."
disable-model-invocation: true
---
# Maintain a formal verification skill

Keep formal verification skills (`/create-formal-verification-skill` or project-local model checkers/provers) synced after merges, out-of-skill edits, or drift so passes don't verify stale code.

## Outcomes & Edit scope
Classify each check as: **in sync** (no relevant code change, passes), **updated** (verification updated to current code, passes), **bug** (verification matches current code, property fails — finding, not drift), or **blocked** (cannot sync/run; state why). A check can be both **updated** and **bug**.
Edit only models, harnesses, property files, and the verify skill (put updates in their own change, separate from product fixes). Never edit product code unless asked, and never weaken a failing property/model to pass.

## Pass
1. **Find checks:** locate project verify skill(s) running checkers/provers against named code (else stop -> `/create-formal-verification-skill`); record property, covered code, bounds/assumptions, run command, and last sync commit (fallback: last commit touching verification files, stated).
2. **Baseline run:** run each check as-is (a pass only confirms the old description; judge failures in step 5).
3. **Diff covered code:** diff from sync commit to HEAD (including renamed/split/moved functions and new code touching guarded state) and classify each change: **No effect** (against model/harness, not commit message); **Verification stale** (split steps, new/removed branches, moved checks, new state paths, changed value ranges -> update model/harness); **Promise changed intentionally** (cited doc/test/changelog/commit evidence -> update property); **Promise possibly broken** (no evidence -> bug candidate).
4. **Update from code, not result:** map changed paths to code a reviewer can open, keeping indivisible code steps atomic. Update properties only with cited evidence (record old/new wording); keep bounds unless invalidated (report any reduction).
5. **Rerun & Verify:**
   - *Pass:* inject a property-violating break in the new code to confirm the updated check still catches it, then drop the break.
   - *Fail:* replay counterexample step-by-step against real code; fix impossible-in-code steps as verification errors, or report real bugs with introducing commit, code-level step sequence, 1-sentence harm, and un-committed repro evidence.
6. **Update verify skill:** refresh covered code, commands, bounds, assumptions, and sync commit (never advance sync commit on `blocked`), then run the verify skill once end-to-end.

## Report
Per check: outcome + read commits; verification changes + reasons (code shape vs documented promise change); rerun + injected-break check; bugs (steps, harm, introducing commit); uncovered code/gaps. State plainly which failures were verification drift vs code bugs (and note if an old pass ran on a stale description).
