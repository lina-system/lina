# LINA development guide

LINA owns goals, conversations and the nine agents, the record of the day and to-dos, the vault, apps and their API, the macOS helper, LINA Remote, teams and its settings history.
[Psyche](https://github.com/thisisjun786/psyche) is one kernel, two engines and twelve modules ([LINA 0001](docs/decisions/0001-lina-is-a-product-on-psyche.md)): `PIERIA · KERNEL` (Core Slot, Icarus, Daedalus), `MOIRAI · AGENT ENGINES` (Clotho, Lachesis, Atropos)
and `GAIA · FOUNDATION ENGINES` (Mnemosyne, Themis, Rhea, Theia, Phoebe, Tethys). It owns the shared backend: stores of originals, directory, Git server, large files, workers, model gateway, clock, messenger and mail contract with its delivery ledger, and remote approvals.
LINA's existing copy in `core/`, `services/`, `crates/`, `apps/lina-node` and `apps/lina-telegram` stays until a pull request connects Psyche's part and removes it. Add no new shared backend features to it.

The replacement Rust workspace builds in `crates/`. `lina-core up` runs one conversation on Psyche's runtime.
Keep the root workspace and its tests as reference until the new core has replaced them.
See [what does not run yet](docs/development/not-running-yet.md) for the remaining dependencies.

Start with the [documentation map](docs/README.md) for the design rules and the primary docs for your task.
Before editing a folder, read the nearest `AGENTS.md` and the ones above it ([module guides](#module-guides)). This always
applies to `core/`, `apps/` and `services/`. Open the matching skill for your change.

- Issue to merged pull request: `.agents/skills/delivery/SKILL.md`
- Top-level docs (manifesto, agent roles, documentation map): `.agents/skills/top-level-docs/SKILL.md`
- [Review documentation changes offline](docs/development/docs-viewer.md)
- PostgreSQL migrations and upgrades: [Psyche's migration procedure](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/.agents/skills/store-migration/SKILL.md)
- OpenAPI schemas and generated app client types: `.agents/skills/api-contract/SKILL.md`
- Screens: [DESIGN.md](DESIGN.md), then `design-lina-ui` and `verify-lina-app` under `apps/.agents/skills/`
- Audit before a release tag: `.agents/skills/release-upgrade-safety/SKILL.md`

**Never give up on the right solution.**

## DESIGN MAP

Use the [generated map](docs/DESIGN-MAP.md) to find a [card](.design-map/map.json).
Follow the [policy](.design-map/POLICY.md) before implementing it. Confirm agreement, link its issue,
read `design-map brief <id> --agent` and write the failing tests first. Keep completed cards with proof.
After editing the map, run `design-map build --write-doc` and `design-map check --check-doc`.

## STRUCTURE

```text
crates/            replacement Rust workspace and domain libraries
core/              reference server
agents/            LINA's product definition, base texts and worker prompts
apps/              clients and the replacement core, node and Telegram binaries
services/          worker node, Telegram bridge, browser host, macOS helper
contracts/         API schemas and the module graph
deploy/            server and node install, slot image
scripts/           CI, release and development scripts
tests/             CI script tests, browser tasks and design evaluation
docs/              design rules, domain pages, development and operations
.agents/           skills for work on this repository
```

The [module map](docs/development/modules.md) links each moved component to its source.

## WHERE TO LOOK

| Task | Path |
| --- | --- |
| Find how a core domain behaves | [Core documents](docs/core/), then `core/src/<domain>/` |
| Change an HTTP route or a field a client reads | `contracts/openapi/`, `core/src/adapters/` |
| Change an engine, its frames or the storage schema | [Psyche](https://github.com/thisisjun786/psyche) |
| Change a LINA worker role | `agents/prompts/workers/` |
| Change LINA's product definition or base texts | `agents/product/`, `agents/prompts/base/` ([guide](agents/README.md)) |
| Change how a screen looks or behaves | [DESIGN.md](DESIGN.md), [UX laws](docs/design/ux-laws.md) |
| Change a colour, size or font | `docs/design/tokens.json` |
| Change which module may depend on which | `contracts/module-graph.json` |
| Find why a CI job ran or failed | [ci.md](docs/development/ci.md), `scripts/ci/classify_changes.py` |
| Install or upgrade a server | [install.md](docs/operations/install.md), `deploy/server/` |

## MODULE GUIDES

| Folder | Guides |
| --- | --- |
| Core | [core](core/AGENTS.md), [adapters](core/src/adapters/AGENTS.md), [goals](core/src/goals/AGENTS.md), [permissions](core/src/permissions/AGENTS.md), [platform](core/src/platform/AGENTS.md), [talk](core/src/talk/AGENTS.md) |
| Apps | [apps](apps/AGENTS.md), [client](apps/client/AGENTS.md), [web](apps/web/AGENTS.md), [native](apps/native/AGENTS.md) |
| Services | [services](services/AGENTS.md), [node](services/node/AGENTS.md), [browser](services/browser/AGENTS.md), [macOS helper](services/helper/macos/AGENTS.md) |
| Others | [scripts](scripts/AGENTS.md), [tests](tests/AGENTS.md) |

`agents/` and `contracts/` have a README and no guide.

## CONVENTIONS

- **Before you call it a bug,** verify the claim and its intent (`git log -p -S "<symbol>"`).
  Isolation between agent scopes and domains is often the design, an absence can be load-bearing,
  and a fix must name the line where the bug manifests.
- **Open first** ([LINA 0004](docs/decisions/0004-personal-and-team-authority.md#the-constitution)): only sending outside, paying and deleting for good ask, once. A refusal or failure stops its own step
  only. Automatic masking is off. Keep originals as long as possible, and delete with plain tools, without cascades or expiry. Never add a constraint about
  security, ethics, terms or expiry that the owner did not ask for: send such a change back, and answer such a finding with `Declined: <reason>`.
- **Paired tests:** a new block, mask or approval needs a test of the harm it stops and a test of the normal use it must
  let through (everyday Korean, code, the person's own space). Over-blocking is a P1 defect, like a security hole.
- **Tests:** add one or two invariant tests per fix, proven red on the base. Assert observable
  behavior contracts, never change-detectors or source-reading assertions.
- **Forked code:** maintain external code independently for LINA without preserving upstream
  abstractions or chasing syncs; keep license rows and notices in sync (`docs/licenses.md`).
- **Security:** `SECURITY.md` defines scope. Report in-scope vulnerabilities privately via GitHub
  Security Advisories, never in public issues, PRs, commits, or comments. Public hardening must
  name the boundary that fails with a repro on `main`.
- **Records:** write `LINA 0004` or `Psyche 0004`, never a number alone (`scripts/ci/check_adr_refs.py`).
- **Manifesto:** follow `docs/MANIFESTO.md` and the [decision records](docs/decisions/README.md), and track gaps
  as issues. Only the owner approves the manifesto's exact text. A designated delegate may
  [record that decision](docs/development/ci.md#protected-document-review) and handle the PR, even
  from the submitting account. Never infer approval from authorship.
- For a user-visible change, add `changelog.d/<issue>.md` ([format](changelog.d/README.md)).
  Only the release pull request edits `CHANGELOG.md`.
- **PRs:** bundle small related fixes, use auto-merge, and merge `main` into a branch only per
  [delivery](docs/development/delivery.md).
- **Guides and skills:** a path or link in an `AGENTS.md` or in `.agents/skills/` must exist.
  `scripts/ci/check_agent_text.sh` checks this. Update the guide when you move a file it names.

## ANTI-PATTERNS

- **No defensive clutter:** no wrappers or `try/except: pass` around code that cannot fail, no
  unused flags, and no dead code without E2E proof. Comments keep the WHY and cut the WHAT.
- **Rejected even when well-built:** outbound telemetry without an opt-in gate, third-party
  products in the core tree (ship them outside LINA, such as an MCP server), and fixes that
  destroy the feature they secure.
- **A dependency the module graph does not allow.** `scripts/ci/check_module_graph.py` checks the Cargo manifests and some
  script imports. Coordinate graph changes with the checker.
- **Reading or writing another domain's tables.** `scripts/ci/check_domain_boundaries.py` fails. Its allowlist is known debt.
- **A tool or a loop in the core's own model calls.** That work runs on the agent runtime (`scripts/ci/check_core_calls.py`).
- **Changing one side of a frame.** Verify compatibility with the matching Psyche release.
- **Editing a migration that ran.** Existing stores already have it. Add a new one.
- **Ignored Rust tests, `.only` or snapshot assertions.** `scripts/ci/check_anti_slop.py` fails on them.
- **Bringing back an old name.** `scripts/ci/check_old_names.py` lists them and the current ones.
- **Losing licence notices.** Check `docs/licenses.md` and preserve the terms for copied files.
  Keep `LICENSES/module-files.txt` in sync with the LINA Module License 1.1. The four planned folders
  still require a coverage decision when files return. For a new part of `core/src/application/`,
  list covered files individually or name the uncovered part in `MIXED_FOLDERS` in `scripts/ci/check_ported_notices.py`.

## COMMANDS

From the repository root. The module guides have the tests for each folder.

```sh
cargo test --manifest-path crates/Cargo.toml --workspace --locked
npm --prefix apps run typecheck
(cd apps && ./node_modules/.bin/vitest run --config web/vitest.config.ts)
node --test "tests/design-eval/**/*.test.mjs"
bash scripts/ci/check_agent_text.sh
```

## NOTES

- The root, `crates/` and `apps/native/` have separate Cargo lockfiles. Only the native workspace has its own toolchain.
- Run browser host tests in `services/browser/` with sandboxed Chromium.

## Code Review Rules

`docs/development/delivery.md`. P1 unless noted:
- The diff misses an item of the PR's `## Done when`.
- Behaviour changed outside the linked issues (formatting and renames there: P2).
- A test disabled, skipped, or weakened.
- A new block, mask or approval without [paired tests](docs/development/delivery.md#blocks-masks-and-approvals), or one that stops normal use.
- Ask for a stricter guard only with a realistic case that breaks one of the three limits, never for a theoretical bypass, double encoding or a rule the owner did not ask for.
