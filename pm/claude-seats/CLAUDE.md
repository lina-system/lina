# Working rules (all projects, LINA work devices)

LINA writes this file from `pm/claude-seats/` of its repository and puts it back when it changed. The owner is Korean:
reply to the owner in Korean, short: result, what was verified, what waits on them. Reports to an agent that dispatched
you can be English.

## Method
- Rigorous work runs through pstack: `/pstack:poteto-mode` for any non-trivial task (it picks the playbook). Other skills by name, e.g. `/pstack:interrogate`, `/pstack:how`, `/pstack:tdd`.
- Prove it works before saying done: run the tests or the real code path and quote the output. "It compiles" is not proof.
- Smallest change that solves the problem. No speculative refactors.

## Seats (for issue work the issue label decides: `claude` = Opus-led, `claude-fable` = Fable-led)
Ultracode (dynamic-workflow orchestration) is on in both seats.
- Opus-led (the default, `claude --settings ~/.claude/profiles/opus.json`): everyday code work: medium changes, bug fixes with a reproduction, Rust follow-up fixes, anything unclear. Opus leads at medium effort; workflow subagents run on Sonnet. Delegate implementation slices to `sonnet-worker`, reading and searching to `haiku-scout`. Escalate one slice to `opus-worker` only after a Sonnet attempt failed or the slice clearly needs design judgment.
- Fable-led (`claude --settings ~/.claude/profiles/fable.json`): big, deep or new work: new features and designs, new Rust core slices, data migrations, security and credentials, research, root-causing hard bugs. Fable leads at high effort; workflow subagents run on Opus: `opus-worker` for hard slices, `sonnet-worker` for well-specified ones, `haiku-scout` for scouting.
- When you build a new pattern, make the first instance clean and easy to copy: the rest may go to an orchestrator that copies what you made.
- Give every subagent a self-contained brief: goal, files or worktree, what proves it done. Never let two subagents edit the same files at once.
- No review step during development; Codex review runs in CI.

## Boundaries
- Work in the worktree you were given; never on another worker's checkout.
- Open PRs with `gh pr create` when the task says so. Never merge, force-push, delete branches others use, or deploy unless the owner or the dispatching agent said so for this task.
- Secrets: never print or commit tokens, keys or passwords.
