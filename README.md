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

## Psyche System

**Psyche proposes. Core commits.**

LINA is a product built on [Psyche](https://github.com/thisisjun786/psyche), a shared base for running agents. Psyche's engines think and act. LINA's core decides who the agents are and what they may use, checks what comes back and makes it a record. When an engine stops, identity, permissions and records are still there.

| Module | What it does |
| --- | --- |
| **`PIERIA · KERNEL`** | |
| **Core Slot** | The place LINA's core fills, and the floor every core stands on |
| **Icarus** | Runs one session: the loop, model calls and tools |
| **Daedalus** | Runs work of several steps and holds their state and evidence |
| **`MOIRAI · AGENT ENGINES`** | |
| **Clotho** | Hosts the spaces where agents live and work together |
| **Lachesis** | Decides how an agent judges, feels and speaks |
| **Atropos** | Remembers facts and experience, where they came from, and who is who |
| **`GAIA · FOUNDATION ENGINES`** | |
| **Mnemosyne** | Keeps originals, Git repositories and large files, and restores them together |
| **Themis** (was Larnax) | Holds skills, work kits and scenarios |
| **Rhea** (was RIYA) | Carries each model call to the model and account the core chose |
| **Theia** | Sees and operates screens, and takes in what a device captures |
| **Phoebe** | Joins computers and places work on them |
| **Tethys** | Carries messages in and out |

That is one kernel, two engines and twelve modules. Parts of Psyche's code still use earlier names, and [not every module is built](https://github.com/thisisjun786/psyche#what-exists-today).

Conversations, goals and apps belong to LINA. Joining several servers and running workers on them [is moving to Psyche](docs/decisions/0001-lina-is-a-product-on-psyche.md). The new core that will connect them to Psyche is being built in `crates/` and cannot serve requests yet.

Psyche's README introduces the engines and says [what exists today](https://github.com/thisisjun786/psyche#what-exists-today). Two decisions explain the design: [what each module owns](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0013-twelve-modules-three-axes-four-layers.md) (Psyche 0013) and [where LINA begins](docs/decisions/0001-lina-is-a-product-on-psyche.md) (LINA 0001).

LINA is [open by default](docs/decisions/0004-personal-and-team-authority.md#the-constitution). Originals are kept as long as possible, "forget this" deletes with plain tools, and nobody adds a restriction that the owner did not ask for.

## Install

The [install guide](docs/operations/install.md) describes releases from before the split.
For local development, the [apps](apps/README.md) have independent type and unit checks.

To change things from the app, register your own device: set `LINA_SERVE_FLAGS=--owner-login <Tailscale login> --owner-devices <device>` in `~/lina-server/env` and run `systemctl --user restart lina-server` ([docs/operations/install.md](docs/operations/install.md)).

## Architecture

The [documentation map](docs/README.md) connects the product design to implementation guides and tests. The [module map](docs/development/modules.md) and [`contracts/module-graph.json`](contracts/module-graph.json) define the ten product modules and allowed dependencies. Changes to the manifesto require the owner's approval.

<details>
<summary><b>What lives in each folder</b></summary>

| Path | What lives here |
| --- | --- |
| `crates/` | [Replacement Rust workspace](crates/Cargo.toml) for the new core. Its programs are in `apps/lina-*` and [cannot serve requests yet](docs/development/not-running-yet.md) |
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

The cognition and world engines, which the licence texts call Moirai and Cradle, moved to Psyche, which is under [AGPL-3.0-only or a commercial licence](https://github.com/thisisjun786/psyche#licence). Versions published under the [LINA Module License 1.1](LICENSES/LINA-Module-1.1.txt) keep it. This checkout’s [module list](LICENSES/module-files.txt) has no covered files.

The [licence guide](docs/licenses.md) records inherited sources and notices. Psyche keeps the [tool library notices](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/NOTICES.md).

See [CONTRIBUTING.md](CONTRIBUTING.md). Report a problem or an idea in this repository's Issues.

<p align="center"><a href="https://github.com/thisisjun786/psyche"><img src="docs/assets/psyche/powered-by.svg" alt="Powered by Psyche System" width="360"></a></p>
