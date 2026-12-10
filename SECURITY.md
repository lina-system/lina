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

Only the latest `v0.0.1-alpha.N` release receives security fixes. Older alpha releases and development builds do not receive fixes.

## Scope

### In scope

- Core (`crates/lina-core`, `crates/lina-cli`, `crates/lina-store-reader`, and `services/store/`).
- Agent engine (`engine/`, built as `lina-engine`).
- Runner (`crates/lina-core/src/bin/lina-runner`, built as `lina-runner`).
- Web app (`app/`).
- macOS helper (`helper/macos/`).
- Release archives published on the [releases page](https://github.com/lina-system/lina/releases) (`lina-core-*.tar.gz`, `lina-engine-*.tar.gz`, `lina-app-*.tar.gz`, `SHA256SUMS`, and their build attestations).

### Out of scope

- Third-party model gateways and providers.
- Your own machine setup, such as host configuration, network controls, and reverse proxies.

## What to expect

When you submit a report, maintainers review it and send an acknowledgement. Confirmed in-scope vulnerabilities receive a fix in the next alpha release and a published GitHub Security Advisory, as in [GHSA-vwfc-32wf-7vcc](https://github.com/lina-system/lina/security/advisories/GHSA-vwfc-32wf-7vcc).

LINA makes no response-time promises.
