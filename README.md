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
> **The server cannot start from this checkout.** The runtime, memory, world, storage and tool library moved to [Psyche](https://github.com/thisisjun786/psyche). The core, node and Telegram bridge await the new core. See [what does not run yet](docs/development/not-running-yet.md).

## What LINA does

- **Many voices, one shared memory.** Each agent builds its own relationship with you, and all of them share one history across conversations and devices.
- **Legwork with proof.** Agents break goals into tasks, send workers to do them, and call nothing done until the core verifies the evidence.
- **Approval only where it counts.** Routine steps run without nagging. Spending, external delivery, and irreversible acts ask first. Silence is never taken for consent.
- **Outlives any device or model.** Decisions, deliverables, and knowledge stay in your own core. Swap devices or upgrade models and keep your memory.

## Install

The [install guide](docs/operations/install.md) describes releases from before the split.
For local development, the [apps](apps/README.md) have independent type and unit checks.

To change things from the app, register your own device: set `LINA_SERVE_FLAGS=--owner-login <Tailscale login> --owner-devices <device>` in `~/lina-server/env` and run `systemctl --user restart lina-server` ([docs/operations/install.md](docs/operations/install.md)).

## Architecture

The [documentation map](docs/README.md) connects the product design to implementation guides and tests. The [module map](docs/development/modules.md) and [`contracts/module-graph.json`](contracts/module-graph.json) define the ten product modules and allowed dependencies. Changes to the manifesto and architecture require the owner's approval.

<details>
<summary><b>What lives in each folder</b></summary>

| Path | What lives here |
| --- | --- |
| `core/` | [LINA server code](core/README.md) for conversations, goals, outside messengers, devices and the app API |
| `agents/` | [LINA's product definition, base texts and worker prompts](agents/README.md) |
| `apps/` | [Owner clients](apps/README.md): shared client (`client/`), web app (`web/`), Even Realities G2 glasses client (`glasses/`), and [native skeleton](apps/native/README.md) (`native/`) |
| `services/` | [Runtime services and device hosts](services/README.md): `node/` (`lina-node`), `telegram/` (`lina-telegram`), [`helper/macos/`](services/helper/macos/README.md) (`lina-helper`), and `browser/` (`lina-browser-host`) |
| `contracts/` | [Shared contracts](contracts/README.md): OpenAPI HTTP/WebSocket schemas (`openapi/`), `module-graph.json` DAG, and model effort constants (`models/`) |
| `deploy/` | Server and node install scripts, systemd unit, AppArmor profile (`server/`), and slot container image (`slot/`) |
| `docs/` | [Documentation map](docs/README.md), [LINA core docs](docs/core/), [module map](docs/development/modules.md), [install and upgrade guide](docs/operations/install.md), and [delivery rules](docs/development/delivery.md) |
| `scripts/` | CI, release, and tooling scripts |
| `tests/` | CI script tests, browser task suite and design evaluation |
| `.agents/` | Skills for agents developing this repository |

The [Psyche core guides](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/docs/core) cover the moved components.

</details>

`main` is the default branch and the one trunk; a release is a `v*` tag on it.

## License and contributions

LINA is licensed under the [Sustainable Use License 1.0](LICENSE). You may use and modify it for your own internal business, non-commercial or personal use. You may not sell it or offer it as a service to others.

Moirai (cognition) and Cradle (world) moved to Psyche. The [LINA Module License 1.1](LICENSES/LINA-Module-1.1.txt) covers their use as part of Psyche, including a product built on Psyche as a whole, or as part of LINA. Extracting them for separate use or using them apart from both requires a separate written grant. This checkout’s [module list](LICENSES/module-files.txt) has no covered files. Each version keeps its own terms and coverage list.

The [licence guide](docs/licenses.md) records inherited sources and notices. Psyche keeps the [tool library notices](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/NOTICES.md).

See [CONTRIBUTING.md](CONTRIBUTING.md). Report a problem or an idea in this repository's Issues.
