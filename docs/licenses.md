# Licences and notices of inherited sources

LINA is licensed under the Sustainable Use License 1.0 ([LICENSE](../LICENSE)). Some parts of the tree came from
another project. This page has one row for each such part (a slice): where it is, where it came from, its licence, the
notice files LINA keeps for it, and which release archive must carry them. `scripts/ci/check_ported_notices.py` reads
this page and [`LICENSES/release-notices.txt`](../LICENSES/release-notices.txt) in the Lint job and fails when they
and the tree disagree.

This page is a record of what the tree holds and what LINA does about it. It is not legal advice.

## Slices

| Slice | Paths | Source | Licence | Notice files | Source offer | Ships in | Decision |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Hermes Agent | `core/src/permissions/policy/command/` | [NousResearch/hermes-agent](https://github.com/NousResearch/hermes-agent). LINA began as a fork of it. The Rust core is written new; the command rules are ported from its Python approval-detection module, and the CI lanes follow its workflows. | MIT, Copyright (c) 2025 Nous Research | `LICENSES/Hermes-MIT.txt` | None | `lina-server` | Keep the notice for the whole repository and in the archive of the core, not only for the paths named here. |
| Engine | `agent-runtime/` | [can1357/oh-my-pi](https://github.com/can1357/oh-my-pi), forked at `e8c09171198f8efaff4aefd54c8ce892a529b742` (19.4.6), changed by LINA (`docs/core/engine.md`). | MIT, Copyright (c) 2025 Mario Zechner, Copyright (c) 2025-2026 Can Bölük, Copyright (c) 2026 Stencil Labs, Inc. Code it adapts or vendors keeps its own licence (MIT, Unlicense, Apache-2.0 and others), named in the notice files. | `agent-runtime/LICENSE`, `agent-runtime/packages/coding-agent/THIRD-PARTY-NOTICES.txt`, `agent-runtime/packages/natives/THIRD-PARTY-NOTICES.txt`, `agent-runtime/crates/shell/NOTICE`, `agent-runtime/packages/coding-agent/src/markit/NOTICE` | None | `lina-server`, `lina-agent-runtime` | Keep every licence and notice file where upstream has it. Each archive that holds `lina-agent-runtime` carries the five files named here. LINA's changes are under the Sustainable Use License 1.0. |
| Work-instruction skills | `toolbox/` | [LilMGenius/paperthin](https://github.com/LilMGenius/paperthin) (`1306ea4a`, v1.0.0) and [cursor/plugins](https://github.com/cursor/plugins/tree/main/pstack) (`eb55343a`, v0.15.50), adapted in `toolbox/skills/` and translated into conversation workflow parts in `toolbox/workflows/`. | MIT for what comes from the two sources; LINA's text is under the Sustainable Use License 1.0 | `toolbox/NOTICES.md`, `LICENSES/Paperthin-MIT.txt`, `LICENSES/pstack-MIT.txt` | None | `lina-server` | `lina-core` compiles in `toolbox/` texts, so the `lina-server` archive carries `toolbox/NOTICES.md` and both MIT licence files. The credit for `mattpocock/skills` is not carried: none of the three files it covers is in `toolbox/`. |
| Chat parts | `apps/web/src/kit/` | Adapted for the chat window (`docs/design/chat.md`): the tool steps and shimmer from [ibelick/prompt-kit](https://github.com/ibelick/prompt-kit), the tool and code block from [vercel/ai-elements](https://github.com/vercel/ai-elements), the scroll follower ported from [stackblitz-labs/use-stick-to-bottom](https://github.com/stackblitz-labs/use-stick-to-bottom), and the glass of the composer and the docked card from [shuding/liquid-glass](https://github.com/shuding/liquid-glass) (the refraction) and [rdev/liquid-glass-react](https://github.com/rdev/liquid-glass-react) (the rim and the highlight). Tailwind, Radix and icon packages are replaced by the app's own CSS and markup. | MIT, Copyright (c) 2025 Julien Thibeaut (prompt-kit); Apache-2.0, Copyright 2023 Vercel, Inc. (AI Elements); MIT, Copyright (c) 2024 StackBlitz (use-stick-to-bottom); MIT, Copyright (c) 2025 Shu Ding (liquid-glass); MIT, Copyright 2025 Max Rovensky (liquid-glass-react) | `LICENSES/prompt-kit-MIT.txt`, `LICENSES/ai-elements-NOTICE.txt`, `LICENSES/use-stick-to-bottom-MIT.txt`, `LICENSES/liquid-glass-shuding-MIT.txt`, `LICENSES/liquid-glass-react-MIT.txt` | None | `lina-server` | Each file in the folder names its source at the top. The `lina-server` archive carries the five notice files and `LICENSES/Apache-2.0.txt`. |
| Pretendard Variable | `apps/web/public/fonts/pretendard/` | [orioncactus/pretendard](https://github.com/orioncactus/pretendard) 1.3.9, variable WOFF2 subsets and their stylesheet | OFL-1.1, Copyright (c) 2021 Kil Hyung-jin, with Reserved Font Name Pretendard | `LICENSES/Pretendard-OFL-1.1.txt` | None | `lina-server` | Serve the subsets locally and ship the licence with the web app. |
| Screen driver | `services/helper/macos/app/cua-driver.pin` | [trycua/cua](https://github.com/trycua/cua) `cua-driver` 0.84.1, tag `cua-driver-rs-v0.84.1` (`7146d0d8`). The tree holds only the pin; the helper's build downloads the release binary, checks its SHA-256 and does not change it. | MIT, Copyright (c) 2025 Cua AI, Inc. The binary also links code and embeds a font under other licences (MIT, OFL-1.1, MPL-2.0 and others), named in the release's `THIRD_PARTY_NOTICES.md`. | `LICENSES/cua-driver-MIT.txt` | None | repository only | `tools/bundle_cua.py` copies the release's own `LICENSE` and `THIRD_PARTY_NOTICES.md` into `LINA Helper.app`, so a new pin brings its own notices. The same repository holds `wayland-helper`, a GNOME Shell extension under the same MIT licence. LINA does not ship it; a Linux node that installs it must carry both files too. |

How to read the columns:

- **Paths** are the files of the slice. A path that ends in `/` is a folder and everything below it.
- **Notice files** are the files that hold the licence text or the credit. Each must exist.
- **Source offer** says whether the source's licence makes LINA offer source code to those who get a binary. No
  slice does, and LINA's own licence asks for no source offer either; the public repository holds the source.
- **Ships in** names the release archives that hold code of the slice: `lina-server`, `lina-agent-runtime`, or
  `repository only`.

## LINA's own licence files

| Path | What it is |
| --- | --- |
| `LICENSE` | The Sustainable Use License 1.0 text with the licensor named, for the whole repository. |
| `apps/LICENSE` | The same text, kept with the app. |
| `LICENSES/` | The licence texts the slices above name, and the release list. |
| `README.md` | Names the inherited sources for a reader of the repository. |
| `docs/licenses.md` | This page. |
| `scripts/ci/check_ported_notices.py`, `tests/ci/test_release_notices.py` | The check and its tests, which spell the words they look for. |

## What a release archive carries

[`LICENSES/release-notices.txt`](../LICENSES/release-notices.txt) is the one list a release job reads. Each line is
a path in this repository and the archives that must hold a copy of that file. An archive keeps the file under the
same path, below a folder for licences, so that two files named `LICENSE` do not collide.

| Archive | Holds | Files |
| --- | --- | --- |
| `lina-server` | For each Linux target: `lina-core`, `lina-node`, `lina-telegram`, the `lina-agent-runtime` built for it and the web app's build (`app/`). | `LICENSE`, `LICENSES/Hermes-MIT.txt`, the five files of the engine row, `toolbox/NOTICES.md`, `LICENSES/Apache-2.0.txt`, the five files of the chat parts row, `LICENSES/Pretendard-OFL-1.1.txt`, and the two notice files the build makes (below) |
| `lina-agent-runtime` | For macOS arm64: `lina-agent-runtime` alone. | `LICENSE`, the five files of the engine row |

There is no archive of the native app under `apps/native/`.

## What this page does not cover

The packages a build resolves from a lockfile are dependencies, not slices of this tree. Most of their licences ask
for their notice in a binary too, and no file in the tree can hold those notices, because the lockfile decides them.
The release job makes that file at build time. What each build links, as the lockfiles stand:

- **`lina-agent-runtime`.** The engine names its own in the two `THIRD-PARTY-NOTICES.txt` files of the engine row.
- **`lina-core` and the binaries beside it.** The crates of `Cargo.lock`. `crates/` has no notice file for them and
  `deny.toml` does not check licences.
- **The web app.** The seven packages `apps/package.json` depends on and what they pull in, about 150 packages in
  `apps/package-lock.json`: most are MIT, ISC or BSD-3-Clause. Some are Apache-2.0 (`pdfjs-dist`, `docx-preview`,
  `xlsx`, `echarts`, `chevrotain`), which is why the `lina-server` archive carries `LICENSES/Apache-2.0.txt`. Three give a
  choice, and LINA takes the first named here: `dompurify` (Apache-2.0 or MPL-2.0), `jszip` (MIT or
  GPL-3.0-or-later), `elkjs` (GPL-3.0-or-later or EPL-2.0). `khroma` states no licence in the lockfile; its
  repository must be read before a release names it.

No file in this tree names Honcho or LCM-X as its source. The Honcho server and the earlier Python tree stayed in
the earlier repository.

## Adding a slice

When code, text or data comes in from another project:

1. Keep its licence and notice files, or state the origin, the licence and the copyright in the file.
2. Add a row to **Slices**.
3. If an archive holds it, add its notice files to `LICENSES/release-notices.txt`.

The check fails on a licence, notice or source-record file outside every row, on a file outside every row that says it
was vendored, adapted or ported from somewhere or carries an SPDX line other than `LicenseRef-Sustainable-Use-1.0`, on
a row with an empty cell or a path that does not exist, on a file in `LICENSES/` that no row names, and on a notice
file of a shipped slice that the release list leaves out.
