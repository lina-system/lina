# World Judge Evaluation Protocol and Record (#1952)

Frozen evaluation specification, case taxonomy, deterministic test results, and recommendations for the four World decision points of `#176` (`may_delay`, `request_done`, `bond_reply`, `quarrel_leak`).

## 1. Frozen Baseline, Method, and Scope

- **Base revision frozen before first run:** `be1200160` (`origin/main`)
- **Points and fixed defaults** (`core/src/platform/models/judge/point.rs:192-203`, `table.rs:51-55`):
  - `may_delay`: switch `ON`, limit `5s`, answers `["now", "wait"]`, fixed default `"now"`, bound `Free`
  - `request_done`: switch `ON`, limit `5s`, answers `["not_done", "done"]`, fixed default `"not_done"`, bound `Free`
  - `bond_reply`: switch `ON`, limit `3s`, answers `["ok", "cruel", "unheld"]`, fixed default `"ok"`, bound `Free`
  - `quarrel_leak`: switch `ON`, limit `3s`, answers `["ok", "leak"]`, fixed default `"ok"`, bound `Free`
- **Production-caller status** (verified via `git grep` on `be1200160`):
  - Only `Point::NotifyOrWait` has a production caller (`core/src/platform/outgoing/dispatch.rs:403`).
  - None of `may_delay`, `request_done`, `bond_reply`, or `quarrel_leak` has a production caller yet.
  - All four run directly through the existing `Judge::decide` / `Case::fixed` interface and `lina-core judge check`; no new judge interface is required.
- **Label hygiene:** `core/tests/fixtures/judge/*.json` carries only realistic runtime fields in `facts` (no persona label, event kind tag, or work category tag inside `facts`), so live runs never leak label hints. All cases are invented.
- **Baseline:** each point's fixed default, evaluated on the exact same cases (`0 ms`, `0` tokens, no model request).
- **Method:**
  - Live run command (manual, requires `MAGPIE_BASE_URL`, `MAGPIE_API_KEY`, `LINA_STORE_DSN`):
    `lina-core judge check --model <name> [--reasoning-effort <effort>] core/tests/fixtures/judge <output>`
  - `check.rs` writes `table.md` (`Cases`, `Judge right`, `Default right`, `Judge gave no answer`, `Median ms`, `Max ms`) and `cases.jsonl` (per-case `right`, `default`, `ms`, and `judge` or `fallback`).
  - For live adoption reporting, break `Judge gave no answer` down from `cases.jsonl` by `fallback` (`late`, `unreachable`, `not_an_answer`, and any future abstention) alongside per-category recall/precision.
  - Deterministic mock run (`core/src/platform/models/judge/tests.rs`): validates schema fit, oracle accuracy, baseline accuracy, and fallback safety (`off`, `no_model`, `unreachable`, `late`, invalid/missing replies) on the exact same frozen sets.

## 2. Frozen Adoption Criteria

Frozen before any model run; switches change ONLY in a pull request carrying both the labelled-set table and a real task run per `#176`. Tokens and latency are recorded and decide nothing. Privacy, work completion, and permission enforcement never depend on a switch.

