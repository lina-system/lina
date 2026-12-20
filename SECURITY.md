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

During the alpha, fixes ship in the next alpha `v0.1.0-alpha.N`; there are no fix releases of an older one. Candidates, nightly and development builds do not receive fixes.

## Scope

### In scope

- Core (`crates/lina-core` and `services/store/`).
- Agent engine (`engine/`, built as `lina-agent-runtime`).
- Node program (`crates/lina-core/src/bin/lina-node`, built as `lina-node`).
- Web app (`app/`).
- macOS helper (`helper/macos/`).
- Release archives published on the [releases page](https://github.com/lina-system/lina/releases) (`lina-server-*.tar.gz`, `lina-agent-runtime-*.tar.gz`, `SHA256SUMS`, and their build attestations).

### Out of scope

- Third-party model gateways and providers.
- Your own machine setup, such as host configuration, network controls, and reverse proxies.

## What to expect

When you submit a report, maintainers review it and send an acknowledgement. Confirmed in-scope vulnerabilities receive a fix in the next alpha release and a published GitHub Security Advisory, as in [GHSA-vwfc-32wf-7vcc](https://github.com/lina-system/lina/security/advisories/GHSA-vwfc-32wf-7vcc).

LINA makes no response-time promises.
