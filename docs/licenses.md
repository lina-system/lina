# Licences and notices of inherited sources

LINA is licensed under the Sustainable Use License 1.0 ([LICENSE](../LICENSE)). The [licence policy](#licence-policy)
also records the terms of Psyche, whose engines LINA links. Some parts of the tree came from another project. This page
has one row for each such part (a slice): where it is, where it came from, its licence, the notice files LINA keeps
for it, and which release archive must carry them. `scripts/ci/check_ported_notices.py` reads this page and
[`LICENSES/release-notices.txt`](../LICENSES/release-notices.txt) in the Lint job and fails when they and the tree
disagree.

This page is a record of what the tree holds and what LINA does about it. It is not legal advice.

## Test inputs retained after the split

These files are unchanged copies of LINA's own work at
[`5075d9bb5`](https://github.com/lina-system/lina/tree/5075d9bb562b6fdd7488013d9ede10d3bce24775).
They remain under the [Sustainable Use License 1.0](../LICENSE).

| Copy used by the test | Identical copy in Psyche |
| --- | --- |
| [Helper masking cases](../services/helper/macos/app/Tests/HelperCoreTests/Fixtures/inputs.json) | [Masking inputs](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/contracts/masking/inputs.json) |
| [Design evaluation audio codec](../tests/design-eval/brief/synth.mjs) | [Transcription audio codec](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/skills/transcribe/scripts/synth.mjs) |
| [Browser record checker](../services/browser/test/check.mjs) | [Browser recording check](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/skills/browser-record/scripts/check.mjs) |

## Licence policy

| Module | Licence | What is allowed | What needs a separate written grant |
| --- | --- | --- | --- |
| Psyche, including Moirai (cognition engine) and Cradle (world engine) | [AGPL-3.0-only](https://github.com/thisisjun786/psyche/blob/c3dad4633b65b65d0e909e867f1eec9bd0a81bc3/docs/licenses.md#licence-policy), or a commercial licence from the copyright holder | Everything the AGPL allows, sale included, with the source offered to whoever gets the program or uses a modified version over a network | Use that does not meet the AGPL |
| Everything else of LINA's own, including core, goals, nodes, services and apps | [Sustainable Use License 1.0](../LICENSE) | Internal business, personal and non-commercial use and changes. Free, non-commercial sharing. | Commercial distribution, sale, and offering it to others as a service |
| Third-party parts | Their own licences ([Slices](#slices)) | What each licence allows | Nothing from LINA |

### Psyche as a dependency

`crates/lina-psyche-bridge` links Psyche's `psyche-system` package at the commit named in its
[manifest](../crates/lina-psyche-bridge/Cargo.toml). No other LINA crate may
(`scripts/ci/check_module_graph.py`), and none of Psyche's code is copied into this tree.

- Psyche and LINA have the same copyright holder, LINA. The holder's own LINA builds therefore do not rest on the AGPL.
- That gives nobody else a commercial licence for Psyche. Whoever takes Psyche's code from its repository has the AGPL
  or a licence of their own.
- Psyche accepts only permissive third-party packages. Its
  [`deny.toml`](https://github.com/thisisjun786/psyche/blob/c3dad4633b65b65d0e909e867f1eec9bd0a81bc3/deny.toml) lists the
  allowed licences and keeps GPL and AGPL packages out.

### Files under the LINA Module License

Moirai and Cradle were under the [LINA Module License 1.1](../LICENSES/LINA-Module-1.1.txt) before Psyche moved to the
AGPL. It still holds for the versions published with it, and for any covered file that returns to this tree.

[`LICENSES/module-files.txt`](../LICENSES/module-files.txt) decides what belongs to the two modules. A new file in one of
its folders is covered by default: it gets the line `SPDX-License-Identifier: LicenseRef-LINA-Module-1.1` and an entry, or
an exclusion with a reason. Moving or renaming a covered file does not change its terms, so the list changes in the same
pull request. Outside code is not accepted in covered files ([CONTRIBUTING.md](../CONTRIBUTING.md)).

All four folders are planned. No covered files remain in this tree. The check still treats `core/src/application/`
as a mixed folder. Each new file there must be listed as covered or belong to a part named in `MIXED_FOLDERS`.

The SQL of the two engines previously published in
[the PostgreSQL migrations now in Psyche](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/storage/postgres/migrations) stays under `LICENSE`, also where it repeats text of a covered file: among it the
SQL for world events, bonds, friendships, tastes, inner notes, findings and learning reviews. That does not change the
terms of the covered file, and covered code moved into SQL later stays covered.

Versions published before these terms keep the terms they were published with. Part of the covered code is in them.

## Slices

| Slice | Paths | Source | Licence | Notice files | Source offer | Ships in | Decision |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Design map checks | `.github/workflows/ci.yml`, `.github/workflows/lint-workflows.yml`, `.github/workflows/review-gate.yml`, `.github/workflows/scope-canary.yml`, `.github/workflows/verify-card.yml` | [Psyche workflows](https://github.com/thisisjun786/psyche/tree/4c5946485addd2e798a9b3814ebc2d17b3305f5d/.github/workflows) | MIT, Copyright (c) 2026 LINA | `LICENSES/Psyche-MIT.txt` | None | repository only | Keep the notice for the map check and reusable workflow callers. |
| Hermes Agent | `.github/workflows/ci.yml` | [NousResearch/hermes-agent](https://github.com/NousResearch/hermes-agent). LINA began as a fork of it. The CI lanes follow its workflows. | MIT, Copyright (c) 2025 Nous Research | `LICENSES/Hermes-MIT.txt` | None | `lina-server` | Keep the notice for the whole repository and in the archive of the core. |
| Chat parts | `apps/web/src/kit/` | Adapted for the chat window (`docs/design/chat.md`): the tool steps and shimmer from [ibelick/prompt-kit](https://github.com/ibelick/prompt-kit), the tool and code block from [vercel/ai-elements](https://github.com/vercel/ai-elements), the scroll follower ported from [stackblitz-labs/use-stick-to-bottom](https://github.com/stackblitz-labs/use-stick-to-bottom), and the glass of the composer and the docked card from [shuding/liquid-glass](https://github.com/shuding/liquid-glass) (the refraction) and [rdev/liquid-glass-react](https://github.com/rdev/liquid-glass-react) (the rim and the highlight). Tailwind, Radix and icon packages are replaced by the app's own CSS and markup. | MIT, Copyright (c) 2025 Julien Thibeaut (prompt-kit); Apache-2.0, Copyright 2023 Vercel, Inc. (AI Elements); MIT, Copyright (c) 2024 StackBlitz (use-stick-to-bottom); MIT, Copyright (c) 2025 Shu Ding (liquid-glass); MIT, Copyright 2025 Max Rovensky (liquid-glass-react) | `LICENSES/prompt-kit-MIT.txt`, `LICENSES/ai-elements-NOTICE.txt`, `LICENSES/use-stick-to-bottom-MIT.txt`, `LICENSES/liquid-glass-shuding-MIT.txt`, `LICENSES/liquid-glass-react-MIT.txt` | None | `lina-server` | Each file in the folder names its source at the top. The `lina-server` archive carries the five notice files and `LICENSES/Apache-2.0.txt`. |
| Pretendard Variable | `apps/web/public/fonts/pretendard/` | [orioncactus/pretendard](https://github.com/orioncactus/pretendard) 1.3.9, variable WOFF2 subsets and their stylesheet | OFL-1.1, Copyright (c) 2021 Kil Hyung-jin, with Reserved Font Name Pretendard | `LICENSES/Pretendard-OFL-1.1.txt` | None | `lina-server` | Serve the subsets locally and ship the licence with the web app. |
| Lucide icons | `apps/web/src/ui/icons.tsx`, `apps/web/src/screens/desk-icons.tsx` | [lucide-icons/lucide](https://github.com/lucide-icons/lucide) 1.94.0: the paths of the Feed, filter, settings and Me icons and of the Desk's icons | ISC, Copyright (c) 2026 Lucide Icons and Contributors; the icons derived from Feather: MIT, Copyright (c) 2013-present Cole Bemis | `LICENSES/Lucide-ISC.txt` | None | `lina-server` | Copy the paths used and ship the licence with the web app. |
| Screen driver | `services/helper/macos/app/cua-driver.pin` | [trycua/cua](https://github.com/trycua/cua) `cua-driver` 0.84.1, tag `cua-driver-rs-v0.84.1` (`7146d0d8`). The tree holds only the pin; the helper's build downloads the release binary, checks its SHA-256 and does not change it. | MIT, Copyright (c) 2025 Cua AI, Inc. The binary also links code and embeds a font under other licences (MIT, OFL-1.1, MPL-2.0 and others), named in the release's `THIRD_PARTY_NOTICES.md`. | `LICENSES/cua-driver-MIT.txt` | None | repository only | `tools/bundle_cua.py` copies the release's own `LICENSE` and `THIRD_PARTY_NOTICES.md` into `LINA Helper.app`, so a new pin brings its own notices. The same repository holds `wayland-helper`, a GNOME Shell extension under the same MIT licence. LINA does not ship it; a Linux node that installs it must carry both files too. |

How to read the columns:

- **Paths** are the files of the slice. A path that ends in `/` is a folder and everything below it.
- **Notice files** are the files that hold the licence text or the credit. Each must exist.
- **Source offer** says whether the source's licence makes LINA offer source code to those who get a binary. No
  slice does, and LINA's own licence asks for no source offer either; the public repository holds the source.
- **Ships in** names the archives that must carry the notices, or says `repository only`.

## Historical notices

The runtime moved to Psyche. LINA forked [can1357/oh-my-pi](https://github.com/can1357/oh-my-pi) at
`e8c09171198f8efaff4aefd54c8ce892a529b742` (19.4.6) under MIT, Copyright (c) 2025 Mario Zechner,
Copyright (c) 2025-2026 Can Bölük, Copyright (c) 2026 Stencil Labs, Inc. LINA's changes are under the
Sustainable Use License 1.0. Third-party code keeps its own licences.

The migrations and work-instruction skills also moved to Psyche. The server release list retains their MIT notices.

- The table layout from [LCM-X](https://github.com/electricsheephq/lcm-x) (`LICENSES/LCM-X-MIT.txt`).
- Skills from [Paperthin](https://github.com/LilMGenius/paperthin) (`LICENSES/Paperthin-MIT.txt`) and
  [pstack](https://github.com/cursor/plugins/tree/main/pstack) (`LICENSES/pstack-MIT.txt`), and writing rules from
  [Korean Protocol](https://github.com/project820/korean-protocol) (`LICENSES/Korean-Protocol-MIT.txt`).

## LINA's own licence files

| Path | What it is |
| --- | --- |
| `LICENSE` | The Sustainable Use License 1.0 text with the licensor named, below a note on the files it does not cover. |
| `LICENSES/LINA-Module-1.1.txt`, `LICENSES/module-files.txt` | The LINA Module License 1.1 and the list of what it covers. |
| `apps/LICENSE` | The same text, kept with the app. |
| `LICENSES/` | Licence texts, current and historical notices, and the release list. |
| `README.md` | Names the inherited sources for a reader of the repository. |
| `docs/licenses.md` | This page. |
| `scripts/ci/check_ported_notices.py`, `tests/ci/test_release_notices.py` | The check and its tests, which spell the words they look for. |

## What a release archive carries

[`LICENSES/release-notices.txt`](../LICENSES/release-notices.txt) is the one list a release job reads. Each line is
a path in this repository and the archives that must hold a copy of that file. An archive keeps the file under the
same path, below a folder for licences, so that two files named `LICENSE` do not collide.

| Archive | Files from this repository |
| --- | --- |
| `lina-server` | `LICENSE`, `LICENSES/LINA-Module-1.1.txt`, `LICENSES/module-files.txt`, `LICENSES/Apache-2.0.txt`, the notices marked `lina-server` above and the [historical notices](#historical-notices) |
| `lina-agent-runtime` | `LICENSE` |

Any archive that includes the [agent runtime](development/modules.md) must also carry
the licences and third-party notices from the runtime version it ships.

There is no archive of the native app under `apps/native/`. Whether that app can go to TestFlight and the App Store
under its licences is an open question for legal review (#510):
[the question and its sources](research/510-app-store-licences.md).

## What this page does not cover

The packages a build resolves from a lockfile are dependencies, not slices of this tree. Most of their licences ask
for their notice in a binary too, and no file in the tree can hold those notices, because the lockfile decides them.
The release job makes that file at build time. What each build links, as the lockfiles stand:

- **`lina-core` and the binaries beside it.** The crates of `Cargo.lock`, and of `crates/Cargo.lock` for the new core. The release job generates
  `CRATE-NOTICES.txt` for them, and `deny.toml` does not check licences.
- **The web app.** The nine packages `apps/package.json` depends on and what they pull in, about 150 packages in
  `apps/package-lock.json`: most are MIT, ISC or BSD-3-Clause. Some are Apache-2.0 (`pdfjs-dist`, `docx-preview`,
  `xlsx`, `echarts`, `chevrotain`), which is why the `lina-server` archive carries `LICENSES/Apache-2.0.txt`. Four give a
  choice, and LINA takes the first named here: `dompurify` (Apache-2.0 or MPL-2.0), `qr` (MIT or Apache-2.0), `jszip` (MIT or
  GPL-3.0-or-later), `elkjs` (GPL-3.0-or-later or EPL-2.0). `khroma` states no licence in the lockfile; its
  repository must be read before a release names it.

K-Skill ([NomaDamas/k-skill](https://github.com/NomaDamas/k-skill)) was read at a pinned commit for the
[service reviews](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/reviews/README.md). None of its text or code is in the tree, so it has no row above. Its
default licence is MIT, and its proxy and dashboard are AGPL-3.0-only: bringing in any part needs a row first.

No file in this tree names Honcho as its source. The Honcho
server and the earlier Python tree stayed in the earlier repository.

## Adding a slice

When code, text or data comes in from another project:

1. Keep its licence and notice files, or state the origin, the licence and the copyright in the file.
2. Add a row to **Slices**.
3. If an archive holds it, add its notice files to `LICENSES/release-notices.txt`.

The check fails on a licence, notice or source-record file outside every row, on a file outside every row that says it
was vendored, adapted or ported from somewhere or carries an SPDX line other than `LicenseRef-Sustainable-Use-1.0` or,
on a covered file, `LicenseRef-LINA-Module-1.1`, on a file in a folder of the two modules that
`LICENSES/module-files.txt` neither covers nor excludes, on a file in a folder of `MIXED_FOLDERS` that is neither
covered nor in a part named there, on a file whose SPDX line and that list disagree, on a row with an empty cell or a
path that does not exist, on a notice in `LICENSES/` absent from both the rows and release list, and on a notice file of a shipped slice that the
release list leaves out. On covered files it also fails on further wordings of an outside origin and on a file that is
not readable text. It fails too when the list lacks one of the module folders, and when
`LICENSES/LINA-Module-1.1.txt` is not the text the owner approved, by its SHA-256 in the script.
