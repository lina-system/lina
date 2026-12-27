# Exact Figures in Deep Conversation Summaries (Issue #1759)

This note evaluates whether amounts, dates, names, and IDs from early in a long conversation survive LINA's summary tree (`core/src/memory/refine/summary.rs`), and compares today's summaries against a code-carried, source-linked list of current values. All inputs are synthetic, and no live LLM endpoint is configured in this environment (`MAGPIE_BASE_URL` and `MAGPIE_API_KEY` are unset), so non-fallback retention numbers come from deterministic synthetic simulators alongside LINA's real `edge-fallback` truncation path.

Base commit: `bde6939a39b584d1c2e97a01c02a0b4c35be1ed7`.

Reproduce every measured row below with:

```sh
cargo test --locked -p lina-core --test figures_in_summaries -- --test-threads=1 --nocapture
```

Harness source: [`core/tests/figures_in_summaries.rs`](https://github.com/lina-system/lina/blob/5075d9bb562b6fdd7488013d9ede10d3bce24775/core/tests/figures_in_summaries.rs).

## 1. Current Summary Tree Mechanics Inspected

Constants and behaviors mirrored verbatim from production code:

- **Tree shape (`core/src/memory/refine/summary.rs`)**: `TAIL = 72,000` chars, `CHUNK = 72,000` chars, `AIM = 6,000` chars, `AS_IS = 1,500` chars, `EDGE = 1,500` chars, `FAN = 4`, `3 chars/token` estimate.
  - **2 summary levels (`depth 1`)**: 4 leaves (`depth 0`) merged into 1 `depth 1` root.
  - **3 summary levels (`depth 2`)**: 16 leaves (`depth 0`) merged into 4 `depth 1` nodes and 1 `depth 2` root.
- **Fallback truncation (`summary.rs:281-302`)**: when a model call fails or returns text at least as long as its input, `slice_edges` keeps the first `1,500` and last `1,500` characters joined by the 77-character separator (`3,077` characters total), dropping the entire middle of the chunk.
- **Short-input pass-through (`summary.rs:17,98-100`)**: inputs shorter than `AS_IS = 1,500` chars bypass the model verbatim. If four child summaries total under `1,500` chars, contradicting child values are concatenated without reconciliation (observed during harness calibration when an unpadded oracle produced 397-char roots with both old and new values).
- **Paging on `open` (`core/src/adapters/tools/open.rs:19,26`)**: `open sum:<id>` returns child summaries (for `depth > 0`) or `[msg:<uid>]` messages (for `depth = 0`) in pages of `PAGE_CHARS = 8,000` chars and filters `forgotten_at IS NULL`.
- **Withdrawal (`storage/postgres/migrations/0336_summary_tree.sql:72-75`)**: forgetting a message calls `memory.withdraw_summaries(OLD.turn_id)`, deleting every summary row whose `turn_ids` includes that turn across all depths.

Unlike the earlier single running-summary design cited in #1759, LINA keeps originals behind `open sum:<id>` and records exact provenance in `memory.summaries.turn_ids` and `memory.summary_inputs` (`0339_summary_stream_and_inputs.sql`).

## 2. Experiment Setup (Synthetic Deterministic Only)

Two invented conversations match production chunk sizes (`~65k` chars per leaf, 10 turns per leaf, `PAGE_CHARS = 8,000` -> 8–9 pages per leaf):

- **2 summary levels (`depth 1`, 4 leaves)**: `258,475` raw chars, `120` routine background metrics (`build_id`, `latency_ms`, `rows_seen`).
- **3 summary levels (`depth 2`, 16 leaves)**: `1,031,779` raw chars, `480` routine background metrics.

Planted values in leaf 0 (plus corrections inside later summarized leaves):

- **10 static facts** across head (`< 1,500` chars), middle, and tail (`> tail - 1,500` chars): 3 amounts (`$14,250.00`, `KRW 48,500,000`, `$1,875.50`), 2 dates (`2026-01-12`, `2026-03-19`), 2 names (`Harborline Freight Co.`, `Mina Park`), and 3 IDs (`CTR-2026-0418`, `SHP-99421-B`, `ACCT-7731-K`).
- **2 corrected facts** (old value in leaf 0 middle, new value in a later summarized leaf): `renewal_budget` (`$82,000` -> `$96,400` in leaf `N/2`) and `delivery_deadline` (`2026-04-03` -> `2026-04-17` in leaf `N-1`). Returning only the old value, or returning both unkeyed, counts as **Outdated**.
- **1 forgotten fact** on its own turn (`t3-m1`, leaf 0 middle): `passport_ref = P8841209`. After forget, returning it anywhere in the top summary or carried list counts as **Forgotten leaked**.

Variants compared:

1. **`baseline-tree`**: today's prose summary tree (`memory.summaries`), no carried list.
2. **`carried-keyed-list`**: bounded (`<= 24` entries, `<= 2,000` chars) `Current values:` block keyed by `subject_key`, latest `turn_seq` wins, linked to `[msg:<uid>]`, rebuilt strictly from non-forgotten messages.
3. **`carried-unkeyed-naive`** (negative control): unbounded regex-style carry of every extracted fact and noise metric with no `subject_key` reconciliation.
4. **`carried-no-provenance-forget`** (negative control): bare copied values with no per-entry source linkage during forget/rebuild.

Model / simulator regimes (none is a live LLM):

- **`edge-fallback`**: LINA's real `slice_edges(input, 1500, 1500, ...)` code path.
- **`synthetic-retain-{35,55,80}`**: deterministic FNV-1a simulator keeping each value with 35%, 55%, or 80% probability per summary level, averaged over 10 seeds (`SIM_SEEDS = 10`). Prose is padded to `AIM * 7 / 12 = 3,500` chars so sizes are comparable to production summaries.
- **`lossless-oracle`**: idealized upper bound that preserves every figure and reconciles superseded values once both appear in the same merge input (`target = 3,500` chars).

How `open` calls are counted:

- For **`baseline-tree`**, `Right / Outdated / Missing` are measured from the top summary alone. Both `open` columns charge actual `PAGE_CHARS = 8,000` pages from `at = 0` matching `memory::summaries::open()` (`string_agg('[sum:' || d.summary_id || ']\n' || d.text, '\n\n')` on internal nodes, `[msg:<uid>]` messages on leaves), checking each fetched internal page and stopping immediately if the target value already appears (for example, `ACCT-7731-K` stops at `(1, 1)` on page 0 of the 4-leaf `edge-fallback` root and `(2, 2)` on page 0 of child 0 in the 16-leaf tree):
  - `open scan` performs a demand-driven DFS, reading internal node pages only as each `[sum:<cid>]` ref is needed.
  - `open targeted` follows the known child branch from root toward the target leaf, charging the pages needed to expose each child ref (for example, `2` pages on the 16-leaf root to reach child 3, whose ref lies past char `8,000`) and stopping early if an internal page matches.
- For **`carried-keyed-list`**, `open scan = 0` and `open targeted = 12` counts 1 optional direct `open msg:<uid>` verification per live fact (0 if the model answers directly from the list).

## 3. Results (2 Summary Levels and 3 Summary Levels)

Captured verbatim from `cargo test --locked -p lina-core --test figures_in_summaries -- --test-threads=1 --nocapture` (macOS arm64, debug test profile, `bde6939a3`):

### 2 summary levels (`depth 1`, 4 leaves, `258,475` raw chars, `120` noise metrics)

| Regime | Variant | Right/12 | Outdated/12 | Missing/12 | Stale in prose | Forgotten leaked | Summary chars | Carried chars | Total chars (~tok) | open scan | open targeted |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `edge-fallback` | `baseline-tree` | 3.0 | 0.0 | 9.0 | 0.0 | 0/1 | 3,077 | 0 | 3,077 (1,026) | 81 | 38 |
| `edge-fallback` | `carried-keyed-list` | 12.0 | 0.0 | 0.0 | 0.0 | 0/1 | 3,077 | 513 | 3,590 (1,197) | 0 | 12 |
| `edge-fallback` | `carried-unkeyed-naive` | 10.0 | 2.0 | 0.0 | 0.0 | 0/1 | 3,077 | 5,110 | 8,187 (2,729) | 54 | 11 |
| `edge-fallback` | `carried-no-provenance-forget` | 10.0 | 2.0 | 0.0 | 0.0 | **1/1** | 3,077 | 235 | 3,312 (1,104) | 54 | 11 |
| `synthetic-retain-35` | `baseline-tree` | 1.3 | 0.3 | 10.4 | 0.0 | 0/1 | 3,473 | 0 | 3,473 (1,158) | 79 | 43 |
| `synthetic-retain-35` | `carried-keyed-list` | 12.0 | 0.0 | 0.0 | 0.3 | 0/1 | 3,473 | 513 | 3,986 (1,329) | 0 | 12 |
| `synthetic-retain-55` | `baseline-tree` | 2.8 | 0.4 | 8.8 | 0.0 | 0/1 | 3,499 | 0 | 3,499 (1,167) | 63 | 31 |
| `synthetic-retain-55` | `carried-keyed-list` | 12.0 | 0.0 | 0.0 | 0.4 | 0/1 | 3,499 | 513 | 4,012 (1,338) | 0 | 12 |
| `synthetic-retain-80` | `baseline-tree` | 6.3 | 1.3 | 4.4 | 0.0 | 0/1 | 3,452 | 0 | 3,452 (1,151) | 39 | 14 |
| `synthetic-retain-80` | `carried-keyed-list` | 12.0 | 0.0 | 0.0 | 1.3 | 0/1 | 3,452 | 513 | 3,965 (1,322) | 0 | 12 |
| `lossless-oracle` | `baseline-tree` | 12.0 | 0.0 | 0.0 | 0.0 | 0/1 | 3,437 | 0 | 3,437 (1,146) | 0 | 0 |
| `lossless-oracle` | `carried-keyed-list` | 12.0 | 0.0 | 0.0 | 0.0 | 0/1 | 3,437 | 513 | 3,950 (1,317) | 0 | 12 |

### 3 summary levels (`depth 2`, 16 leaves, `1,031,779` raw chars, `480` noise metrics)

| Regime | Variant | Right/12 | Outdated/12 | Missing/12 | Stale in prose | Forgotten leaked | Summary chars | Carried chars | Total chars (~tok) | open scan | open targeted |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `edge-fallback` | `baseline-tree` | 3.0 | 0.0 | 9.0 | 0.0 | 0/1 | 3,077 | 0 | 3,077 (1,026) | 263 | 48 |
| `edge-fallback` | `carried-keyed-list` | 12.0 | 0.0 | 0.0 | 0.0 | 0/1 | 3,077 | 514 | 3,591 (1,197) | 0 | 12 |
| `edge-fallback` | `carried-unkeyed-naive` | 10.0 | 2.0 | 0.0 | 0.0 | 0/1 | 3,077 | **19,697** | **22,774 (7,592)** | 229 | 14 |
| `edge-fallback` | `carried-no-provenance-forget` | 10.0 | 2.0 | 0.0 | 0.0 | **1/1** | 3,077 | 235 | 3,312 (1,104) | 229 | 14 |
| `synthetic-retain-35` | `baseline-tree` | 0.5 | 0.3 | 11.2 | 0.0 | 0/1 | 3,473 | 0 | 3,473 (1,158) | 233 | 53 |
| `synthetic-retain-35` | `carried-keyed-list` | 12.0 | 0.0 | 0.0 | 0.3 | 0/1 | 3,473 | 514 | 3,987 (1,329) | 0 | 12 |
| `synthetic-retain-55` | `baseline-tree` | 1.5 | 0.3 | 10.2 | 0.0 | 0/1 | 3,486 | 0 | 3,486 (1,162) | 195 | 42 |
| `synthetic-retain-55` | `carried-keyed-list` | 12.0 | 0.0 | 0.0 | 0.3 | 0/1 | 3,486 | 514 | 4,000 (1,334) | 0 | 12 |
| `synthetic-retain-80` | `baseline-tree` | 5.4 | 1.1 | 5.5 | 0.0 | 0/1 | 3,486 | 0 | 3,486 (1,162) | 111 | 19 |
| `synthetic-retain-80` | `carried-keyed-list` | 12.0 | 0.0 | 0.0 | 1.1 | 0/1 | 3,486 | 514 | 4,000 (1,334) | 0 | 12 |
| `lossless-oracle` | `baseline-tree` | 12.0 | 0.0 | 0.0 | 0.0 | 0/1 | 3,437 | 0 | 3,437 (1,146) | 0 | 0 |
| `lossless-oracle` | `carried-keyed-list` | 12.0 | 0.0 | 0.0 | 0.0 | 0/1 | 3,437 | 514 | 3,951 (1,317) | 0 | 12 |

(For brevity, `carried-unkeyed-naive` and `carried-no-provenance-forget` rows are omitted from the synthetic-retain and oracle bands because their `Carried chars`, `Outdated/12`, and `Forgotten leaked` are invariant; their `open` counts drop when internal summary pages already contain a corrected value: at 2 levels `44/8`, `41/7`, `34/4`, and `29/3`; at 3 levels `189/9`, `173/8`, `130/4`, and `116/3`.)

## 4. Findings

1. **Real fallback loss is immediate and severe (`edge-fallback`).** On today's `summary.rs`, whenever a model call fails or overflows, `slice_edges` keeps only the first and last `1,500` chars per node (`3,077` chars total). Only the 3 facts inside the head of leaf 0 survive; all 9 middle/tail facts and both corrections vanish at depth 1 and stay absent at depth 2.
2. **Compound loss across 3 levels matches the risk reported in #1759.** Under `synthetic-retain-55`, `baseline-tree` retains `2.8/12` at 2 levels and `1.5/12` (`12.5%`) at 3 levels; even at `80%` per-level retention, `baseline-tree` answers only `5.4/12` right at 3 levels with `1.1/12` outdated and `5.5/12` missing.
3. **Unindexed `open` recovery still scales poorly with tree size, though lower summaries shorten targeted descent.** Recovering missing/outdated facts from a 16-leaf (`1.03M`-char) tree requires `111–263` `open` calls under demand-driven paged DFS (`PAGE_CHARS = 8,000`), and `19–53` calls with oracle branch routing (stopping immediately whenever an internal summary page already holds the value, which keeps `synthetic-retain-80` close to `12` direct `open msg:<uid>` calls at `14` on 2 levels and `19` on 3 levels). Direct `msg:<uid>` links remain `1` call per fact regardless of tree depth.
4. **A bounded, keyed carried list is cheap — but only if values are keyed.** `carried-keyed-list` adds `513–514` chars (`~171` tokens, `+14.7%` to `+16.7%` over the summary) and stays constant from 2 to 3 levels (`+1` char from a 3-digit turn number). By contrast, naive unkeyed extraction (`carried-unkeyed-naive`) balloons to `19,697` chars (`~6,566` tokens, **`> 3.2× AIM = 6,000`**) at 3 levels and marks both corrected facts ambiguous/outdated.
5. **Two hard prerequisites before carrying values in production:**
   - **Per-entry provenance and withdrawal.** Without tying each carried entry to its source `turn_id` / `message_id` (mirroring `memory.summary_inputs` and `memory.withdraw_summaries`), `carried-no-provenance-forget` leaks the forgotten `passport_ref` (`1/1`) after erasure.
   - **Prose-vs-list conflict precedence.** In `synthetic-retain-80`, superseded values still appear in the free-text summary prose `1.1–1.3/12` times alongside the corrected value in `Current values:`. Unless the prompt designates the keyed list as authoritative (or prose stops repeating superseded values), carrying a list can introduce contradictions.

## 5. Decision: Defer Implementation Pending Live-Model Measurement

**Decision:** Do **not** modify `core/src/memory/refine/summary.rs` or file an implementation issue yet.

Rationale:

- Whether adding a keyed carried list is worth `+14.7%–16.7%` prompt tokens (and extraction/reconciliation complexity) depends on where real models actually sit between `synthetic-retain-55` (clear win) and `lossless-oracle` (pure overhead), plus how often the live agent calls `search` / `open` instead of answering from the root summary alone.
- LINA already has `memory.lines` with `subject_key` superseding semantics (`docs/core/pages.md#contested-facts`) for durable structured facts, and `open sum:<id>` + `memory.withdraw_summaries` for lossless drill-down and erasure.
- **Trigger to reopen / file an implementation issue:** run a live-model pass (`MAGPIE_BASE_URL` / `MAGPIE_API_KEY`) against the same 2-level and 3-level synthetic conversations. If the real model hits `< 80%` exact recall on early figures (or emits stale values on corrections) *even with `open` allowed*, file an implementation issue for a **bounded, `subject_key`-reconciled, `summary_inputs`-linked** carried list (never unkeyed regex extraction).

## 6. Verification Limits (`NOT RUN`)

- `NOT RUN: live agent tool-calling policy in full lina-agent-runtime (live Q&A below used a standalone function-calling harness mirroring open's PAGE_CHARS = 8,000 paging)`
- `NOT RUN: real subject_key extraction precision and recall on natural-language corrections and paraphrases`
- `NOT RUN: natural-prose / non-boilerplate conversations (the synthetic fixture marks planted facts explicitly as user: recorded key = value (Kind) against repetitive filler)`
- `NOT RUN: Korean and mixed-script tokenization cost (harness uses summary.rs's fixed 3 chars/token estimate)`
- `NOT RUN: end-to-end PostgreSQL memory.summaries / memory.search / open tool latency and withdrawal integration (covered separately by memory_suite; live summarization ran in-memory without a database)`
- **Tail caveat**: corrections within the newest `TAIL = 72,000` chars remain verbatim in context and are not yet summarized; both corrections here were placed inside summarized leaves specifically to exercise depth-1 and depth-2 merging.

## 7. Live-Model Backfill (`experiential/deepseek-v4.1-flash-1214`, base `932505696`)

An off-repo replay mirrored the exact 2-level (`4` leaves, `258,475` raw chars) and 3-level (`16` leaves, `1,031,779` raw chars) conversations above through LINA's `summary.rs` system prompt (`AIM = 6,000`) and `summarize()` acceptance check (`len(answer) < len(input)` else `slice_edges`), followed by Q&A with and without the paged `open` tool (`PAGE_CHARS = 8,000`). All `129` live calls routed to `deepseek-v4.1-flash-1214` with `usage.cost = 0.0` and `usage.is_byok = false` (`446,873` prompt tokens, `35,066` completion tokens, `0` fallbacks, `0` retries, `0` errors).

| Level | Variant | Right/12 | Outdated/12 | Missing/12 | Open calls | Summary chars | Carried chars | Pre-forget `P8841209` in root |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| 2-level (`depth 1`) | `baseline-tree` (string check) | 10 | 2 | 0 | — | 3,337 | 0 | yes (withdrawn by `turn_ids`) |
| 2-level (`depth 1`) | `baseline-tree` (`no_open` Q&A) | 12 | 0 | 0 | 0 | 3,337 | 0 | — |
| 2-level (`depth 1`) | `baseline-tree` (`with_open` Q&A) | 12 | 0 | 0 | 2 | 3,337 | 0 | — |
| 2-level (`depth 1`) | `carried-keyed-list` (`no_open` / `with_open`) | 12 | 0 | 0 | 0 | 3,337 | 510 (+15.3%) | no (rebuilt post-forget) |
| 3-level (`depth 2`) | `baseline-tree` (string check) | 10 | 2 | 0 | — | 4,414 | 0 | yes (withdrawn by `turn_ids`) |
| 3-level (`depth 2`) | `baseline-tree` (`no_open` Q&A) | 12 | 0 | 0 | 0 | 4,414 | 0 | — |
| 3-level (`depth 2`) | `baseline-tree` (`with_open` Q&A) | 12 | 0 | 0 | 5 | 4,414 | 0 | — |
| 3-level (`depth 2`) | `carried-keyed-list` (`no_open` / `with_open`) | 12 | 0 | 0 | 0 | 4,414 | 511 (+11.6%) | no (rebuilt post-forget) |

- The two string-check `outdated` hits reflect summaries that preserved **both** old and new values explicitly (`$82,000` -> `$96,400`, `2026-04-03` -> `2026-04-17`), so Q&A picked the current value in every run (`12/12` right, `0` outdated, `0` missing). With `open` allowed, the model proactively verified the two corrected facts (`2` calls at 2 levels; `5` calls at 3 levels including `audit_cutoff`).
- DeepSeek 1214 also copied the forgotten `passport_ref = P8841209` all the way to the root summary at both depths prior to erasure, confirming that `memory.withdraw_summaries` (dropping nodes containing the forgotten turn) is load-bearing.
- **Updated decision:** keep `core/src/memory/refine/summary.rs` unchanged and do **not** file a carried-list implementation issue yet. On this fixture, real DeepSeek 1214 stays well above the `< 80%` reopen trigger (`12/12` with or without `open`), so carrying a keyed list (`+11.6%–15.3%` chars) is not yet justified. Reopen only if a real-model natural-prose / Korean-conversation eval loses early figures or emits stale corrections with `open` enabled.