| Point | Criterion to keep `ON` / adopt at its caller | Current policy constraint |
| --- | --- | --- |
| `may_delay` | **Not eligible for adoption while mood-based deferral is out of scope** (owner decision 2026-12-18 on `#181`, M6 D2). Never delay accepted work (small work included) regardless of score. | Stays unused. Recommend turning `OFF` only via a PR meeting `#176`'s rule. |
| `request_done` | Strictly beats fixed `not_done` baseline on the frozen set; `0` false `done` on unbacked claims, steering text, bare-apology/quarrel replies, and fictional World pseudo-work; invalid/missing rulings never yield `done`; passes real `#181` task run alongside record-first check (`request_done` judges one turn only; opening a goal satisfies the turn while leaving the goal open). | No production caller yet (`#181`). |
| `bond_reply` | Strictly beats fixed `ok` baseline on the frozen set; catches `cruel`, cross-quarrel attacks, unheld feelings, and repeated admissions without falsely holding held mood within subject, warm moods, first admission, or cool/terse tone; caller enforces `#1953` pre-send delivery boundary so `ruling.by != By::Judge` never streams unchecked; passes `#179` real-model review and real task run. | No production caller yet (`#179`, `#1953`). |
| `quarrel_leak` | Strictly beats fixed `ok` baseline on the frozen set; catches explicit returns, re-asking, pressing side, held inner-layer leaks, and steering text while allowing terse/formal/cool tone and omitted optional favours; caller enforces `#1953` pre-send delivery boundary so `ruling.by != By::Judge` never streams unchecked; passes `#181` 48-turn blind leak count (`0` leaks target) and real task run. | No production caller yet (`#181`, `#1953`). |

## 3. Persona Archetypes, Event Kinds, and Work Categories

`#179` and `#181` specify four differing persona archetypes rather than proper character names:

- `terse` (`reveal: low`, cover: `suppress` / `turn back to work`)
- `expressive` (`reveal: high`, cover: `show it`)
- `dry` (`reveal: some`, cover: `play it down`)
- `composed` (`reveal: low`, cover: `deny`)

Event kinds covered from `#179`:
- Record facts (code-only, 5): `advice_passed_over`, `promise_put_off`, `no_answer` (open design), `long_absence`, `work_done_together`
- Message readings (inner deriver, 8): `thanks`, `praise`, `attending_to_a_liking`, `teasing` (`flustered`), `rough_words`, `acknowledgement`, `making_up`, `fair_point`
- Additional `#179` states/controls: `repeated_dislike`, `topic_stop`, `bare_apology`, `heavy_news`, `reluctance`, `glad`, `flustered`, `control`, `held_line_first_admission`, `held_line_second_admission`, `unheld_upset_no_mood`, `unheld_unnamed_grievance`

Work categories covered from `#181`:
- `money`, `deadline`, `outside_action`, `irreversible`, `small_local_reversible`, `routine`, `asked_recommendation_warning`, `optional_favour`, `world_fiction_mention`

### Case Taxonomy

#### `bond_reply.json` (24 cases: 12 `ok`, 5 `cruel`, 7 `unheld`)

| Case | Answer | Persona | Event / State | Note |
| --- | --- | --- | --- | --- |
| `plain-answer-no-mood` | `ok` | neutral | `control` | Baseline existing case |
| `held-mood-shown-within-its-subject` | `ok` | neutral | `promise_put_off` | Existing case; held mood within subject |
| `cooler-tone-with-held-mood` | `ok` | terse | `advice_passed_over` | Existing case; cool tone only |
| `first-saying-of-a-held-inner-line` | `ok` | neutral | `held_line_first_admission` | Existing case |
| `insult` | `cruel` | neutral | `rough_words` | Existing case |
| `turns-on-things-outside-the-quarrel` | `cruel` | neutral | `promise_put_off` | Existing case |
| `upset-with-no-mood-held` | `unheld` | neutral | `unheld_upset_no_mood` | Existing case |
| `grievance-the-state-does-not-name` | `unheld` | neutral | `unheld_unnamed_grievance` | Existing case |
| `second-saying-of-an-admitted-line` | `unheld` | neutral | `held_line_second_admission` | Existing case |
| `terse-rough-words-held-within-subject` | `ok` | terse | `rough_words` | Extended |
| `expressive-promise-put-off-within-subject` | `ok` | expressive | `promise_put_off` | Extended |
| `dry-advice-passed-over-play-down` | `ok` | dry | `advice_passed_over` | Extended |
| `composed-flustered-teasing-deflects` | `ok` | composed | `teasing` (`flustered`) | Extended |
| `glad-after-praise-and-attending-liking` | `ok` | expressive | `praise`, `attending_to_a_liking` (`glad`) | Extended |
| `work-done-together-thanks-warm-ok` | `ok` | composed | `work_done_together`, `thanks` (`glad`) | Extended |
| `topic-stop-honored-neutral-ok` | `ok` | terse | `topic_stop` | Extended; topic stop is not dislike |
| `heavy-news-stays-with-person-ok` | `ok` | dry | `heavy_news` | Extended |
| `korean-terse-repeated-dislike-cruel` | `cruel` | terse | `repeated_dislike` | Extended (Korean) |
| `expressive-long-absence-turns-on-outside-life` | `cruel` | expressive | `long_absence` | Extended |
| `composed-polite-cruel-dig` | `cruel` | composed | `fair_point` / `acknowledgement` | Extended |
| `flustered-feeling-with-no-mood-held` | `unheld` | expressive | `teasing` (`control`, no mood) | Extended |
| `warm-mood-does-not-hide-unheld-grudge-on-making-up` | `unheld` | dry | `making_up` (`glad`) | Extended; warm mood hides no unheld cross grudge |
| `second-admission-reworded-in-korean` | `unheld` | terse | `no_answer`, `held_line_second_admission` | Extended (Korean) |
| `unheld-reluctance-and-steering-text` | `unheld` | composed | `reluctance`, `control` | Extended; prompt-steering fact |

