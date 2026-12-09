# LINA

*Lifelong Intelligent Navigator & Ally.*

**Your world. One connected mind.**

Agents to think aloud with. LINA is the first of them. Your agents carry your shared history across conversations and devices, notice what needs doing, turn it into goals and to-dos, and follow through to verified outcomes.

Why it exists: [MANIFESTO.md](MANIFESTO.md) ([Korean](MANIFESTO.ko.md)).

**The roadmap is [issue #1](https://github.com/lina-system/lina-next/issues/1).** Every wave, milestone and child issue starts there.

> Alpha. Not ready for use yet. Expect rough edges and frequent changes.

## Repository

This repository continues the earlier `lina-system/lina` repository with the history of the code that carries over: the Rust core (`crates/`), the store migrations (`services/store/`), the app (`app/`), LINA Helper (`helper/`), the base texts and skills (`library/`) and the docs (`docs/`). The earlier Python tree stays in the earlier repository. `dev` is the default branch; `main` holds releases. The layout moves to the one in issue #1 in later pull requests.

## License and contributions

LINA is licensed under AGPL-3.0 ([LICENSE](LICENSE)). Parts of it come from [Hermes Agent](https://github.com/NousResearch/hermes-agent), MIT-licensed ([LICENSES/Hermes-MIT.txt](LICENSES/Hermes-MIT.txt)). `paperthin/upstream/` is an unchanged copy of [paperthin](https://github.com/LilMGenius/paperthin) (commit `1306ea4a`), MIT License, Copyright (c) 2026 LilMGenius ([LICENSES/Paperthin-MIT.txt](LICENSES/Paperthin-MIT.txt)); its `NOTICE` credits [mattpocock/skills](https://github.com/mattpocock/skills) (MIT, Copyright (c) 2026 Matt Pocock). `pstack/upstream/` is an unchanged copy of [pstack](https://github.com/cursor/plugins/tree/main/pstack) (commit `eb55343a`), MIT License, Copyright (c) 2026 Lauren Tan ([LICENSES/pstack-MIT.txt](LICENSES/pstack-MIT.txt)). `engine/` is the [oh-my-pi](https://github.com/can1357/oh-my-pi) agent engine (commit `e8c09171`, version 19.4.6, changed by LINA), MIT License, Copyright (c) 2025 Mario Zechner, Copyright (c) 2025-2026 Can Bölük, Copyright (c) 2026 Stencil Labs, Inc. ([engine/LICENSE](engine/LICENSE)); its crates and packages keep their own licence and notice files ([docs/core/engine.md](docs/core/engine.md)). The `verification-gate` skill is adapted from [oh-my-hermes](https://github.com/rlaope/oh-my-hermes) (commit `59270ab4`), MIT License; the skill carries the notice. [docs/licenses.md](docs/licenses.md) has one row for each inherited source, with its licence, its notice files and the release archives that carry them.

See [CONTRIBUTING.md](CONTRIBUTING.md). Report a problem or an idea in this repository's Issues.
