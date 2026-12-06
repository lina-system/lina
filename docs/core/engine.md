# The engine

`engine/` is LINA's agent engine: the [oh-my-pi](https://github.com/can1357/oh-my-pi) agent loop in TypeScript, with
its Rust tool crates behind a native add-on. LINA changes it in the tree where it needs to. It is not an installed
program at a pinned version.

## Where it comes from

`engine/` holds oh-my-pi's `main` branch at commit `e8c09171198f8efaff4aefd54c8ce892a529b742` (version 19.4.6),
brought in with `git subtree add --squash --prefix engine`. `engine/UPSTREAM` records the commit of the last upstream
merge. The import is one squash commit rather than upstream's history: that history would have grown the repository
from about 46 MB to about 855 MB and listed upstream's authors as contributors to this repository. Upstream's history
stays in its own repository, and the squash commit names the upstream commit it holds.

oh-my-pi is under the MIT License. `engine/LICENSE` and the licence and notice files of its crates and packages stay
where upstream keeps them, and the repository's `README.md` names the engine and its licence.

`engine/` keeps its own package workspace (`engine/package.json`, bun) and its own Cargo workspace
(`engine/Cargo.toml`). The core's Cargo workspace (`Cargo.toml`, `crates/*`) does not include it.

LINA's own code in the engine lives in one folder, `engine/lina/`. A change elsewhere under `engine/` needs a reason in
its commit message, so upstream merges stay small (`engine/AGENTS.md`).

## Build

From `engine/`, after `bun install`:

| Build | Command | What it does |
|---|---|---|
| Development | `bun lina/build.ts` | the native add-on for this machine with the incremental cargo profile `local`, then `packages/coding-agent/dist/lina-engine` |
| Release | `bun lina/build.ts --release` | the same with the cargo profile `release` (fat LTO), the one that ships |

The add-on is built by cargo for the machine's own target, without Bazel (`engine/scripts/bazel-natives.ts`). Bazel is
upstream's path for its eight cross-built release targets; LINA builds two, macOS arm64 and Linux x64, each on its own
machine. The build needs bun 1.4.4 or later, rustup (the toolchain comes from `engine/rust-toolchain.toml`) and cmake.

## CI lane

`.github/workflows/engine.yml` ("Engine") runs on a pull request or a push to `dev` that changes a path under `engine/`
or the workflow itself, and by hand. `scripts/ci/classify_changes.py` keeps `engine/` out of every lane of `ci.yml`, so
a change only under `engine/` starts no other lane, and a change outside it does not start this one. Its jobs run on
GitHub's runners: the project's own runners have no bun and no build tools for the add-on.

- **Engine add-on and binary** (Linux x64 on `ubuntu-24.04`, macOS arm64 on `macos-15`): builds the native add-on,
  then `lina-engine`, and starts it once. An add-on built from the same Rust sources, lockfile, toolchain and build
  scripts is restored from the cache instead of being built again.
- **Engine checks**: the provider sign-in check (below) and the type-check, `bun run check:ts`.
- **Engine tests**: `bun test lina/test` and the engine's own suites, `bun run ci:test:ts`, on Linux x64 with the add-on
  from the first job.

## Models come only through the gateway

The engine reaches models only through the model gateway the install attaches to: keys come from the environment or the models config LINA passes in, never from a prompt. It offers no model-provider sign-in path: no subscription login, no OAuth or device-code flow to a model provider, no login that imitates another program, and it stores no provider token.

The cut is made at the seams, so upstream merges stay small. The files that only served a sign-in are deleted. In files upstream keeps changing, only the point where a sign-in is offered or a token is written is cut: the provider registry builds no login or token refresh, the CLI, slash commands and RPC have no `login` or `logout`, `auth import` rejects credentials, the credential store refuses a provider OAuth token (MCP OAuth tokens still store), the subscription-only providers are not registered, and the Anthropic request path never takes the branch that imitates Claude Code. Code behind those seams stays in the tree, unreachable.

Two tests hold this in the engine lane:

- `engine/lina/checks/provider-login.ts` fails when a deleted sign-in file or its wiring comes back, for example from an upstream merge. `engine/lina/test/provider-login.test.ts` shows it failing on an invented login module, and passing on the tree.
- `engine/lina/test/no-provider-login.test.ts` drives the real engine: no provider is listed for sign-in, even after an extension registers a login; `login` reaches nothing from the CLI or RPC; `auth import` stores nothing; the store refuses a provider OAuth token; a request with an OAuth-shaped key carries none of the headers that imitate Claude Code.

## A headless start sends nothing out

A headless start sends no request to the outside before the first model call. The model catalogue fetch, the reads of
the providers' public model lists, the package registry read, the connection prewarm, the marketplace check, the update
check and the quality-report tool are off in code, not by a setting. `engine/lina/test/startup-requests.test.ts` starts
the engine with every outbound address pointed at a local recorder and fails if one request arrives.

## Upstream merges

`scripts/engine-upstream-pr.sh` merges upstream's `main` into `engine/` with `git subtree pull --squash` and opens one
pull request into `dev` on a new branch `engine/upstream-<sha>`, labelled `no-issue`. It never pushes `dev` or `main`.
Upstream changes to a file LINA deleted stay dropped, and a file the merge brings that the sign-in check flags is
removed (or put back to LINA's version). The pull request body lists every dropped path, every conflict (committed
with its markers, so the lane fails until it is resolved) and the result of the engine tests it ran. It exits without a pull request when upstream has not moved. It is a command run by hand;
whether it also runs on a schedule is decided separately.

```
scripts/engine-upstream-pr.sh            # merge, run the engine tests, push the branch, open the pull request
scripts/engine-upstream-pr.sh --no-test  # leave the tests to the engine lane
scripts/engine-upstream-pr.sh --no-push  # try the merge in a temporary worktree and print the body
```
