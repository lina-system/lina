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

The [documentation map](docs/README.md) connects the product design to implementation guides and tests. Changes to the manifesto and architecture require the owner's approval.

| Path | What lives here |
| --- | --- |
| `crates/` | Two crates: `lina-core` builds three binaries (the core, `lina-node`, `lina-telegram`); `lina-mock-magpie` is the mock gateway |
| `agent-runtime/` | Agent execution engine (`lina-agent-runtime`), built on [oh-my-pi](https://github.com/can1357/oh-my-pi) |
| `apps/` | Web app and glasses client |
| `services/helper/macos/` | macOS helper (`lina-helper`) and screen/accessibility driver |
| `deploy/` | Server and node install scripts, systemd unit, AppArmor profile, and slot container image |
| `services/` | `server/`: the install command and the `lina-server` service unit; `store/`: PostgreSQL + `pgvector` schema migrations and row-level security |
| `agents/` | [Shared behavior rules and worker prompts](agents/README.md) in [`prompts/base/`](agents/prompts/base/) and [`prompts/workers/`](agents/prompts/workers/) |
| `library/` | [Built-in library](library/README.md) with playbooks, kit skills, and code in [`skills/`](library/skills/), and kit manifests and sample configs in [`kits/`](library/kits/) |
| `docs/` | [Documentation map](docs/README.md), [Core docs](docs/core/README.md), [install and upgrade guide](docs/operations/install.md), OpenAPI schemas (`contracts/openapi/`), and [delivery rules](docs/development/delivery.md) |
| `scripts/` | CI and tooling scripts |
| `tests/` | CI script tests |
| `.agents/` | Skills for agents developing this repository |

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/lina-system/lina/main/deploy/server/install.sh | bash
```

To change things from the app, register your own device: set `LINA_SERVE_FLAGS=--owner-login <Tailscale login> --owner-devices <device>` in `~/lina-server/env` and run `systemctl --user restart lina-server` ([docs/operations/install.md](docs/operations/install.md)).

## Repository

`main` is the default branch and the one trunk; a release is a `v*` tag on it. Every component of `lina-server` and its clients lives in this
repository: the Rust core (`core/`), the agent engine (`agent-runtime/`), database migrations (`storage/postgres/`), the install command (`deploy/server/`), the web
and glasses client (`apps/`), macOS helper (`services/helper/macos/`), the built-in library (`library/`), and docs (`docs/`).

## License and contributions

LINA is licensed under the Sustainable Use License 1.0 ([LICENSE](LICENSE)). You may use and modify it for your own internal business, non-commercial or personal use; you may not sell it or offer it as a service to others. Inherited sources (`Hermes Agent`, `paperthin`, `pstack`, `oh-my-pi`), their pinned commits, licences, notice files, and the release archives that carry them are listed in [docs/licenses.md](docs/licenses.md) and [library/NOTICES.md](library/NOTICES.md).

See [CONTRIBUTING.md](CONTRIBUTING.md). Report a problem or an idea in this repository's Issues.
