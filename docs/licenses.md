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
| Hermes Agent | `crates/lina-core/src/policy/command/`, `.agents/skills/python-tree/` | [NousResearch/hermes-agent](https://github.com/NousResearch/hermes-agent). LINA began as a fork of it. The Rust core is written new; the command rules are ported from its `tools/approval_detection.py`, and the CI lanes follow its workflows. | MIT, Copyright (c) 2025 Nous Research | `LICENSES/Hermes-MIT.txt` | None | `lina`, `lina-core` | Keep the notice for the whole repository and in both archives, not only for the paths named here. |
| Engine | `engine/` | [can1357/oh-my-pi](https://github.com/can1357/oh-my-pi), the commit in `engine/UPSTREAM`, changed by LINA (`docs/core/engine.md`). | MIT, Copyright (c) 2025 Mario Zechner, Copyright (c) 2025-2026 Can Bölük, Copyright (c) 2026 Stencil Labs, Inc. Code it adapts or vendors keeps its own licence (MIT, Unlicense, Apache-2.0 and others), named in the notice files. | `engine/LICENSE`, `engine/packages/coding-agent/THIRD-PARTY-NOTICES.txt`, `engine/packages/natives/THIRD-PARTY-NOTICES.txt`, `engine/crates/shell/NOTICE`, `engine/packages/coding-agent/src/markit/NOTICE`, `engine/crates/natives/src/hpatch/LICENSE.HDiffPatch` | None | `lina-core` | Keep every licence and notice file where upstream has it. The archive that holds `lina-engine` carries the six files named here. LINA's changes are AGPL-3.0-only. |
| paperthin copy | `paperthin/` | [LilMGenius/paperthin](https://github.com/LilMGenius/paperthin), the commit in `paperthin/UPSTREAM.md`, unchanged. | MIT, Copyright (c) 2026 LilMGenius. Its `NOTICE` credits mattpocock/skills (MIT, Copyright (c) 2026 Matt Pocock). | `paperthin/upstream/LICENSE`, `paperthin/upstream/NOTICE`, `LICENSES/Paperthin-MIT.txt` | None | repository only | Keep byte for byte (`scripts/ci/check_upstream_copies.sh`). No archive holds it. |
| pstack copy | `pstack/` | [cursor/plugins](https://github.com/cursor/plugins/tree/main/pstack), the commit in `pstack/UPSTREAM.md`, unchanged. | MIT, Copyright (c) 2026 Lauren Tan | `pstack/upstream/LICENSE`, `LICENSES/pstack-MIT.txt` | None | repository only | Keep byte for byte (`scripts/ci/check_upstream_copies.sh`). No archive holds it. |
| Work-instruction skills | `library/` | Written from the paperthin copy and the pstack copy; `library/TABLE.md` says where each of their parts went. | MIT for what comes from the two sources; LINA's text is AGPL-3.0-only | `library/NOTICES.md` | None | `lina-core` | An archive that holds the skills carries `library/NOTICES.md`. The credit for mattpocock/skills is not carried: none of the three files it covers is in the set (`library/TABLE.md`). |
| Verification gate skill | `.agents/skills/verification-gate/` | [rlaope/oh-my-hermes](https://github.com/rlaope/oh-my-hermes), the commit named in the skill, adapted. | MIT, Copyright (c) 2026 oh-my-hermes contributors | `.agents/skills/verification-gate/SKILL.md` | None | repository only | The skill keeps the notice in its own text. It is an instruction for agents that work on this repository and is in no archive. |
| App verification skills | `app/.agents/skills/create-verification-skill/`, `app/.agents/skills/maintain-verification-skill/` | [cursor/plugins](https://github.com/cursor/plugins/tree/main/pstack), the commit named in each file, with the local change each file names. | MIT, Copyright (c) 2026 Lauren Tan | `app/.agents/skills/create-verification-skill/SKILL.md`, `app/.agents/skills/maintain-verification-skill/SKILL.md` | None | repository only | Each file keeps the notice in its own text. In no archive. |
| Native text field | `app/native/app/src/text_input.rs` | The example `crates/gpui/examples/input.rs` of [zed-industries/zed](https://github.com/zed-industries/zed), adapted; the file's header lists the changes. | Apache-2.0, Copyright 2022 - 2025 Zed Industries, Inc. LINA's changes are AGPL-3.0-only. | `LICENSES/Apache-2.0.txt` | None | `app` | The file's header states the origin, the copyright and the changes. An app built from `app/native/` carries the Apache-2.0 text. |

How to read the columns:

- **Paths** are the files of the slice. A path that ends in `/` is a folder and everything below it.
- **Notice files** are the files that hold the licence text or the credit. Each must exist.
- **Source offer** says whether the source's licence makes LINA offer source code to those who get a binary. No
  slice does. LINA's own AGPL-3.0 does, for the whole work, and the public repository is that offer.
- **Ships in** names the release archives that hold code of the slice: `lina`, `lina-core`, `app`, or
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
| `lina` | The `lina` command, each platform. | `LICENSE`, `LICENSES/Hermes-MIT.txt` |
| `lina-core` | `lina-core`, the `lina-engine` binary it starts, and the skills folder, each platform. | `LICENSE`, `LICENSES/Hermes-MIT.txt`, the six files of the engine row, `library/NOTICES.md` |
| `app` | The app. | `LICENSE`, `LICENSES/Apache-2.0.txt`, `app/native/LICENSES.md` |

## What this page does not cover

The packages a build resolves from `Cargo.lock` and the lockfiles of `app/` and `engine/` are dependencies, not
slices of this tree, and most of their licences ask for their notice in a binary too.

- The engine names its own in the two `THIRD-PARTY-NOTICES.txt` files above.
- The native app has the list in `app/native/LICENSES.md`. It names each crate and licence and holds no licence text.
- `crates/` has no such file, and `deny.toml` does not check licences. A release of `lina` and `lina-core` needs a
  notice file made from `Cargo.lock` at build time. That belongs to the release job.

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
