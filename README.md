<p align="center">
  <img src="apps/web/public/icons/icon-512.png" alt="LINA" width="84">
</p>

<h1 align="center">LINA</h1>

<p align="center">
  <b>Lifelong Intelligent Navigator &amp; Ally</b><br>
  Your world. One connected mind.
</p>

<p align="center">
  <a href="https://github.com/lina-system/lina/actions/workflows/ci.yml"><img src="https://github.com/lina-system/lina/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Sustainable%20Use-blue.svg" alt="License: Sustainable Use 1.0"></a>
  <a href="https://github.com/lina-system/lina/issues/1"><img src="https://img.shields.io/badge/status-alpha-amber.svg" alt="Status: Alpha"></a>
</p>

<p align="center">
  <a href="docs/README.md">Documentation map</a> ·
  <a href="docs/MANIFESTO.md">Manifesto</a> ·
  <a href="docs/MANIFESTO.ko.md">선언문 (한국어)</a> ·
  <a href="docs/ARCHITECTURE.md">Architecture</a> ·
  <a href="docs/ARCHITECTURE.ko.md">아키텍처 (한국어)</a> ·
  <a href="docs/AGENT-ROLES.md">Agent roles</a> ·
  <a href="docs/AGENT-ROLES.ko.md">에이전트 역할 (한국어)</a> ·
  <a href="docs/WORKFLOWS.md">Workflows</a> ·
  <a href="docs/WORKFLOWS.ko.md">워크플로 (한국어)</a> ·
  <a href="docs/operations/install.md">Install</a> ·
  <a href="https://github.com/lina-system/lina/issues/1">Roadmap</a>
</p>

> [!WARNING]
> **Alpha: under active development.** LINA does not yet work reliably end to end for daily use. Expect breaking changes, unfinished flows, and rough edges while core milestones land on the [Roadmap (#1)](https://github.com/lina-system/lina/issues/1).

Personal agents that carry conversation, experience, and work through to verified outcomes. LINA is more than a single agent: inside it are agents with different names and voices that share one memory, turn conversations into goals, pick their own tools, and deliver proof rather than progress reports.

- **Many voices, one shared memory.** Distinct agents build their own relationship with you while sharing one history across conversations and devices, isolated where needed by database row-level security.
- **Legwork with proof.** Agents break goals into tasks, pick playbooks and work kits, dispatch workers across nodes, and call nothing done until the core verifies the evidence.
- **Approval only where it counts.** Routine steps run without nagging. Actions on the approval floor (direct billed spending, external delivery, or irreversible acts) ask first. Silence is never taken for consent.
- **Outlives any device or model.** Decisions, deliverables, and knowledge endure in the core database, Forge (Desk and Brain), and large-file store. Swap nodes or upgrade models while keeping your memory intact.

## Architecture

The [documentation map](docs/README.md) connects the product design to implementation guides and tests. The [module map](docs/development/modules.md) and [`contracts/module-graph.json`](contracts/module-graph.json) define the ten product modules and allowed dependencies. Changes to the manifesto and architecture require the owner's approval.

| Path | What lives here |
| --- | --- |
| `core/` | [Central Rust server](core/README.md) (`lina-core`): core domains (`talk`, `goals`, `memory`, `world`, `permissions`, `channels` placeholder) and internal layers (`platform/`, `adapters/`, `application/`, `cli/`) |
| `agents/` | [Shared behavior rules and worker prompts](agents/README.md) in [`prompts/base/`](agents/prompts/base/) and [`prompts/workers/`](agents/prompts/workers/) |
| `agent-runtime/` | [Agent runtime (`lina-agent-runtime`, Icarus)](agent-runtime/README.md), built on [oh-my-pi](https://github.com/can1357/oh-my-pi) |
| `cognition-engine/` | [Cognition engine (`lina-cognition`, Moirai)](cognition-engine/README.md): ontology, trust ranking, and recall packing |
| `storage/` | [Storage (`lina-storage`, Mnemosyne)](storage/README.md): PostgreSQL pool, RLS scoping, large-file blob store (`src/`), and immutable migrations (`postgres/`) |
| `apps/` | [Owner clients](apps/README.md): shared client (`client/`), web app (`web/`), Even Realities G2 glasses client (`glasses/`), and [native skeleton](apps/native/README.md) (`native/`) |
| `services/` | [Runtime services and device hosts](services/README.md): `node/` (`lina-node`), `telegram/` (`lina-telegram`), [`helper/macos/`](services/helper/macos/README.md) (`lina-helper`), and `browser/` (`lina-browser-host`) |
| `contracts/` | [Shared contracts](contracts/README.md): OpenAPI HTTP/WebSocket schemas (`openapi/`), `module-graph.json` DAG, and model effort constants (`models/`) |
| `toolbox/` | [Larnax](toolbox/README.md): workflows (`workflows/`), skills (`skills/`), and work kit manifests (`kits/`) |
| `deploy/` | Server and node install scripts, systemd unit, AppArmor profile (`server/`), and slot container image (`slot/`) |
| `docs/` | [Documentation map](docs/README.md), [Core docs](docs/core/README.md), [module map](docs/development/modules.md), [install and upgrade guide](docs/operations/install.md), and [delivery rules](docs/development/delivery.md) |
| `scripts/` | CI, release, and tooling scripts |
| `tests/` | CI script tests (`ci/`), browser task suite (`browser/`), and mock model gateway (`mock-gateway/`, `lina-mock-magpie`) |
| `.agents/` | Skills for agents developing this repository |

The tenth product module, `world-engine` (Cradle), is specified in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md#world-engine-cradle); identity access currently lives in `core/src/world/`.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/lina-system/lina/main/deploy/server/install.sh | bash
```

To change things from the app, register your own device: set `LINA_SERVE_FLAGS=--owner-login <Tailscale login> --owner-devices <device>` in `~/lina-server/env` and run `systemctl --user restart lina-server` ([docs/operations/install.md](docs/operations/install.md)).

## Repository

`main` is the default branch and the one trunk; a release is a `v*` tag on it. Every component of `lina-server` and its clients lives in this
repository: the Rust core (`core/`), storage crate and PostgreSQL migrations (`storage/`), cognition engine (`cognition-engine/`), agent runtime (`agent-runtime/`), shared prompts (`agents/`), shared contracts (`contracts/`), web, glasses, and native clients (`apps/`), runtime services and macOS helper (`services/`), deploy recipes (`deploy/`), Larnax (`toolbox/`), docs (`docs/`), and test suites (`tests/`).

## License and contributions

LINA is licensed under the Sustainable Use License 1.0 ([LICENSE](LICENSE)). You may use and modify it for your own internal business, non-commercial or personal use; you may not sell it or offer it as a service to others. The cognition engine (Moirai) and the world engine (Cradle) have their own terms ([LINA Module License 1.0](LICENSES/LINA-Module-1.0.txt)): use them as part of LINA for the same purposes; taking them out of LINA or using them apart from LINA needs a separate written grant. [LICENSES/module-files.txt](LICENSES/module-files.txt) lists what they cover. Inherited sources (`Hermes Agent`, `LCM-X`, `paperthin`, `pstack`, `oh-my-pi`), their pinned commits, licences, notice files, and the release archives that carry them are listed in [docs/licenses.md](docs/licenses.md) and [toolbox/NOTICES.md](toolbox/NOTICES.md).

See [CONTRIBUTING.md](CONTRIBUTING.md). Report a problem or an idea in this repository's Issues.
