# Memory

The database side of what agents remember: lines, pages, summaries, sources, corrections, the feed, forgetting, and the refiners that derive one from another. Behavior is described in [pages.md](../../../docs/core/pages.md), [learn.md](../../../docs/core/learn.md) and [feed.md](../../../docs/core/feed.md).

## STRUCTURE

| Folder | Holds |
| --- | --- |
| `admission/` | Text checks on whose words a new line rests on |
| `feed/` | Cards of the information feed, and what the person follows |
| `forget/` | Korean forget wording, and forgets repeated after a restore |
| `learn/` | Findings and proposals of the learning review |
| `pages/` | Brain page parser and page history |
| `refine/` | One file per background refiner |
| `sources/` | Dates and feed entries of kept originals |

## WHERE TO LOOK

| Task | Place |
| --- | --- |
| The `remember`, `search`, `open` and `rule` tools | `core/src/adapters/tools/`; `ask` and `expand` have their logic here |
| Ranking, recall budgets, ontology rules | `cognition-engine/src/`; `trust.rs` and `recall.rs` here only adapt it |
| Order and wake-up of the refiners | `refine.rs` (`run`, `pass`, `batch`) |
| Fixed rules and cards in the stored prompt | `briefing.rs` |
| Stop keeping a detail from now on | `exclusion.rs`; erasing what is already kept is `forget.rs` |
| Which memory a turn or run received | `reads.rs` |
| Affection and mood, friendships, tastes | `bonds.rs`, `friendships.rs`, `tastes.rs`; joined with World in `core/src/application` (`affection.rs`, `friendships.rs`, `tastes.rs`) |
| Rebuild the vector index | `reembed.rs` |
| Model calls of the inner layer, self refiner | `core/src/application/inner_deriver.rs`, `core/src/application/self_refiner.rs` |
| What a restore must forget again | `forget/withdrawn.rs`, called by `core/src/application/upkeep/withdrawals.rs` |

## CONVENTIONS

- **Imports.** Memory may use `permissions`, `channels`, `capture` and `talk::records`. It has no arrow to `world` or `goals`, so the caller passes in what World knows: `ReadServed` for the served agents, the time zone for `briefing.rs`. The `goals::cards` imports in `people.rs` are listed debt.
- **Refiners** implement `Refiner`: `next` reads a batch, `refine` calls the model, `store` writes. `step` opens one transaction for `next` and another for `store`, so none stays open during the model call.
- **Prompts of memory's own model calls** are constants beside the code that sends them (`ask.rs`, `learn.rs`, `refine/`), not files under `agents/prompts/`.
- **Writes** of lines, findings, habits, inner notes and feed items go through stored functions such as `memory.add_line` and `memory.feed_contribute`, which hold the checks. A new rule for them usually needs a migration.
- **Forget lock.** A writer that quotes a message or summary, or locks lines and messages in another order than a forget, calls `forget::hold_off` before it locks any row. Take `forget::LOCK` before `events::LOCK`.
- **Receipts.** Code that hands a line, rule, span, summary, finding or inner note to a turn or a run records it with the matching `record_*` function of `reads.rs`.
- **Licence list.** Every file here needs a `covered` or `excluded` entry in `LICENSES/module-files.txt`. A covered Rust file starts with the SPDX line of the LINA Module License. Moving or deleting a file changes its entry too.

## ANTI-PATTERNS

- Do not write an `ask` answer back as a memory line. It is cached in `memory.ask_cache` only, keyed by the row versions it used.
- Do not say why `expand` left something out. The one marker `partly omitted` stops a caller from telling a budget cut from a forgotten or unreadable input.
- Do not store a rule or a spoken style line in other words than the person's. `own_words.rs` accepts whole sentences of their own message and refuses forwarded, quoted or fetched text.
- Do not loosen `admission/` to catch a missed fact. A missed fact can be asked again, but an invented agreement stays on the page. `core/tests/memory_suite/person_grounding.rs` and `core/tests/engine_local/remember.rs` hold this.
- Do not let the caller of a forget choose the message that orders it. `forget::run` reads it from the turn, so an agent cannot widen the scope or borrow the person's authority.
- Do not add a kind of forget or exclusion without its restore side. A backup taken earlier still holds the text. `core/tests/memory_suite/storage_restore.rs` covers the restore.
- Do not feed a model reply into another call in a loop. `scripts/ci/check_core_calls.py` rejects a model call inside a loop of the same function. The person and peer refiners have one fixed check step after the extraction.

## COMMANDS

Run from the repository root. The licence check reads tracked files only, so stage a new file first.

```sh
cargo test --locked -p lina-core --lib memory::
cargo test --locked -p lina-core --test memory_suite <module>::
python3 scripts/ci/check_ported_notices.py
```

Rules held by the store itself (row security, stored functions) are tested in `core/tests/store_rules/`. Search ranking and the index switch are in `core/tests/engine_local/`.
