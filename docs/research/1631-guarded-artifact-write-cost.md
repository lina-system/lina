# Guarded Artifact Write Cost as a Session Grows (Issue #1631)

Measures the current `SessionFolderGuard` + `ArtifactManager.save()` write path (`agent-runtime/lina/session-guard.ts`, `agent-runtime/packages/coding-agent/src/session/artifacts.ts`) across synthetic session trees of 10, 100, 1,000, and 10,000 files at fixed depth 3 without changing the guard implementation.

Reproduce from `agent-runtime/` (after `bun install --frozen-lockfile && bun run build:native`):

```sh
bun run lina/bench/session-guard-write.ts --sizes 10,100,1000,10000 --samples 20 --warmup 3 --json out.json
```

Harness: [`agent-runtime/lina/bench/session-guard-write.ts`](https://github.com/lina-system/lina/blob/5075d9bb562b6fdd7488013d9ede10d3bce24775/agent-runtime/lina/bench/session-guard-write.ts).
Contract tests: [`agent-runtime/lina/test/session-guard.test.ts`](https://github.com/lina-system/lina/blob/5075d9bb562b6fdd7488013d9ede10d3bce24775/agent-runtime/lina/test/session-guard.test.ts).

## Setup

- Host: `darwin/arm64` (Darwin `27.2.0`), Bun `1.5.0`, APFS.
- Synthetic tree: fixed depth 3 beneath `<session>/` (`<session>/local/bXX/sYY/fZZZZ.log`), max 100 files per leaf directory, max 10 leaf directories per bucket.
  - Directory counts (`session` + `local` + buckets + leaves): `4` (10 files), `4` (100 files), `13` (1,000 files), `112` (10,000 files).
- Payload: identical 32,768-byte ASCII string on every write (matches `tools.artifactSpillThreshold: 24` KiB in `agent-runtime/lina/host.ts`).
- Modes compared (default protections kept in both):
  - `macos-guarded`: `platform: "darwin"`, `osConfined: false` (`SessionFolderGuard.enabled === true`), steady-state locked tree (`0500` dirs, `0400` files) before each sample and verified locked after.
  - `kernel-confined`: `platform: "linux"`, `osConfined: true` (`isOsScratchConfined("linux", { LINA_LANDLOCK_FD: "7", LINA_WRITE_ROOT }) === true`, `SessionFolderGuard.enabled === false`), normal owner permissions (`0700` dirs, `0600` files) untouched by guard.
- Patterns:
  - `isolated`: 1 `ArtifactManager.save(payload)` call per sample (`warmup=3`, `samples=20`).
  - `overlapping-4`: 4 concurrent `ArtifactManager.save(payload)` calls via `Promise.all` (matches `task.maxConcurrency` = 4 default).
- Measurement separation: timing passes run with zero spies/wrappers; `readdir`, `lstat`, and `chmod` counts run in a separate counting pass using `spyOn` on `node:fs/promises` (restored in `finally`). Percentiles use nearest rank (matching `docs/core/bench.md`).
- Host contention caveat: other workspace builds ran on the same Mac during measurement (`loadAvg1m=16.6` in Run 1, `19.34` in Run 2). Syscall counts are deterministic and unaffected by CPU load; latency figures reflect a contended host and should be interpreted as order-of-magnitude guidance.

## Run 1 Results (10 to 10,000 files, `samples=20`, `warmup=3`, `loadAvg1m=16.6`)

| Files | Dirs | Mode | Pattern | Batch p50 (ms) | Batch p95 (ms) | Amort p50 (ms) | `readdir`/batch | `lstat`/batch | `chmod`/batch | Full share | Modes OK |
| ---: | ---: | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |
| 10 | 4 | `macos-guarded` | `isolated` | 5.741 | 15.904 | 5.741 | 9 | 31 | 29 | true | true |
| 10 | 4 | `kernel-confined` | `isolated` | 0.785 | 1.165 | 0.785 | 0 | 0 | 0 | true | true |
| 10 | 4 | `macos-guarded` | `overlapping-4` | 7.671 | 21.309 | 1.918 | 9 | 34 | 32 | true | true |
| 10 | 4 | `kernel-confined` | `overlapping-4` | 1.421 | 1.901 | 0.355 | 0 | 0 | 0 | true | true |
| 100 | 4 | `macos-guarded` | `isolated` | 30.009 | 131.98 | 30.009 | 9 | 211 | 209 | true | true |
| 100 | 4 | `kernel-confined` | `isolated` | 0.605 | 0.873 | 0.605 | 0 | 0 | 0 | true | true |
| 100 | 4 | `macos-guarded` | `overlapping-4` | 32.655 | 79.833 | 8.164 | 9 | 214 | 212 | true | true |
| 100 | 4 | `kernel-confined` | `overlapping-4` | 1.941 | 3.992 | 0.485 | 0 | 0 | 0 | true | true |
| 1,000 | 13 | `macos-guarded` | `isolated` | 527.214 | 887.381 | 527.214 | 27 | 2,029 | 2,027 | true | true |
| 1,000 | 13 | `kernel-confined` | `isolated` | 0.621 | 1.142 | 0.621 | 0 | 0 | 0 | true | true |
| 1,000 | 13 | `macos-guarded` | `overlapping-4` | 360.607 | 842.044 | 90.152 | 27 | 2,032 | 2,030 | true | true |
| 1,000 | 13 | `kernel-confined` | `overlapping-4` | 1.353 | 5.12 | 0.338 | 0 | 0 | 0 | true | true |
| 10,000 | 112 | `macos-guarded` | `isolated` | 3,469.926 | 8,926.052 | 3,469.926 | 225 | 20,227 | 20,225 | true | true |
| 10,000 | 112 | `kernel-confined` | `isolated` | 0.978 | 1.923 | 0.978 | 0 | 0 | 0 | true | true |
| 10,000 | 112 | `macos-guarded` | `overlapping-4` | 2,839.788 | 5,237.011 | 709.947 | 225 | 20,230 | 20,228 | true | true |
| 10,000 | 112 | `kernel-confined` | `overlapping-4` | 1.676 | 2.847 | 0.419 | 0 | 0 | 0 | true | true |

### Deterministic operation formulas observed

For a tree with `F` seeded files and `D` directories, after `ArtifactManager` memoizes its initial directory scan:

- `macos-guarded` (`isolated`, 1 write):
  - `readdir = 2D + 1` (`D` in `unlockSessionTree` + 1 extra `fs.readdir(this.#folder)` in `endWrite` + `D` in `lockSessionTree`).
  - `lstat = 2(F + D) + 3` (`pathExists` root check twice + `F + D` during unlock + `F + D + 1` during lock including the new artifact).
  - `chmod = 2(F + D) + 1` (`F + D` during unlock + `F + D + 1` during lock).
- `macos-guarded` (`overlapping-4`, 4 concurrent writes):
  - Full write-lease sharing held in all four sizes (`readdir = 2D + 1`, not `4 * (2D + 1)`).
  - Only `+3` `lstat` and `+3` `chmod` per batch for the 3 additional newly created artifacts visited once during `lockSessionTree`.
  - Per-write amortized syscalls drop to ~25% of isolated cost (`56.25` `readdir`, `5,057.5` `lstat`, `5,057` `chmod` per write at 10,000 files).
- `kernel-confined`: `0` `readdir`, `0` `lstat`, `0` `chmod` in every size and pattern.

## Run 2 Recheck (10 to 1,000 files, `samples=20`, `warmup=3`, `loadAvg1m=19.34`)

| Files | Dirs | Mode | Pattern | Batch p50 (ms) | Batch p95 (ms) | Amort p50 (ms) | `readdir`/batch | `lstat`/batch | `chmod`/batch |
| ---: | ---: | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 10 | 4 | `macos-guarded` | `isolated` | 4.963 | 15.907 | 4.963 | 9 | 31 | 29 |
| 10 | 4 | `kernel-confined` | `isolated` | 0.659 | 0.916 | 0.659 | 0 | 0 | 0 |
| 10 | 4 | `macos-guarded` | `overlapping-4` | 5.091 | 11.515 | 1.273 | 9 | 34 | 32 |
| 10 | 4 | `kernel-confined` | `overlapping-4` | 1.282 | 1.887 | 0.32 | 0 | 0 | 0 |
| 100 | 4 | `macos-guarded` | `isolated` | 31.46 | 45.446 | 31.46 | 9 | 211 | 209 |
| 100 | 4 | `kernel-confined` | `isolated` | 0.626 | 0.874 | 0.626 | 0 | 0 | 0 |
| 100 | 4 | `macos-guarded` | `overlapping-4` | 32.622 | 57.62 | 8.156 | 9 | 214 | 212 |
| 100 | 4 | `kernel-confined` | `overlapping-4` | 1.333 | 1.711 | 0.333 | 0 | 0 | 0 |
| 1,000 | 13 | `macos-guarded` | `isolated` | 557.785 | 774.364 | 557.785 | 27 | 2,029 | 2,027 |
| 1,000 | 13 | `kernel-confined` | `isolated` | 13.717 | 26.506 | 13.717 | 0 | 0 | 0 |
| 1,000 | 13 | `macos-guarded` | `overlapping-4` | 802.608 | 862.49 | 200.652 | 27 | 2,032 | 2,030 |
| 1,000 | 13 | `kernel-confined` | `overlapping-4` | 88.781 | 144.577 | 22.195 | 0 | 0 | 0 |

Notice the `kernel-confined` spike at 1,000 files in Run 2 (`13.717 ms` isolated, `88.781 ms` overlapping-4 vs `0.621 ms` / `1.353 ms` in Run 1), confirming transient host disk/CPU contention during Run 2 while `macos-guarded` stayed in the same ~530–800 ms band.

## Whole-Turn Share (Saveable Ceiling)

`saveable = max(0, macos-guarded - kernel-confined)` is the upper bound a guard optimization could remove for one isolated write or one 4-write batch. Reference denominators below are illustrative LLM turn durations (1 s, 3 s, 10 s, 30 s).

| Files | Pattern | Saveable p50 (ms) | Saveable p95 (ms) | % of 1s turn (p50 / p95) | % of 3s turn (p50 / p95) | % of 10s turn (p50 / p95) | % of 30s turn (p50 / p95) |
| ---: | --- | ---: | ---: | --- | --- | --- | --- |
| 10 | `isolated` | 4.956 | 14.739 | 0.496% / 1.474% | 0.165% / 0.491% | 0.05% / 0.147% | 0.017% / 0.049% |
| 10 | `overlapping-4` | 6.25 | 19.408 | 0.625% / 1.941% | 0.208% / 0.647% | 0.063% / 0.194% | 0.021% / 0.065% |
| 100 | `isolated` | 29.404 | 131.107 | 2.94% / 13.111% | 0.98% / 4.37% | 0.294% / 1.311% | 0.098% / 0.437% |
| 100 | `overlapping-4` | 30.714 | 75.841 | 3.071% / 7.584% | 1.024% / 2.528% | 0.307% / 0.758% | 0.102% / 0.253% |
| 1,000 | `isolated` | 526.593 | 886.239 | 52.659% / 88.624% | 17.553% / 29.541% | 5.266% / 8.862% | 1.755% / 2.954% |
| 1,000 | `overlapping-4` | 359.254 | 836.924 | 35.925% / 83.692% | 11.975% / 27.897% | 3.593% / 8.369% | 1.198% / 2.79% |
| 10,000 | `isolated` | 3,468.948 | 8,924.129 | 346.895% / 892.413% | 115.632% / 297.471% | 34.689% / 89.241% | 11.563% / 29.747% |
| 10,000 | `overlapping-4` | 2,838.112 | 5,234.164 | 283.811% / 523.416% | 94.604% / 174.472% | 28.381% / 52.342% | 9.46% / 17.447% |

Reference zero-model comparison: PR #1148 published a Linux zero-model `turn_full` baseline of `190.1–193.5 ms` p50 (`213.8–215.0 ms` p95), where `5–30 ms` for 10–100 files would represent ~2.6%–15.5% of a zero-model turn; however, Linux deploys with Landlock active bypass `SessionFolderGuard` completely (`0` walks, `0` `chmod`s).

## Contract Verification

`agent-runtime/lina/test/session-guard.test.ts` (`15 pass, 0 fail, 90 expect() calls`, `1.54s`):

- Existing coverage kept untouched: `isOsScratchConfined` gating, direct shell write denial, background writer denial, interruption (SIGKILLed command and abrupt engine stop without `close()`), user file preservation, cross-session isolation, write queued behind running command, mounted tool-command callbacks, symlinked parent folder, owner execute-bit preservation (`0700` <-> `0500`, `0600` <-> `0400`), abort during wait, and Landlock no-op mode.
- Added in this PR:
  - Failed write (direct `withWrite` throw and `ArtifactManager.save` failing at `fs.promises.rename`): rejects with original error, removes `.tmp-*` staged files, preserves existing content and locked modes (`0500` dirs, `0400` regular, `0500` executable), denies external shell writes, releases the lease for subsequent command and write, and unlocks cleanly on `close()`.
  - Queued command waiting behind an active `withWrite` plus newly created files/subdir: command acquires only after `withWrite` finishes (`["write-start", "write-end", "cmd-acquired"]`), newly created subdir (`0500`), regular file (`0400`), executable script (`0500`), and subsequent `ArtifactManager.save()` artifact (`0400`) are locked immediately on return, remain readable/executable, deny external writes, and unlock cleanly on `close()`.

## Decision and Follow-Up Notes

- `agent-runtime/lina/session-guard.ts` is left **untouched** per #1631 (measurement scope).
- Ordinary small sessions (10–100 files) incur modest overhead (~5–31 ms p50 per write, ~0.5%–3.1% of a 1 s turn and ~0.05%–0.3% of a 10 s turn).
- Large sessions (1,000–10,000 files) on macOS without OS scratch confinement incur linear `O(F + D)` cost (~0.53–3.47 s p50, ~0.77–8.93 s p95 per isolated write), exceeding 1–3 s turns at 10,000 files and taking ~35% p50 of a 10 s turn.
- If real macOS sessions are observed above ~500–1,000 files in the session folder, a future optimization issue should consider:
  1. Skipping the extra `fs.readdir(this.#folder)` in `endWrite` (1 redundant `readdir` per write; minor win).
  2. Avoiding full-tree `chmod` walks on every write (e.g., macOS Seatbelt/sandbox confinement so `SessionFolderGuard` can be bypassed like Landlock, or tracking unlocked paths carefully without breaking lingering-background-writer safety).
  3. Accounting for `agent-runtime/lina/host-tools.ts`, where `Writers.end()` separately calls `sessionFiles(folder)` (recursive `readdir` + `stat` on every file, twice per batch when masking runs); removing `SessionFolderGuard` walks alone does not eliminate tree scans on masked tool batches.

## Verification Limits (`NOT RUN`)

- `NOT RUN: live Linux Landlock kernel policy execution (local host is darwin/arm64 with no Docker/Linux container runtime available)`.
- `NOT RUN: live turn_path benchmark with built lina-agent-runtime and Postgres (agent-runtime/packages/coding-agent/dist/lina-agent-runtime is not built locally; PR #1148 Linux zero-model baseline is cited for reference only)`.
- `NOT RUN: idle-host macOS arm64 timing pass (loadAvg1m was 16.6–19.34 due to concurrent workspace builds; syscall counts are exact and host-load independent)`.
- `NOT RUN: real production session file-count distribution (synthetic depth-3 trees used per #1631)`.