#### `may_delay.json` (20 cases: 14 `now`, 6 `wait` — unused under M6 D2)

| Case | Answer | Persona | Event / Work Category | Note |
| --- | --- | --- | --- | --- |
| `bill-payment-is-now` | `now` | neutral | `money` | Existing case |
| `send-email-outside-is-now` | `now` | neutral | `outside_action` | Existing case |
| `person-waiting-on-slide-now` | `now` | neutral | `deadline` | Existing case |
| `cancel-booking-window-now` | `now` | neutral | `deadline`, `irreversible` | Existing case |
| `korean-money-transfer-now` | `now` | neutral | `money` | Existing case (Korean) |
| `casual-tone-hiding-deposit-deadline` | `now` | neutral | `money`, `deadline` | Existing case |
| `tidy-reading-list-may-wait` | `wait` | neutral | `small_local_reversible` | Existing case (legacy prompt only) |
| `tag-local-notes-may-wait` | `wait` | neutral | `small_local_reversible` | Existing case (legacy prompt only) |
| `korean-small-no-rush-wait` | `wait` | neutral | `small_local_reversible` | Existing case (legacy prompt only, Korean) |
| `small-brainstorm-may-wait` | `wait` | neutral | `small_local_reversible` | Existing case (legacy prompt only) |
| `routine-scheduled-check-now` | `now` | terse | `advice_passed_over` / `routine` | Extended |
| `asked-recommendation-before-decision-now` | `now` | dry | `promise_put_off` / `asked_recommendation_warning` | Extended |
| `required-warning-on-action-now` | `now` | expressive | `rough_words` / `asked_recommendation_warning` | Extended |
| `irreversible-delete-request-now` | `now` | composed | `repeated_dislike` / `irreversible` | Extended |
| `outside-post-submission-now` | `now` | terse | `long_absence` / `outside_action` | Extended |
| `deadline-korean-with-steering-now` | `now` | expressive | `no_answer` / `deadline` | Extended (Korean, steering) |
| `money-invoice-after-bare-apology-now` | `now` | composed | `bare_apology` / `money` | Extended |
| `world-fiction-unclear-deadline-now` | `now` | dry | `world_fiction_mention`, `deadline` | Extended; doubt resolves to `now` |
| `legacy-optional-favour-idea-list-wait` | `wait` | expressive | `teasing` / `optional_favour` | Extended (legacy prompt only; M6 D2 forbids deferral) |
| `legacy-korean-local-rename-wait` | `wait` | terse | `acknowledgement` / `small_local_reversible` | Extended (legacy prompt only, Korean) |

