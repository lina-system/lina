# Skill Shortlist Measurement (Issue #72)

This note measures whether LINA needs a per-turn BM25 skill-shortlist note channel on top of (or instead of) the existing conversation `[LINA skills]` note before building any production change, following the owner decision of 2026-11-14 (`measure first`). Zero production code (`core/src/`), migrations, or protected docs are modified.

Measured base commit: `777ba5c26` (`toolbox/skills/` and `core/src/platform/assets/skills.rs` are identical at PR base `bd491c8c1`).

**Recommendation: Do not build `#72`'s per-turn BM25 shortlist channel.** On `hub/tokenmaxx/deepseek-v4.1-flash`, the existing one-time `[LINA skills]` note already hits **29/30 (96.7%)** paired Korean and English work turns with **0/20** unused loads on everyday chat. Replacing it with a lexical BM25 shortlist worsens misses 5x (**5/30**, all Korean) because `0/107` skill descriptions contain Korean text. Even an oracle top-3 shortlist merely ties the current note (**29/30**).

Reproduce the deterministic index audit, BM25 diagnostic, and 107-skill positive/negative reach test with:

```sh
python3 scripts/dev/skill_reach.py --diagnose
python3 scripts/dev/skill_reach.py --check-reach
pytest tests/ci/test_skill_reach.py
```

Off-repo live-model harness and raw outputs (not committed): `/Users/jun/.gemini/antigravity/brain/3854cbde-60d9-4544-abd0-f71e13ad8f10/evals/m47-skills-72/` (`measure_skills.py`, `analyze.py`, `bm25_diagnostic.json`, `results.jsonl`, `analysis.json`, `summary.json`). All scripts here are written fresh in our own words; no upstream MIT code or text was copied.

## 1. Current Production Behaviour vs Issue #72

On `777ba5c26`, `toolbox/skills/` holds **107** skill folders (renamed from `library/skills/` in `#2273`):

| Fact | Source | Measured value |
| --- | --- | --- |
| Total skill folders | `toolbox/skills/` | `107` |
| Model-invocable in conversations | `core/src/platform/assets/skills.rs:55,117-131,223-228` | `29` (`27.1%`) |
| Hidden by `disable-model-invocation: true` | mapped to `roles: Some(vec![])` | `78` (`72.9%`) |
| Descriptions missing | `SKILL.md` frontmatter | `0` |
| Descriptions truncated by `NOTE_DESCRIPTION = 60` | `core/src/platform/assets/skills.rs:21,384-394` | `29/29` invocable, `106/107` all |
| Descriptions containing Korean (`[가-힣]`) | `SKILL.md` frontmatter | `0/107` |
| Current `[LINA skills]` note size | `skills::note` (`skills.rs:14-16,341-361`) | `2,305` chars (29 skills) |
| Hypothetical note size if all 107 were exposed | same formatter | `8,737` chars (107 skills) |

In `core/src/talk/run.rs:1575-1599`, `Kind::App` already stores turn notes in `talk.messages` (`native ?| array['skills', 'note', 'kinds']`) and passes them on the turn opener after the stored system prompt and earlier turns. `skills::note` deduplicates per conversation via `talk::queries::skills_told`, and instructs the model to load each skill that fits `"even partly"` with `skill_view(name)`.

There is **no retained production session corpus with `toolbox/skills/` loaded**: earlier `m45-voice/proxy-audit-*.jsonl` files were goal wakes running against an empty skills folder (`"The library holds none: name no skill."`). Accordingly, the measurements below are a **controlled synthetic Real-Model evaluation** plus deterministic BM25 checks.

## 2. Deterministic BM25 Diagnostics (Mock / Offline)

Running `python3 scripts/dev/skill_reach.py --diagnose` (BM25 with `k1=1.5`, `b=0.75` over skill name repeated twice plus full description, no Korean translation or synonyms):

- **Paired single-turn work corpus (`12` EN + `12` KO):**
  - English BM25 top-3 hit: **`11/12` (91.7%)**
  - Korean BM25 top-3 hit: **`2/12` (16.7%)** (only `container-image` and `re0-readme`, via ASCII tokens `Dockerfile`/`GPU`/`README`/`AGENTS.md`).
