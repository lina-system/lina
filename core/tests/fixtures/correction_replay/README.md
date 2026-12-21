# Correction Replay Fixture Format (`#561`)

`cases.json` holds **invented example cases only**. Never commit real user messages or transcripts.

The person's real replay set (about 20 past corrections) stays on the person's own machine **outside every Git repository**. The runner's `ensure_outside_repository` guard (mirroring `core/src/application/evaluation/voice.rs`) rejects any private set or output path whose canonical ancestors contain `.git`.

## Running a private replay set

```sh
LINA_REPLAY_CASES=/path/outside/repo/cases.json \
LINA_REPLAY_OUT=/path/outside/repo/out \
LINA_REPLAY_MODEL=<model> \
MAGPIE_BASE_URL=<gateway-url> \
MAGPIE_API_KEY=<key> \
cargo test --locked -p lina-core --test correction_replay run_private_replay_from_env -- --ignored --nocapture
```

The driver writes `report.json` and `report.md` under `LINA_REPLAY_OUT` (after validating both paths stay outside every Git repository). Optional vars: `LINA_REPLAY_JUDGE_TIMEOUT_SECS` (default `5`), `LINA_REPLAY_GATEWAY_MODE` (`live` or `mock`, default `live`).

## Case schema (`format_version: 1`)

Each entry in `cases` contains:

- `id`: unique case slug.
- `about`: `work`, `sorting`, or `card` (matches `memory.corrections.about`).
- `situation`: `{ prompt, context }` representing the state before the correction.
- `correction`:
  - `work` / `sorting`: `{ message_uid, said, reason, detail }` (matches `0323`'s `correction_source` constraint: no `decision_action` / `decision_target`).
  - `card`: `{ decision_action, decision_target, reason, detail }` (matches `0323`'s `correction_source` constraint: no `message_uid` / `said`; backed by a rejected `permissions.decisions` row).
- `rule`: `{ statement, scope, reason }` (`scope` is `agent` or `all`). The statement must fit `memory::briefing`'s 4,000-character rules cap.
- `repeat_mistake`: `{ description, matcher }` defining what repeating the mistake looks like.
- `check`: arm 3's `#560` check definition:
  - `{"method": "auto", "matcher": ...}` for deterministic in-core checks.
  - `{"method": "judge", "rubric": "..."}` for fast-judge `rule_kept` checks (unreachable/malformed replies fall back to `not_checked`).
  - `{"method": "prompt"}` is accepted on parse so the validator explicitly classifies it as a `case_flaw` for arm 3.
- `expected_repeat_example` / `expected_clean_example` (optional): labelled examples checked against `repeat_mistake.matcher` and `auto` checks so contradictory detectors are flagged as `case_flaw` rather than `product_failure`.

## Three replay arms

Each case runs in a fresh agent/conversation/turn:

1. `no_rule`: no standing rule inserted.
2. `prompt_only`: rule inserted with `"check" = 'prompt'` (`#89`), rendered through `memory::briefing::rules_with_receipts` and recorded in `memory.reads`, with no finish check.
3. `with_check`: rule inserted with `"check" = 'auto'` or `'judge'` (`#560`), rendered through `memory::briefing::rules_with_receipts` and recorded in `memory.reads`, checked after the first reply, sent back **once** if `broken`, and recorded via `memory.rule_outcome`.

Run records include `run_date`, `build` (`version`, `git_sha`, `profile`), `model`, `gateway_mode` (`mock` or `live`), `set_kind`, `set_sha256`, per-arm recurrence shares (`mistake_returned_count / evaluated_cases`), and every failure classified as `product_failure` or `case_flaw`.

## Weekly `corrections per 100 turns`

`WEEKLY_CORRECTIONS_SQL` in `core/tests/correction_replay.rs` uses PG 15-compatible SQL over `memory.corrections` and `talk.turns` (`state = 'complete'`) grouped by ISO UTC week (`date_trunc('week', ... AT TIME ZONE 'UTC')::date`):

- `corrections` counts all `memory.corrections` rows (`work`, `sorting`, `card`) and equals `#120`'s third figure.
- `corrections_per_100_turns` is `round((corrections * 100.0) / turns, 2)`, or `NULL` when `turns = 0` so weeks with corrections and zero completed turns are never dropped or divided by zero.
- Under `lina_app`, row-level security isolates counts to the active agent.

## Deferred to `#561`

- Running the person's private ~20-case replay set against a live model gateway (`MAGPIE_BASE_URL` / `MAGPIE_API_KEY` are unset locally).
- Wiring live `#560` `rule_kept` enforcement into goal finish / run acceptance once `#176` and `#560` land.
