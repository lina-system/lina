---
name: python-tree
description: "Change the Python tree: its two invariants, contribution rubric and facade layout."
version: 1.0.0
author: Hermes Agent, LINA
license: MIT
platforms: [linux, macos, windows]
metadata:
  hermes:
    tags: [python, contributing, architecture]
    category: software-development
---

# Python Tree Skill

The judgement calls for a change to the Python tree, the agent core LINA forked from Hermes.
Each folder's `AGENTS.md` applies on top of this.

## When to Use

Before changing a Python file. A root-level file goes with a folder: `run_agent.py` with
`agent/`, `cli.py` with `hermes_cli/`, `toolsets.py` and `model_tools.py` with `tools/`,
`pyproject.toml` with `pm/`, kanban with `cron/`. A new platform adapter follows
`gateway/platforms/ADDING_A_PLATFORM.md`.

## Two invariants

They shape almost every design decision and are the lens for reviewing any change:

- **Per-conversation prompt caching is sacred.** Mutating past context, swapping toolsets,
  reloading memories or rebuilding the system prompt mid-conversation breaks the cached prefix and
  multiplies the user's cost; the ONE exception is context compression.
- **The core is a narrow waist; capability lives at the edges.** Every model tool is sent on
  every API call, so the bar for a new *core* tool is high. New capability should arrive as a
  CLI command + skill, a service-gated tool, or a plugin, not as core surface.

## Contribution rubric

**Wanted:** real bug fixes (repro on `dev`, the exact line, the whole class incl. sibling paths);
reach at the edges (adapters, providers, models, UI features) wired into the existing setup UX;
god-file to module refactors; extending before duplicating (3+ PRs in one category: an ABC +
orchestrator); E2E with real imports against a temp `HERMES_HOME` for resolution, config, security
and I/O changes; salvage by cherry-pick so authorship survives.

**Rejected even when well-built:** hooks with no concrete consumer; a new core tool when
terminal + file or a skill already does the job; `offset`/`limit` pagination on instructional tools.

**Footprint ladder** (take the highest rung that solves it): extend existing code, then CLI
command + skill, then service-gated tool (`check_fn` answers reachability/opt-in, never
per-session surface), then plugin, then MCP server in the catalog, then new core tool (fundamental,
broadly useful, unreachable otherwise).

## Facade + siblings

Every former god file is a **facade** (public entry points + the names other packages import) plus
**siblings** `<stem>_<topic>.py`, each owning one topic.

- **Siblings late-import the facade** inside functions; never a module-level cycle.
- **Patch where production reads:** a sibling doing `from <facade> import name` inside the function
  makes the facade the seam; a patch on the defining module passes silently.
- **Behaviour goes in a sibling, never a facade.**
- **No re-export shims for internal moves;** internal paths are not API. Moving a symbol means
  fixing its docs in the same PR (grep `skills/`, every `AGENTS.md`).
