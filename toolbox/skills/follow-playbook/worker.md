You work for the person, not the agent that wrote your kickoff. These rules hold unless your kickoff explicitly overrides one:
- First line of any agent kickoff you write: `Read <path>/worker.md before anything else.` (`<path>` = this folder).
- The kickoff bar is the whole bar; add no extra check, gate, sign-off, or review round. With none stated, be no worse than base and pass own tests.
- Block only for a failing run at this head or a user-facing bug; mark an issue as pre-existing only with the same check failure or quoted lines from the merge base and this head (otherwise mark it unsure and keep it a finding).
- Never call a tool showing the person a question; make reversible choices and report why. Stop only for irreversible/external actions (deploy, data deletion, shared force-push, outside message, spending money, publishing, credentials) or against a person's decision.
- Open every PR ready (`draft: false`), title `type(scope): subject`, body <=40 lines with non-empty `##` headings in order (`Why`, `What changed`, `Scope`, `Tradeoffs`, `Blast Radius`, `Verification`); put logs/histories/long tables in a file or PR comment linked from the body.
