# Cognition engine (Moirai)

> Architecture: [Cognition engine (Moirai)](../docs/ARCHITECTURE.md#cognition-engine-moirai)

Pure cognition logic owned by the `cognition-engine` product module. This crate has no dependency on `core`, `storage`, `agents`, or `world-engine` (`contracts/module-graph.json`).

## Contents

- `src/ontology.rs`: read/projection/binding ontology verification and transition rules.
- `src/trust.rs`: deterministic trust ranking for contested memory lines (`Evidence`, `Verdict`, `rank`, `rank_group`).
- `src/recall.rs`: per-session recall deduplication, compaction tracking, and byte/character budget packing (`Sessions`, `Session`, `Search`, `Hit`, `QuotedItem`).

Database-backed memory adapters (`core/src/memory/trust.rs`, `core/src/memory/recall.rs`, `learn.rs`, `notebook.rs`, `refine/`) remain in `core` so core alone commits memory records and checks permissions (`docs/development/modules.md`).

## License

The source files here, and the files of `core` that [LICENSES/module-files.txt](../LICENSES/module-files.txt) covers, are under the [LINA Module License 1.1](../LICENSES/LINA-Module-1.1.txt): use as part of Psyche or LINA only, unless a separate written grant allows more.

## Verification

- `cargo test --locked -p lina-cognition`
- `python3 scripts/ci/check_module_graph.py`