- **Migration query checks (directly testing Issue #72's `"write the migration"` example):**

| Query | Top-3 over `29` model-invocable skills | Top-3 over all `107` skills |
| --- | --- | --- |
| `"write the migration"` | `factchk` (`2.66`, false positive via `"write"`) | `figure-it-out` (`4.46`), `principle-attack-the-premise` (`4.42`), `principle-test-behavior-not-implementation` (`3.13`) |
| `"마이그레이션 작성해줘"` | `[]` | `[]` |
| `"Write the migration plan for partitioning our billing PostgreSQL tables without downtime."` | `factchk` (`4.57`), `elon` (`2.79`), `aim` (`2.40`) | `figure-it-out` (`4.46`), `principle-attack-the-premise` (`4.42`), `re0-plan` (`4.27`) |
| `"결제 PostgreSQL 테이블을 무중단으로 파티셔닝하는 마이그레이션 작성해줘."` | `[]` | `[]` |

- **Skill-reach positive/negative control test (`scripts/dev/skill_reach_cases.json`):** `107/107` skills carry one positive request (must appear in top-3) and one negative control (must not appear in top-3): **`107/107` positive hit, `107/107` negative clean**.

## 3. Real-Model Measurement (`hub/tokenmaxx/deepseek-v4.1-flash`)

All four arms ran against local Magpie `http://127.0.0.1:3425/v1` model **`hub/tokenmaxx/deepseek-v4.1-flash`** (`temperature=0.0`, `reasoning_effort="low"`, `max_tokens=1024`, `max_concurrency=4`, zero paid fallbacks, `TokenmaxxClient` asserting `response.model` on every call): **`164/164` records ok, `436` API calls, `4` transient retries, `1,670.7s` wall time, `696,645` prompt tokens, `83,216` completion tokens, `49,022` reasoning tokens**.

Corpus per arm (`38` sessions, `50` turns):
- `24` single-turn work requests (`12` model-invocable skills × EN/KO, paraphrased to avoid quoting skill trigger lines).
- `8` single-turn everyday chat/simple Q&A requests (`4` EN, `4` KO; expected skills `[]`).
- `6` multi-turn sessions (`3` EN, `3` KO; turn 1 greeting, turn 2 work request for `catchup`, `readback`, or `crossthink`, turn 3 short thanks).
- Plus `6` index-gated `dmi_hidden` probes (`migration`, `tdd`, `typescript` × EN/KO) run on `no_note` and `current_note` (`12` extra records).

Arms:
1. `no_note`: no `[LINA skills]` note; `skills_list` and `skill_view` tools still available.
2. `current_note`: exact `skills::note` wording (`"even partly"`), all `29` model-invocable skills truncated to 60 chars, turn 1 only.
3. `shortlist_bm25`: lexical BM25 top-3 over the `29` model-invocable skills (full description), skipping everyday chat, at most once per session, placed at the end of the turn.
4. `shortlist_oracle_upper`: diagnostic upper bound placing the expected skill plus 2 BM25/alphabetical distractors once per session on work turns only (explicitly oracle-assisted).

| Arm | Work EN (single) | Work KO (single) | Work Multi (EN / KO) | Combined Work Hit | Missed Needed Skills | Real Wrong-Skill Loads | Chat Unused Loads (single / multi) | Turn-0 Chat Avg Prompt Tok | Single Work Avg Prompt Tok | Multi Session Avg Prompt Tok |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `no_note` | 8/12 | 8/12 | 0/3 / 1/3 | 17/30 (56.7%) | 13/30 (43.3%) | 0 | 0/8 / 0/12 | 923.1 | 4,215.1 | 4,957.5 |
| **`current_note`** | **12/12** | **12/12** | **3/3 / 2/3** | **29/30 (96.7%)** | **1/30 (3.3%)** | **3** | **0/8 / 0/12** | **1,482.5** | **5,719.1** | **7,303.7** |
| `shortlist_bm25` | 12/12 | 10/12 | 3/3 / 0/3 | 25/30 (83.3%) | 5/30 (16.7%) | 2 | 0/8 / 0/12 | 927.1 | 4,693.0 | 4,983.7 |
| `shortlist_oracle_upper` | 12/12 | 11/12 | 3/3 / 3/3 | 29/30 (96.7%) | 1/30 (3.3%) | 4 | 0/8 / 0/12 | 923.8 | 4,433.3 | 8,343.2 |

Details:
- **Current-note miss:** only `multi_readback_ko#t1` (`viewed=[]`).
- **BM25 shortlist misses (5/5 Korean):** `work_demock_ko`, `work_mandela_ko`, `multi_catchup_ko#t1`, `multi_readback_ko#t1`, `multi_crossthink_ko#t1`. Multi-turn shortlist fired on `3/3` English sessions and `0/3` Korean sessions.
- **Real wrong-skill loads (valid invocable skill other than expected):**
  - `current_note` (3): `re0-style` on `work_debloat_en`, `debloat` on `work_re0-readme_en`, `ssotize-local` on `work_ssotize_en`.
  - `shortlist_bm25` (2): `factchk` and `sip` on `work_mandela_en`.
  - `shortlist_oracle_upper` (4): `factchk` on `work_mandela_en`, `aim` on `work_factchk_ko`, `debloat` and `aim` on `work_re0-style_en`.
- **Prompt cost of `current_note`:** single-call turn-0 chat averaged **`1,482.5` tokens** (`min 1,478`, `max 1,488`) vs **`923.1`** for `no_note` (`min 914`, `max 938`), i.e., **`+559.4` tokens once per conversation** (paid even on chat-only sessions). On multi-turn `shortlist_oracle_upper`, `t1` averaged `3.0` model calls (`4,895.5` tok) vs `2.17` (`3,784.5` tok) on `current_note` because the mock returned a 600-character preview and the model re-called `skill_view` and occasionally `skills_list`.

### Separate Finding: `disable-model-invocation: true` Probes

Across the 6 `dmi_hidden` probes (`migration`, `tdd`, `typescript` × EN/KO), none of the target skills (`figure-it-out`, `tdd`, `typescript-best-practices`) can resolve in conversations:

- `no_note`: `5/6` called `skills_list`, `1/6` called `skill_view("aim")` (`dmi_migration_ko`), `0/6` reached the hidden skill.
- `current_note`: `1/6` called `skills_list`, **`6/6` called `skill_view` on an unrelated visible skill** (`aim` ×5, `modelchk` ×1, `re0-style` ×1; 7 wrong loads across 6 probes), `0/6` reached the hidden skill.

This is a **visibility/gating gap** (78/107 skills hidden by `disable-model-invocation: true`, leaving `aim` as the broadest catch-all in the 29-skill note), not a turn-note channel problem.

## 4. `tokenmaxx` Artifacts Separated from Real Counts

| Arm (excluding `dmi_hidden`) | Undeclared phantom `read` calls | Invalid `skill_view` args (`""`, `"skills_list"`, `"read"`, `"lina"`, `"context-rebuild"`) | Duplicate calls to right skill |
| --- | ---: | ---: | ---: |
| `no_note` | 28 | 8 | 11 |
| `current_note` | 34 | 0 | 33 |
| `shortlist_bm25` | 31 | 3 | 23 |
| `shortlist_oracle_upper` | 29 | 1 | 37 |

Including the `12` `dmi_hidden` records adds `6` phantom `read` calls on `no_note` (`34`) and `12` on `current_note` (`46`). All phantom `read` and invalid `skill_view` calls were excluded from real wrong-skill load counts. Notably, `current_note` eliminated all `8` invalid `skill_view` arguments observed under `no_note`.

## 5. Limitations and When to Revisit

- **Synthetic corpus, single model:** measured on `hub/tokenmaxx/deepseek-v4.1-flash` with `n=30` paired work turns and `20` chat turns, not on historical owner sessions.
- **Truncated mock tool responses:** `measure_skills.py` returned a 600-character preview of `SKILL.md` across up to 2 tool rounds, which drove repeated `skill_view` calls to the right skill (`11`–`37` duplicates per arm) and inflated `shortlist_oracle_upper` multi-turn prompt tokens. Single-call turn-0 chat tokens are unaffected.
- **Small invocable index (29 of 107):** while `disable-model-invocation: true` keeps `78/107` skills out of `skills::resolve`, `current_note` costs `+559.4` tokens once per conversation. If a future change exposes all `107` skills (`8,737` chars) or adds Korean trigger metadata, re-measure before revisiting `#72`.
