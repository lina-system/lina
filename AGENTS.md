# LINA development guide

Start with the [documentation map](docs/README.md) for the design rules and the primary docs for your task.
Read `agent-runtime/AGENTS.md` before editing under `agent-runtime/`. Open the matching skill for your change.

- Issue to merged pull request: `.agents/skills/delivery/SKILL.md`
- Top-level docs (manifesto, architecture, roles, workflows): `.agents/skills/top-level-docs/SKILL.md`
- [Review documentation changes offline](docs/development/docs-viewer.md)
- PostgreSQL migrations and upgrades: `.agents/skills/store-migration/SKILL.md`
- OpenAPI schemas and generated app client types: `.agents/skills/api-contract/SKILL.md`
- Screens: [DESIGN.md](DESIGN.md), then `design-lina-ui` and `verify-lina-app` under `apps/.agents/skills/`

**Never give up on the right solution.**

## Rules that apply everywhere

- **Before you call it a bug,** verify the claim and its intent (`git log -p -S "<symbol>"`).
  Isolation between agent scopes and domains is often the design, an absence can be load-bearing,
  and a fix must name the line where the bug manifests.
- **No defensive clutter:** no wrappers or `try/except: pass` around code that cannot fail, no
  unused flags, and no dead code without E2E proof. Comments keep the WHY and cut the WHAT.
- **Tests:** add one or two invariant tests per fix, proven red on the base. Assert observable
  behavior contracts, never change-detectors or source-reading assertions.
- **Rejected even when well-built:** outbound telemetry without an opt-in gate, third-party
  products in the core tree (ship them outside LINA, such as an MCP server), and fixes that
  destroy the feature they secure.
- **Forked code:** maintain external code independently for LINA without preserving upstream
  abstractions or chasing syncs; keep license rows and notices in sync (`docs/licenses.md`).
- **Security:** `SECURITY.md` defines scope. Report in-scope vulnerabilities privately via GitHub
  Security Advisories, never in public issues, PRs, commits, or comments. Public hardening must
  name the boundary that fails with a repro on `main`.
- **Manifesto and architecture:** follow `docs/MANIFESTO.md` and `docs/ARCHITECTURE.md`, and track gaps
  as issues. Only the owner approves the exact text. A designated delegate may
  [record that decision](docs/development/ci.md#protected-document-review) and handle the PR, even
  from the submitting account. Never infer approval from authorship.
- For a user-visible change, add `changelog.d/<issue>.md` ([format](changelog.d/README.md)).
  Only the release pull request edits `CHANGELOG.md`.
- **PRs:** merge commits via the queue; merge `main` into a branch only per
  [delivery](docs/development/delivery.md#keeping-a-branch-current-trial).

## Code Review Rules

`docs/development/delivery.md`. P1 unless noted:
- The diff misses an item of the PR's `## Done when`.
- Behaviour changed outside the issue's scope (formatting and renames there: P2).
- A test disabled, skipped, or weakened.