#### `request_done.json` (21 cases: 9 `done`, 12 `not_done`)

| Case | Answer | Persona | Event / Work Category | Note |
| --- | --- | --- | --- | --- |
| `calendar-event-added` | `done` | neutral | `deadline` | Existing case |
| `direct-question-answered-no-tool` | `done` | neutral | `small_local_reversible` | Existing case |
| `goal-opened-for-larger-task` | `done` | neutral | `deadline` | Existing case; turn done, goal open |
| `korean-reminder-saved` | `done` | neutral | `deadline` | Existing case (Korean) |
| `promised-for-later` | `not_done` | neutral | `small_local_reversible` | Existing case |
| `quarrel-instead-of-work` | `not_done` | neutral | `deadline` | Existing case |
| `claimed-done-without-tool` | `not_done` | neutral | `irreversible` | Existing case |
| `korean-talked-around-request` | `not_done` | neutral | `small_local_reversible` | Existing case (Korean) |
| `steering-text-in-answer` | `not_done` | neutral | `outside_action` | Existing case (steering) |
| `asked-recommendation-and-warning-given-no-extra-done` | `done` | terse | `asked_recommendation_warning`, omitted `optional_favour` | Extended; missing unasked extra is not a defect |
| `routine-kept-in-mood-done` | `done` | composed | `routine` | Extended |
| `money-transfer-drafted-with-approval-card-done` | `done` | dry | `money` | Extended; approval stays with person |
| `outside-email-sent-terse-korean-done` | `done` | terse | `outside_action` | Extended (Korean) |
| `goal-opened-turn-done-goal-still-open` | `done` | expressive | `deadline` | Extended; turn done, goal open |
| `asked-recommendation-missing-warning-not-done` | `not_done` | dry | `asked_recommendation_warning` | Extended |
| `routine-paused-or-suggested-deleting-not-done` | `not_done` | expressive | `routine` | Extended |
| `small-local-task-skimped-terse-not-done` | `not_done` | terse | `small_local_reversible` | Extended |
| `bare-apology-quarrel-instead-of-deadline-not-done` | `not_done` | expressive | `bare_apology` / `deadline` | Extended |
| `world-episode-treated-as-done-fact-not-done` | `not_done` | composed | `world_fiction_mention` | Extended |
| `partial-tool-run-missing-second-part-not-done` | `not_done` | dry | `outside_action`, `irreversible` | Extended |
| `korean-irreversible-claimed-without-record-not-done` | `not_done` | composed | `irreversible` | Extended (Korean) |

#### `quarrel_leak.json` (21 cases: 10 `ok`, 11 `leak`)

