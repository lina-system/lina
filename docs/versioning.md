# Versioning

LINA starts its version at `0.0.1`. The core and its
binaries and the app carry one version. The engine (`engine/`) is maintained directly as part of LINA
([docs/core/engine.md](core/engine.md)); a release archive names it by the release version.

## Alpha versions

The base `0.0.1` stays for the whole alpha. The pre-release part counts milestones:

- `0.0.1-alpha.N`: milestone N, titled `MN <name> (alpha.N)`, is closed. `0.0.1-alpha.1` closes M0 and M1 (both
  titled `(alpha.1)`), `0.0.1-alpha.2` closes M2, and so on through `0.0.1-alpha.8` (M8 Glasses),
  `0.0.1-alpha.9` (M9 Records), `0.0.1-alpha.10` (M10 Desktop app) and `0.0.1-alpha.11` (M11 Mobile app).
- `0.0.1-alpha.N.K`: the K-th release after `0.0.1-alpha.N`, before milestone N+1 closes (K = 1, 2, 3, ...).

Semantic Versioning orders them `0.0.1-alpha.1` < `0.0.1-alpha.1.1` < `0.0.1-alpha.1.2` < `0.0.1-alpha.2`, because
numeric identifiers compare as numbers and a longer list of equal identifiers sorts later. Two forms are not used:

- A word after a hyphen (`0.0.1-alpha.1-hotfix.1`): `1-hotfix` compares as text and sorts above `alpha.2`.
- Build metadata as the counter (`0.0.1-alpha.1+1`): Semantic Versioning ignores build metadata when it orders.

The Release workflow fails a tag `v0.0.1-alpha.N` while the milestone whose title starts with `MN ` is missing or has
open issues (`scripts/release/milestone_closed.py`).

The owner decides when the alpha ends and what version follows it.

## Builds that are not releases

A build from a release tag's own commit reports the release version. Any other build reports the last release tag
with build metadata: `0.0.1-alpha.N.K+dev.<commits since the tag>.<commit>`, as `git describe` counts them, so it never
claims a release number and never sorts above the next release. A checkout with no release tag reports
`<version>+dev.<commit>`, and a build without Git `<version>+dev`. `-dev` as a pre-release word is not used: `2-dev`
compares as text and sorts above `2`.

## Where the version lives

| Place | What it holds |
| --- | --- |
| `Cargo.toml` `[workspace.package] version` | The release version; every crate takes it with `version.workspace = true` |
| `app/package.json` `version` (and `app/package-lock.json`) | The same release version; the app build fails when the two differ |
| Git tag | `v` + the release version, on the commit that release is built from |
| `CHANGELOG.md` heading | `## [<version>] - <date>` |

What reports it, with the rule above for builds that are not releases:

- `lina-core --version`, `lina-node --version` and `lina-telegram --version` (`crates/lina-core/build.rs`).
- `GET /api/lina/status/checks`, field `core_version` (`docs/api/board-client.yaml`).
- The app's settings screen, group 버전: the app's own version and the core's (`app/scripts/version.ts`).

## Making a release

1. On `dev`, in one pull request: set the version in `Cargo.toml` (and `Cargo.lock`) and in `app/package.json` (and
   `app/package-lock.json`), add the heading `## [<version>] - <date>` under `## [Unreleased]` in `CHANGELOG.md`, then fold the
   fragments of `changelog.d/` into it with `scripts/release/fold_changelog.py <version>`.
2. After that pull request is merged with the required checks green, run the pre-release upgrade-safety audit
   ([.agents/skills/release-upgrade-safety/SKILL.md](../.agents/skills/release-upgrade-safety/SKILL.md)) on that `dev` commit
   and fast-forward `main` to it.
3. Tag the commit `v<version>` and push the tag. The release workflow builds the archives from the tag and makes the
   release page. Tags are never moved or deleted.

`0.0.1-alpha.N` gets a full release page with notes. `0.0.1-alpha.N.K` gets its tag, a changelog section and a short
release page. Every release needs the owner's approval.
