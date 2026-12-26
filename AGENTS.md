# LINA development guide

LINA runs personal agents that share one memory: a Rust server, a TypeScript and Rust agent runtime, owner apps and device services. The [README](README.md) introduces the product.

Start with the [documentation map](docs/README.md) for the design rules and the primary docs for your task.
Before editing a folder, read the nearest `AGENTS.md` and the ones above it ([module guides](#module-guides)). This always
applies to `core/`, `apps/` and `agent-runtime/`. Open the matching skill for your change.

- Issue to merged pull request: `.agents/skills/delivery/SKILL.md`
- Top-level docs (manifesto, architecture, roles, workflows): `.agents/skills/top-level-docs/SKILL.md`
- [Review documentation changes offline](docs/development/docs-viewer.md)
- PostgreSQL migrations and upgrades: `.agents/skills/store-migration/SKILL.md`
- OpenAPI schemas and generated app client types: `.agents/skills/api-contract/SKILL.md`
- Screens: [DESIGN.md](DESIGN.md), then `design-lina-ui` and `verify-lina-app` under `apps/.agents/skills/`
- Audit before a release tag: `.agents/skills/release-upgrade-safety/SKILL.md`

**Never give up on the right solution.**

## STRUCTURE

```text
core/              lina-core, the central server
agents/            shared behaviour rules and worker prompts, compiled into the core
agent-runtime/     the program that runs sessions, model calls and tools (Icarus)
cognition-engine/  pure memory logic: ontology, trust, recall (Moirai)
storage/           PostgreSQL schema, migrations and the storage crate (Mnemosyne)
apps/              web, glasses and native clients
services/          worker node, Telegram bridge, browser host, macOS helper
contracts/         API schemas and the module graph
toolbox/           workflows, kits, skills and scenarios that ship (Larnax)
deploy/            server and node install, slot image
scripts/           CI, release and development scripts
tests/             CI script tests, browser tasks, mock model gateway
docs/              design rules, domain pages, development and operations
.agents/           skills for work on this repository
```

The world engine (Cradle) has no folder yet. Identity access is in `core/src/world/` ([module map](docs/development/modules.md)).

## WHERE TO LOOK

| Task | Path |
| --- | --- |
| Find how a core domain behaves | [docs/core/README.md](docs/core/README.md), then `core/src/<domain>/` |
| Change an HTTP route or a field a client reads | `contracts/openapi/`, `core/src/adapters/` |
| Change a frame between core and runtime | `core/src/adapters/wire/frame.rs`, `agent-runtime/lina/frames.ts`, [engine.md](docs/core/engine.md) |
| Change the schema | `storage/postgres/migrations/` |
| Change a prompt all agents share | `agents/prompts/base/`; worker roles are in `agents/prompts/workers/` |
| Change ranking, recall budgets or ontology rules | `cognition-engine/src/`; the database side is `core/src/memory/` |
| Change a playbook, kit, skill or scenario | `toolbox/` |
| Change how a screen looks or behaves | [DESIGN.md](DESIGN.md), [UX laws](docs/design/ux-laws.md) |
| Change a colour, size or font | `docs/design/tokens.json` |
| Change which module may depend on which | `contracts/module-graph.json` |
| Find why a CI job ran or failed | [ci.md](docs/development/ci.md), `scripts/ci/classify_changes.py` |
| Install or upgrade a server | [install.md](docs/operations/install.md), `deploy/server/` |

## MODULE GUIDES

| Folder | Guides |
| --- | --- |
| Core | [core](core/AGENTS.md), [adapters](core/src/adapters/AGENTS.md), [goals](core/src/goals/AGENTS.md), [memory](core/src/memory/AGENTS.md), [permissions](core/src/permissions/AGENTS.md), [platform](core/src/platform/AGENTS.md), [talk](core/src/talk/AGENTS.md), [tests](core/tests/AGENTS.md) |
| Agent runtime | [agent-runtime](agent-runtime/AGENTS.md), [lina](agent-runtime/lina/AGENTS.md) |
| Runtime packages | [agent](agent-runtime/packages/agent/AGENTS.md), [ai](agent-runtime/packages/ai/AGENTS.md), [catalog](agent-runtime/packages/catalog/AGENTS.md), [coding-agent](agent-runtime/packages/coding-agent/AGENTS.md), [utils](agent-runtime/packages/utils/AGENTS.md) |
| Runtime crates | [crates](agent-runtime/crates/AGENTS.md), [builtins](agent-runtime/crates/builtins/AGENTS.md), [natives](agent-runtime/crates/natives/AGENTS.md), [shell](agent-runtime/crates/shell/AGENTS.md) |
| Apps | [apps](apps/AGENTS.md), [client](apps/client/AGENTS.md), [web](apps/web/AGENTS.md), [native](apps/native/AGENTS.md) |
| Services | [services](services/AGENTS.md), [node](services/node/AGENTS.md), [browser](services/browser/AGENTS.md), [macOS helper](services/helper/macos/AGENTS.md) |
| Others | [storage](storage/AGENTS.md), [toolbox](toolbox/AGENTS.md), [scripts](scripts/AGENTS.md), [tests](tests/AGENTS.md) |

`agents/`, `cognition-engine/` and `contracts/` have a README and no guide.

## CONVENTIONS

- **Before you call it a bug,** verify the claim and its intent (`git log -p -S "<symbol>"`).
  Isolation between agent scopes and domains is often the design, an absence can be load-bearing,
  and a fix must name the line where the bug manifests.
- **Tests:** add one or two invariant tests per fix, proven red on the base. Assert observable
  behavior contracts, never change-detectors or source-reading assertions.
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
- **PRs:** bundle small related fixes, use the queue, and merge `main` into a branch only per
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
  script imports. The agent runtime may depend on `contracts` only.
- **Reading or writing another domain's tables.** `scripts/ci/check_domain_boundaries.py` fails. Its allowlist is known debt.
- **A tool or a loop in the core's own model calls.** That work runs on the agent runtime (`scripts/ci/check_core_calls.py`).
- **Changing one side of a frame.** `scripts/ci/check_frame_drift.py` compares the Rust and TypeScript definitions.
- **Editing a migration that ran.** Existing stores already have it. Add a new one.
- **Ignored Rust tests, `.only` or snapshot assertions.** `scripts/ci/check_anti_slop.py` fails on them.
- **Bringing back an old name.** `scripts/ci/check_old_names.py` lists them and the current ones.
- **A file in `cognition-engine/`, `core/src/memory/` or `core/src/world/` that is missing from `LICENSES/module-files.txt`.**
  These folders have their own licence, and `scripts/ci/check_ported_notices.py` fails. It also fails on a new part of
  `core/src/application/` until the list or the script names it.

## COMMANDS

From the repository root. The module guides have the tests for each folder.

```sh
python3 scripts/dev/verify_plan.py    # quick checks for your change; --run runs them
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
npm --prefix apps test
python3 -m pytest tests/ci -q
bash scripts/ci/check_agent_text.sh
```

## NOTES

- **There are three Cargo workspaces:** the root, `agent-runtime/` and `apps/native/`. Each has its own lock file and
  toolchain file. Root `cargo` commands do not reach the other two.
- **CI does not run every test.** No job tests `services/browser/` or runs the Rust tests of `agent-runtime/crates/`. Run
  them yourself after a change there.
- **`toolbox/skills/` ships to users.** Skills for work on this repository are in `.agents/skills/`.

## Code Review Rules

`docs/development/delivery.md`. P1 unless noted:
- The diff misses an item of the PR's `## Done when`.
- Behaviour changed outside the linked issues (formatting and renames there: P2).
- A test disabled, skipped, or weakened.
