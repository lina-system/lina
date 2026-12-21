### Pause safely
**You own a clean stop.** Explicit only; never pause on "keep going" / "don't stop".
1. Stop at a safe atomic boundary, start nothing new, cancel nested subagents, and take no irreversible action (no new PR or push).
2. Commit uncommitted edits as one `wip:` commit on the current branch (note broken tree in 1 line of commit body if broken).
3. Write an off-context resume note (e.g. `$TMPDIR/<slug>-resume.md` for compaction) with intent, progress, verified state, next steps, key files, and gotchas (pointing at any **show-me-your-work** trail).
**Reply:** loop position, disk vs in-head state (paths only), commits/cleanliness, first resume action.
