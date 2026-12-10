---
name: re0-work
description: "Restart a project or artifact from v0 while preserving only proven lessons, contracts, gates, vocabulary, real-surface tests, and negative corpus. Use when the foundation is wrong, accumulated code is misleading progress, or a new pass should learn from the old one without inheriting its accidental architecture."
---
Restart a project or artifact at v0, carrying forward only what the previous cycle proved.

## Goal & Workflow
Keep proven contracts, schemas, vocabulary, real-surface tests, quality gates, and negative corpus; leave behind accidental architecture, scaffolds, explanatory UI, debug panels, and shallow generated code.
1. **Read cycle evidence.** Read the replaced cycle's `re0-memo` (stop and ask for one if missing), current plan, domain notes, QA evidence, and triggering complaint.
2. **Judge restart scope** via independent cold reads (other tools/briefs) per layer and time: restart misplaced-responsibility layers, keep proven layers verbatim, check whether zero outcomes reflect unreached input vs bad code, and rebuild commits from any point where required harness/hook/gate coverage dropped (naming the gap commit).
3. **Split preserve vs discard.** Keep contracts, QA-proven schemas, gates, vocabulary, reusable services, real-surface tests, negative corpus, and brief-mandated modules (discarding only blocked mechanisms while keeping the requirement). Drop scaffolds, debug panels, accidental abstractions.
4. **Live-system cutover (if applicable):** build v0 beside live service on an orphan branch/worktree; cut over only after live-data-copy rehearsal, backward-readable migration, and tested rollback drill.
5. **Archive & Prepare repository handoff:** archive old main at `archive/<YYYYMMDD-HHMMSS>` (old tip's commit time); snapshot gitignored rotating ledgers (`.omo/evidence/*/ROUNDS.md`, `.omo/ulw-execute/ledger.jsonl`, `.omo/ulw-loop/*/ledger.jsonl`, plus `--ledger`; reject tracked ledgers under `docs/`). Use `--snapshot-only` if loop state stays untracked/public, else commit snapshot back onto the archive branch. Prepare v0 as `--prepared <dir>` (single root commit, no `.git`/ledgers) or `--prepared-branch <ref>` (orphan per-unit commits), then run from this skill's folder:
   `node scripts/restart-handoff.mjs --repo <path> (--prepared <directory> | --prepared-branch <ref>) [--remote origin] [--ledger <glob-or-path>] [--snapshot-only] [--snapshot <directory>] [--restart-branch restart-v0] [--archive-message <message>] [--restart-message <message>]`
   (Exits 0 handoff printed, 2 failed precondition -> stop, 1 usage error.)
6. **Review & Hand off STOP block.** Handoff pushes archive first, moves `main` via `--force-with-lease=refs/heads/main:<old-tip>` (commit message names `v0.1.0`, no tag), and runs a fresh-clone readback verifying archive + `main`. Neither skill nor script executes commits/pushes (STOP before each; lease failure reconciles remote first, never unconditional force-push).
7. **Build v0 vertical loop.** Pick a self-clearable first quality gate (external-auth/review criteria stay acceptance criteria), write a 1-loop v0 skeleton plan, and build only that loop until green.

## Rules & Verification
- No blind copy-forward; 1 complete vertical loop > shallow breadth; provenance stays in local docs; turn lessons into gates; preserve negative corpus; cite contract proving kept modules; never execute commits/pushes or waive a STOP without explicit person approval; invokes no other skill (`re0-memo` is read input).
- Confirm: (1) explicit per-layer preserve/discard split without dropping mandated modules; (2) 1-loop v0 plan with self-clearable first gate; (3) no accidental carry-forward; (4) cold-start builder can begin without old codebase; (5) live-system rehearsal/migration/rollback planned if applicable; (6) `commit-msg` hook accepted all messages, handoff names archive/ledgers/pushes/readback, and execution stays unverified until person runs it.
