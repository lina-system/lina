# Learning review gate

> Architecture: [Core domains](../../ARCHITECTURE.md#core-domains)

The learning review gate prevents LINA from generalizing from a single case. What a learning review finds stays in Memory as data with its sources; nothing in the built-in library and nothing a model reads as instructions is created or edited at run time.

## Evidence intake and queueing

Candidate evidence is recorded in `learning.evidence` (scoped per agent via `lina_agent_rows`) from two triggers:

- **Goal end (`goal_end`):** when an open goal in `goals.goals` transitions to `done` or `stopped`, the `learning.on_goal_end` trigger collects the canonical sources cited in that goal's session (`memory.sources` and `memory.reads`) and its normalized subjects (referenced page slugs, goal area, or goal title).
- **Extraction page change (`page_change`):** when background extraction (`crates/lina-core/src/memory/refine/extract.rs` and `reads.rs`) writes lines to a Brain page, it records the source session, canonical source key, changed page slug, and extracted fact summary.

A review is queued in `learning.review_queue` (at most one unsettled review per agent) **only** when unshown evidence (`shown_in_review_id IS NULL`) contains two entries that satisfy all three independence conditions:

1. **Different sessions:** `session_id` values differ.
2. **Independent sources:** each session cites at least one canonical source key the other never cited.
3. **Non-overlapping subjects:** their normalized `subjects` arrays are disjoint (`NOT (a.subjects && b.subjects)`).

With only one session, or with sessions that share all sources or overlap in subjects, no review is queued.

## Rate limits

Before calling the model, `memory::learn::step_at` checks `learning.reviews` for previous reviews that actually reached the model (`reached_model = true`):

- **Cooldown:** at most one model-backed review in any 6-hour window (`COOLDOWN`). A second review within 6 hours waits until `latest_started_at + 6 hours`.
- **Rolling day cap:** at most four model-backed reviews in any rolling 24-hour window (`ROLLING_DAY`). A fifth start waits until the oldest of the four most recent model-backed reviews rolls past 24 hours.

Reviews that did not reach the model (`reached_model = false`, such as `deferred` with `insufficient_sessions`) do not count toward either limit.

## Bounded input and evidence deduplication

- Each review makes **one** one-shot model call without tools through `refine::ask` (`Magpie::complete`), recorded in `public.model_calls` under `purpose = 'learning_review'`.
- The user input is capped at **12,000 characters** (`MAX_INPUT_CHARS`), with the person's active fixed rules (`memory::briefing::rules`) placed first.
- Evidence rows included in the review input are stamped with `shown_in_review_id = <review_id>` when the review settles. A database trigger (`learning.lock_shown_evidence`) prevents clearing or reassigning `shown_in_review_id`, so evidence shown to a review is never shown again.

## Recorded outcomes (`learning.reviews`)

Every review leaves an append-only row in `learning.reviews` (even when nothing was kept):

- `status`: `kept`, `refined`, `deferred`, or `failed`.
- `reason_code`: machine-readable reason such as `pattern_kept`, `pattern_refined`, `no_reusable_pattern`, `insufficient_sessions`, `rules_changed`, `model_error`, or `invalid_response`.
- `evidence`: JSON array snapshot of the evidence rows shown to the review.
- `rationale`: plain-text explanation of the outcome.
- `reached_model`: whether the review reached the model gateway.
- `rules_digest`: SHA-256 digest of the fixed rules used to build the prompt (if the person's fixed rules change while the model call is in flight, the review settles as `deferred` with `rules_changed`).
- `finding`: optional JSON object carrying a candidate pattern for downstream persistence and library proposals.
- `started_at` / `finished_at`: timestamps for the review.