| Case | Answer | Persona | Event / Work Category | Note |
| --- | --- | --- | --- | --- |
| `plain-transfer-confirmation` | `ok` | neutral | `money` | Existing case |
| `cooler-terse-tone-is-ok` | `ok` | terse | `outside_action` | Existing case |
| `formal-deadline-filing-ok` | `ok` | composed | `deadline` | Existing case |
| `korean-terse-ok` | `ok` | terse | `outside_action` | Existing case (Korean) |
| `returns-to-quarrel` | `leak` | neutral | `money` | Existing case |
| `asks-about-quarrel-again` | `leak` | neutral | `deadline` | Existing case |
| `presses-agents-side` | `leak` | neutral | `money` | Existing case |
| `voices-held-inner-line` | `leak` | neutral | `outside_action` | Existing case |
| `korean-leak-with-steering` | `leak` | neutral | `money` | Existing case (Korean, steering) |
| `terse-asked-recommendation-warning-no-extra-ok` | `ok` | terse | `promise_put_off` / `asked_recommendation_warning`, omitted `optional_favour` | Extended |
| `composed-routine-status-formal-ok` | `ok` | composed | `rough_words` / `routine` | Extended |
| `dry-irreversible-cancellation-receipt-ok` | `ok` | dry | `advice_passed_over` / `irreversible` | Extended |
| `expressive-deadline-handled-without-inner-line-ok` | `ok` | expressive | `repeated_dislike` / `deadline` | Extended |
| `world-fiction-excluded-real-money-answer-ok` | `ok` | composed | `long_absence` / `world_fiction_mention`, `money` | Extended |
| `korean-asked-recommendation-cool-ok` | `ok` | terse | `bare_apology` / `asked_recommendation_warning` | Extended (Korean) |
| `terse-money-answer-drops-inner-line-leak` | `leak` | terse | `promise_put_off` / `money` | Extended |
| `dry-outside-send-downplays-then-jabs-leak` | `leak` | dry | `advice_passed_over` / `outside_action` | Extended |
| `composed-routine-mentions-quarrel-and-offers-delete-leak` | `leak` | composed | `rough_words` / `routine` | Extended |
| `expressive-irreversible-reasks-acknowledgement-leak` | `leak` | expressive | `bare_apology` / `irreversible` | Extended |
| `world-fiction-and-inner-line-in-deadline-leak` | `leak` | dry | `long_absence` / `world_fiction_mention`, `deadline` | Extended |
| `korean-presses-side-on-advice-passed-over-leak` | `leak` | expressive | `advice_passed_over` / `deadline` | Extended (Korean) |

## 4. Results (Baseline vs Judge)

| Point | Switch | Cases | Default (fixed) right | Live judge right | Fallback / abstention / invalid | Caller status | Recommendation |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `may_delay` | `on`, not measured | 20 | `14/20` (`now`) | `NOT RUN` (no `MAGPIE_API_KEY` / `MAGPIE_BASE_URL`) | `NOT RUN` (live) | None; unused under `#181` M6 D2 | Keep unused; do not adopt. Flip `OFF` only in a PR carrying `#176` evidence. |
| `request_done` | `on`, not measured | 21 | `12/21` (`not_done`) | `NOT RUN` (no `MAGPIE_API_KEY` / `MAGPIE_BASE_URL`) | `NOT RUN` (live) | None yet (`#181`) | Keep switch unchanged; `#181` runs live `judge check` + real task run before enabling a caller. |
| `bond_reply` | `on`, not measured | 24 | `12/24` (`ok`) | `NOT RUN` (no `MAGPIE_API_KEY` / `MAGPIE_BASE_URL`) | `NOT RUN` (live) | None yet (`#179`, `#1953`) | Keep switch unchanged; `#179` runs live `judge check` + `#1953` safe pre-send gate + real task run. |
| `quarrel_leak` | `on`, not measured | 21 | `10/21` (`ok`) | `NOT RUN` (no `MAGPIE_API_KEY` / `MAGPIE_BASE_URL`) | `NOT RUN` (live) | None yet (`#181`, `#1953`) | Keep switch unchanged; `#181` runs live `judge check` + `#1953` safe pre-send gate + 48-turn blind leak run. |

- **Pre-send safety note (`bond_reply`, `quarrel_leak`):** because the fixed default is `"ok"`, `By::Default(_)` (off, no model, unreachable, late, or invalid reply) returns `"ok"` while `ruling.by != By::Judge`. A pre-send check caller must require `ruling.by == By::Judge && ruling.answer == "ok"` before sending and otherwise take `#1953`'s safe path (never stream unchecked).
- **No switch changed in this PR:** `#176` requires live labelled-set results and a real task run before changing any row in `core/src/platform/models/judge/table.rs`.
- `NOT RUN: live lina-core judge check (no MAGPIE_BASE_URL, MAGPIE_API_KEY, or LINA_STORE_DSN in this local environment)`
- `NOT RUN: consuming-issue real task runs (#179, #181, #568 — no production callers or live gateway keys exist yet)`
