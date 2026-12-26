<p align="center"><img src="docs/assets/lina-og.jpg" alt="LINA: Lina smiling at a cafe table with a cup of coffee" width="100%"></p>

<p align="center">
  <b>Lifelong Intelligent Navigator &amp; Ally</b><br>
  Your world. One connected mind.
</p>

<p align="center">
  <a href="https://github.com/lina-system/lina/actions/workflows/ci.yml"><img src="https://github.com/lina-system/lina/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Sustainable%20Use-456FFF.svg" alt="License: Sustainable Use 1.0"></a>
  <a href="https://github.com/lina-system/lina/issues/1"><img src="https://img.shields.io/badge/status-alpha-orange.svg" alt="Status: Alpha"></a>
</p>

<p align="center">
  <a href="docs/operations/install.md">Install</a> ·
  <a href="docs/README.md">Documentation</a> ·
  <a href="docs/MANIFESTO.md">Manifesto</a> (<a href="docs/MANIFESTO.ko.md">한국어</a>) ·
  <a href="https://github.com/lina-system/lina/issues/1">Roadmap</a>
</p>

Personal agents that carry conversation, experience, and work through to verified outcomes. LINA is more than a single agent: inside it are agents with different names and voices that share one memory, pick their own tools, and see the work through.

> [!WARNING]
> **Alpha: under active development.** LINA does not yet work reliably end to end for daily use. Expect breaking changes and unfinished flows while core milestones land on the [Roadmap](https://github.com/lina-system/lina/issues/1).

## What LINA does

- **Many voices, one shared memory.** Each agent builds its own relationship with you, and all of them share one history across conversations and devices.
- **Legwork with proof.** Agents break goals into tasks, send workers to do them, and call nothing done until the core verifies the evidence.
- **Approval only where it counts.** Routine steps run without nagging. Spending, external delivery, and irreversible acts ask first. Silence is never taken for consent.
- **Outlives any device or model.** Decisions, deliverables, and knowledge stay in your own core. Swap devices or upgrade models and keep your memory.

## Core

<img src="docs/assets/psyche/core.svg" alt="Core mark" width="96" align="left" hspace="16">

**Psyche proposes. Core commits.**

We are making the core a part you can swap. Psyche will come with a small Psyche Core, and a product will be able to use it or build its own, as LINA will with LINA Core. Today there is only the one server in [`core/`](core/README.md). A core keeps identity, permissions and records. It hands the engines only what is allowed, and records only what it has checked. When an engine stops, all of this is still there.

<br clear="left">

## Psyche System

<p align="center"><a href="docs/psyche-system.md"><img src="docs/assets/psyche/psyche-system.svg" alt="Psyche System and its six engines: Icarus, Pieria, Moirai, Cradle, Mnemosyne and Larnax" width="100%"></a></p>

**Everything an agent needs to run. How it works is up to you.**

Psyche is a base for building products with agents of any kind. It holds what each of them would need to run an agent on one computer: a runtime, memory, a world, storage, methods and a core to start from. We are building it so that a product can plug in its own way of working without changing Psyche.

LINA is one product built on it. LINA decides who its nine agents are and what they may do. Conversations, goals and workers are LINA's way of working, and LINA is what brings several devices together.

Icarus runs the agent engines Pieria, Moirai and Cradle. Mnemosyne and Larnax are the foundation engines beneath them.

| Engine | What it does |
| --- | --- |
| **Icarus** | Runs agents, model calls and tools |
| **Pieria** | Shapes how an agent speaks and behaves |
| **Moirai** | Remembers and understands |
| **Cradle** | Moves the world the agents live in |
| **Mnemosyne** | Keeps and recovers what the core commits |
| **Larnax** | Finds, assembles and pins the right method for a job |

The structure is decided and partly built. Psyche is being finished in [a repository of its own](https://github.com/thisisjun786/psyche) and does not run without LINA yet. [Meet the engines](docs/psyche-system.md) and see what exists today.

## Install

On one Linux machine (x86_64 or arm64) with Docker and a Magpie model gateway:

```sh
curl -fsSL https://raw.githubusercontent.com/lina-system/lina/main/deploy/server/install.sh | bash
```

The [install guide](docs/operations/install.md) lists everything you need and what the command does.

To change things from the app, register your own device: set `LINA_SERVE_FLAGS=--owner-login <Tailscale login> --owner-devices <device>` in `~/lina-server/env` and run `systemctl --user restart lina-server` ([docs/operations/install.md](docs/operations/install.md)).

## Architecture

The [documentation map](docs/README.md) connects the product design to implementation guides and tests. The [module map](docs/development/modules.md) and [`contracts/module-graph.json`](contracts/module-graph.json) define the ten product modules and allowed dependencies. Changes to the manifesto and architecture require the owner's approval.

<details>
<summary><b>What lives in each folder</b></summary>

| Path | What lives here |
| --- | --- |
| `core/` | [Central Rust server](core/README.md) (`lina-core`): core domains (`talk`, `goals`, `memory`, `world`, `permissions`, `channels`) and internal layers (`platform/`, `adapters/`, `application/`, `cli/`) |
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

</details>

`main` is the default branch and the one trunk; a release is a `v*` tag on it.

## License and contributions

LINA is licensed under the Sustainable Use License 1.0 ([LICENSE](LICENSE)). You may use and modify it for your own internal business, non-commercial or personal use; you may not sell it or offer it as a service to others. The cognition engine (Moirai) and the world engine (Cradle) have their own terms ([LINA Module License 1.0](LICENSES/LINA-Module-1.0.txt)): use them as part of LINA for the same purposes; taking them out of LINA or using them apart from LINA needs a separate written grant. [LICENSES/module-files.txt](LICENSES/module-files.txt) lists what they cover. Inherited sources (`Hermes Agent`, `LCM-X`, `paperthin`, `pstack`, `oh-my-pi`), their pinned commits, licences, notice files, and the release archives that carry them are listed in [docs/licenses.md](docs/licenses.md) and [toolbox/NOTICES.md](toolbox/NOTICES.md).

See [CONTRIBUTING.md](CONTRIBUTING.md). Report a problem or an idea in this repository's Issues.

<p align="center"><a href="docs/psyche-system.md"><img src="docs/assets/psyche/powered-by.svg" alt="Powered by Psyche System" width="360"></a></p>
