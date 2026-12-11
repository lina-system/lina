# LINA development guide

What every change in this repository needs and no check can hold. The rest is in the checks, in
a folder's own `AGENTS.md` (read it before editing there), and in the skills under
`.agents/skills/`:

- From an issue to a merged pull request: `.agents/skills/delivery/SKILL.md`.

**Never give up on the right solution.**

## Rules that apply everywhere

- **Before you call it a bug,** verify the claim AND the intent (`git log -p -S "<symbol>"`): the
  isolation is often the design (agent scopes and domain boundaries are isolated on purpose), an
  absence can be load-bearing, and a fix that cannot point to the line where the bug manifests has
  an unverified premise.
- **No defensive clutter:** no wrappers or `try/except: pass` around code that cannot fail, no flags
  nobody sets, no dead code wired in without E2E proof. Comments keep the WHY, cut the WHAT.
- **Tests:** one or two invariant tests per fix, proven red on the base. Behaviour contracts, never
  change-detectors or source-reading tests.
- **Rejected even when well-built:** outbound telemetry without an opt-in gate; third-party
  products in the core tree (ship it outside LINA, e.g. an MCP server); "fixes" that destroy the
  feature they secure.
- **Forked code:** check the license and keep attribution and notices (`docs/licenses.md`,
  `LICENSES/`, `library/NOTICES.md`) when bringing external code in. Maintain it independently for
  LINA; do not preserve upstream abstractions or chase upstream syncs.
- **Security:** `SECURITY.md` is the scope authority. An in-scope vulnerability goes private (this
  repo's Security Advisories, Report a vulnerability), never into a public issue, PR, commit, or
  comment. Hardening outside a live vulnerability is ordinary public work. Name the boundary or
  control that fails, with a repro on `dev`.
- **Manifesto and architecture:** `MANIFESTO.md` says what LINA promises and `ARCHITECTURE.md`
  how it is built; every change follows both, and detailed specs live in `docs/`. Keep
  `ARCHITECTURE.md` and `ARCHITECTURE.ko.md` in sync, track implementation gaps as issues, and
  never write "not yet" in architecture docs. `Manifesto freeze` guards them (`docs/ci.md`). A
  pull request's author never adds `manifesto-approved` or `architecture-approved`; each is added
  only after the owner's own yes names the change.
- **Commits and PRs:** merge `dev` into the branch before merging; PRs join `dev` as merge
  commits (`docs/delivery.md`).

## Code Review Rules

`docs/delivery.md`. P1 unless noted:
- The diff misses an item of the PR's `## Done when`.
- Behaviour changed outside the issue's scope (formatting, renames there: P2).
- A test disabled, skipped, weakened.
