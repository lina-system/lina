# Security policy

## Reporting a vulnerability

Report security vulnerabilities privately through [GitHub private vulnerability reporting](https://github.com/lina-system/lina/security/advisories/new) on `lina-system/lina`. Do not open a public issue or pull request for a security vulnerability.

Include the following details in your report:

- The affected component and file path, if known.
- The release tag or commit SHA, plus your operating system and architecture.
- Steps to reproduce the issue, or a minimal proof of concept.
- The security impact and what boundary or control fails.

LINA does not operate a bug bounty program.

## Supported versions

Fixes ship in the next [stable release](docs/development/versioning.md#version-numbers) on `main`, starting with `0.0.1`. We do not backport fixes to older releases or issue fixes for historical alphas, candidates, daily or development builds. [Server releases are paused](docs/development/ci.md#nightly-run). Please continue to report vulnerabilities privately.

## Scope

### In scope

- Core (`core/`).
- Storage and agent runtime (`lina-agent-runtime`) shipped with LINA, now maintained in [Psyche](https://github.com/thisisjun786/psyche).
- Node program (`services/node/`, built as `lina-node`).
- Web app (`apps/web/` and `apps/client/`).
- macOS helper (`services/helper/macos/`).
- Release archives published on the [releases page](https://github.com/lina-system/lina/releases) (`lina-server-*.tar.gz`, `lina-agent-runtime-*.tar.gz`, `SHA256SUMS`, and their build attestations).

### Out of scope

- Third-party model gateways and providers.
- Your own machine setup, such as host configuration, network controls, and reverse proxies.

## What to expect

When you submit a report, maintainers review it and send an acknowledgement. Confirmed in-scope vulnerabilities receive a fix in the next stable release and a published GitHub Security Advisory, as in [GHSA-vwfc-32wf-7vcc](https://github.com/lina-system/lina/security/advisories/GHSA-vwfc-32wf-7vcc).

LINA makes no response-time promises.
