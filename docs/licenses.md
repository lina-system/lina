# Licences and notices of inherited sources

LINA is licensed under AGPL-3.0-only ([LICENSE](../LICENSE)). Some parts of the tree came from another project. This
page has one row for each such part (a slice): where it is, where it came from, its licence, the notice files LINA
keeps for it, and which release archive must carry them. `scripts/ci/check_ported_notices.py` reads this page and
[`LICENSES/release-notices.txt`](../LICENSES/release-notices.txt) in the Lint job and fails when they and the tree
disagree.

This page is a record of what the tree holds and what LINA does about it. It is not legal advice.

## Slices

| Slice | Paths | Source | Licence | Notice files | Source offer | Ships in | Decision |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Hermes Agent | `crates/lina-core/src/policy/command/`, `.agents/skills/python-tree/` | [NousResearch/hermes-agent](https://github.com/NousResearch/hermes-agent). LINA began as a fork of it. The Rust core is written new; the command rules are ported from its `tools/approval_detection.py`, and the CI lanes follow its workflows. | MIT, Copyright (c) 2025 Nous Research | `LICENSES/Hermes-MIT.txt` | None | `lina-core` | Keep the notice for the whole repository and in the archive of the core, not only for the paths named here. |
| Engine | `engine/` | [can1357/oh-my-pi](https://github.com/can1357/oh-my-pi), the commit in `engine/UPSTREAM`, changed by LINA (`docs/core/engine.md`). | MIT, Copyright (c) 2025 Mario Zechner, Copyright (c) 2025-2026 Can Bölük, Copyright (c) 2026 Stencil Labs, Inc. Code it adapts or vendors keeps its own licence (MIT, Unlicense, Apache-2.0 and others), named in the notice files. | `engine/LICENSE`, `engine/packages/coding-agent/THIRD-PARTY-NOTICES.txt`, `engine/packages/natives/THIRD-PARTY-NOTICES.txt`, `engine/crates/shell/NOTICE`, `engine/packages/coding-agent/src/markit/NOTICE`, `engine/crates/natives/src/hpatch/LICENSE.HDiffPatch` | None | `lina-core`, `lina-engine` | Keep every licence and notice file where upstream has it. Each archive that holds `lina-engine` carries the six files named here. LINA's changes are AGPL-3.0-only. |
| paperthin copy | `paperthin/` | [LilMGenius/paperthin](https://github.com/LilMGenius/paperthin), the commit in `paperthin/UPSTREAM.md`, unchanged. | MIT, Copyright (c) 2026 LilMGenius. Its `NOTICE` credits mattpocock/skills (MIT, Copyright (c) 2026 Matt Pocock). | `paperthin/upstream/LICENSE`, `paperthin/upstream/NOTICE`, `LICENSES/Paperthin-MIT.txt` | None | repository only | Keep byte for byte (`scripts/ci/check_upstream_copies.sh`). No archive holds it. |
| pstack copy | `pstack/` | [cursor/plugins](https://github.com/cursor/plugins/tree/main/pstack), the commit in `pstack/UPSTREAM.md`, unchanged. | MIT, Copyright (c) 2026 Lauren Tan | `pstack/upstream/LICENSE`, `LICENSES/pstack-MIT.txt` | None | repository only | Keep byte for byte (`scripts/ci/check_upstream_copies.sh`). No archive holds it. |
| Work-instruction skills | `library/` | Written from the paperthin copy and the pstack copy; `library/TABLE.md` says where each of their parts went. | MIT for what comes from the two sources; LINA's text is AGPL-3.0-only | `library/NOTICES.md` | None | `lina-core` | `lina-core` has texts of `library/` compiled in, so its archive carries `library/NOTICES.md`. The credit for mattpocock/skills is not carried: none of the three files it covers is in the set (`library/TABLE.md`). |
| Verification gate skill | `.agents/skills/verification-gate/` | [rlaope/oh-my-hermes](https://github.com/rlaope/oh-my-hermes), the commit named in the skill, adapted. | MIT, Copyright (c) 2026 oh-my-hermes contributors | `.agents/skills/verification-gate/SKILL.md` | None | repository only | The skill keeps the notice in its own text. It is an instruction for agents that work on this repository and is in no archive. |
| App verification skills | `app/.agents/skills/create-verification-skill/`, `app/.agents/skills/maintain-verification-skill/` | [cursor/plugins](https://github.com/cursor/plugins/tree/main/pstack), the commit named in each file, with the local change each file names. | MIT, Copyright (c) 2026 Lauren Tan | `app/.agents/skills/create-verification-skill/SKILL.md`, `app/.agents/skills/maintain-verification-skill/SKILL.md` | None | repository only | Each file keeps the notice in its own text. In no archive. |
| Native text field | `app/native/app/src/text_input.rs` | The example `crates/gpui/examples/input.rs` of [zed-industries/zed](https://github.com/zed-industries/zed), adapted; the file's header lists the changes. | Apache-2.0, Copyright 2022 - 2025 Zed Industries, Inc. LINA's changes are AGPL-3.0-only. | `LICENSES/Apache-2.0.txt` | None | repository only | The file's header states the origin, the copyright and the changes. No archive holds the native app today; one that does carries the Apache-2.0 text. |

How to read the columns:

- **Paths** are the files of the slice. A path that ends in `/` is a folder and everything below it.
- **Notice files** are the files that hold the licence text or the credit. Each must exist.
- **Source offer** says whether the source's licence makes LINA offer source code to those who get a binary. No
  slice does. LINA's own AGPL-3.0 does, for the whole work, and the public repository is that offer.
- **Ships in** names the release archives that hold code of the slice: `lina-core`, `lina-engine`, `app`, or
  `repository only`.

## LINA's own licence files

| Path | What it is |
| --- | --- |
| `LICENSE` | The AGPL-3.0 text, for the whole repository. |
| `app/LICENSE` | The same text, kept with the app. |
| `LICENSES/` | The licence texts the slices above name, and the release list. |
| `app/native/LICENSES.md` | The list of the native app's dependencies and their licences, generated by `app/native/scripts/licenses.mjs`. |
| `README.md` | Names the inherited sources for a reader of the repository. |
| `docs/licenses.md` | This page. |
| `scripts/ci/check_ported_notices.py`, `tests/ci/test_release_notices.py` | The check and its tests, which spell the words they look for. |

## What a release archive carries

[`LICENSES/release-notices.txt`](../LICENSES/release-notices.txt) is the one list a release job reads. Each line is
a path in this repository and the archives that must hold a copy of that file. An archive keeps the file under the
same path, below a folder for licences, so that two files named `LICENSE` do not collide.

| Archive | Holds | Files |
| --- | --- | --- |
| `lina-core` | For each Linux target: `lina-core`, `lina-runner`, `lina-telegram`, `lina-store-reader` and the `lina-engine` built for it. | `LICENSE`, `LICENSES/Hermes-MIT.txt`, the six files of the engine row, `library/NOTICES.md` |
| `lina-engine` | For macOS arm64: `lina-engine` alone. | `LICENSE`, the six files of the engine row |
| `app` | The web app: the build of `app/` in `app/dist`. | `LICENSE`, `LICENSES/Apache-2.0.txt`, and a notice file the build makes (below) |

There is no archive of the `lina` command, and none of the native app under `app/native/`.

## What this page does not cover

The packages a build resolves from a lockfile are dependencies, not slices of this tree. Most of their licences ask
for their notice in a binary too, and no file in the tree can hold those notices, because the lockfile decides them.
The release job makes that file at build time. What each build links, as the lockfiles stand:

- **`lina-engine`.** The engine names its own in the two `THIRD-PARTY-NOTICES.txt` files of the engine row.
- **`lina-core` and the binaries beside it.** The crates of `Cargo.lock`. `crates/` has no notice file for them and
  `deny.toml` does not check licences.
- **The web app.** The seven packages `app/package.json` depends on and what they pull in, about 150 packages in
  `app/package-lock.json`: most are MIT, ISC or BSD-3-Clause. Some are Apache-2.0 (`pdfjs-dist`, `docx-preview`,
  `xlsx`, `echarts`, `chevrotain`), which is why the app archive carries `LICENSES/Apache-2.0.txt`. Three give a
  choice, and LINA takes the first named here: `dompurify` (Apache-2.0 or MPL-2.0), `jszip` (MIT or
  GPL-3.0-or-later), `elkjs` (GPL-3.0-or-later or EPL-2.0). `khroma` states no licence in the lockfile; its
  repository must be read before a release names it.
- **The native app.** `app/native/LICENSES.md` lists its crates and their licences and holds no licence text.

No file in this tree names Honcho or LCM-X as its source. The Honcho server and the earlier Python tree stayed in
the earlier repository.

## Adding a slice

When code, text or data comes in from another project:

1. Keep its licence and notice files, or state the origin, the licence and the copyright in the file.
2. Add a row to **Slices**.
3. If an archive holds it, add its notice files to `LICENSES/release-notices.txt`.

The check fails on a licence, notice or source-record file outside every row, on a file outside every row that says
it was vendored, adapted or ported from somewhere or carries an SPDX line other than `AGPL-3.0-only`, on a row with
an empty cell or a path that does not exist, on a file in `LICENSES/` that no row names, and on a notice file of a
shipped slice that the release list leaves out.
