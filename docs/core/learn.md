# Learning

> Architecture: [Cognition engine (Moirai)](../ARCHITECTURE.md#cognition-engine-moirai)

## Learning review gate

The learning review gate prevents LINA from generalizing from a single case. What a learning review finds stays in Memory as data with its sources; nothing in the built-in library and nothing a model reads as instructions is created or edited at run time.

### Evidence intake and queueing

Candidate evidence is recorded in `learning.evidence` (scoped per agent via `lina_agent_rows`) from two triggers:

- **Goal end (`goal_end`):** when an open goal in `goals.goals` transitions to `done` or `stopped`, the `learning.on_goal_end` trigger collects the canonical sources cited in that goal's session (`memory.sources` and `memory.reads`) and its normalized subjects (referenced page slugs, goal area, or goal title).
- **Extraction page change (`page_change`):** when background extraction (`crates/lina-core/src/memory/refine/extract.rs` and `reads.rs`) writes lines to a Brain page, it records the source session, canonical source key, changed page slug, and extracted fact summary.

A review is queued in `learning.review_queue` (at most one unsettled review per agent) **only** when unshown evidence (`shown_in_review_id IS NULL`) contains two entries that satisfy all three independence conditions:

1. **Different sessions:** `session_id` values differ.
2. **Independent sources:** each session cites at least one canonical source key the other never cited.
3. **Non-overlapping subjects:** their normalized `subjects` arrays are disjoint (`NOT (a.subjects && b.subjects)`).

With only one session, or with sessions that share all sources or overlap in subjects, no review is queued.

### Rate limits

Before calling the model, `memory::learn::step_at` checks `learning.reviews` for previous reviews that actually reached the model (`reached_model = true`):

- **Cooldown:** at most one model-backed review in any 6-hour window (`COOLDOWN`). A second review within 6 hours waits until `latest_started_at + 6 hours`.
- **Rolling day cap:** at most four model-backed reviews in any rolling 24-hour window (`ROLLING_DAY`). A fifth start waits until the oldest of the four most recent model-backed reviews rolls past 24 hours.

Reviews that did not reach the model (`reached_model = false`, such as `deferred` with `insufficient_sessions`) do not count toward either limit.

### Bounded input and evidence deduplication

- Each review makes **one** one-shot model call without tools through `refine::ask` (`Magpie::complete`), recorded in `public.model_calls` under `purpose = 'learning_review'`.
- The user input is capped at **12,000 characters** (`MAX_INPUT_CHARS`), with the person's active fixed rules (`memory::briefing::rules`) placed first.
- Evidence rows included in the review input are stamped with `shown_in_review_id = <review_id>` when the review settles. A database trigger (`learning.lock_shown_evidence`) prevents clearing or reassigning `shown_in_review_id`, so evidence shown to a review is never shown again.

### Recorded outcomes (`learning.reviews`)

Every review leaves an append-only row in `learning.reviews` (even when nothing was kept):

- `status`: `kept`, `refined`, `deferred`, or `failed`.
- `reason_code`: machine-readable reason such as `pattern_kept`, `pattern_refined`, `no_reusable_pattern`, `insufficient_sessions`, `rules_changed`, `model_error`, or `invalid_response`.
- `evidence`: JSON array snapshot of the evidence rows shown to the review.
- `rationale`: plain-text explanation of the outcome.
- `reached_model`: whether the review reached the model gateway.
- `rules_digest`: SHA-256 digest of the fixed rules used to build the prompt (if the person's fixed rules change while the model call is in flight, the review settles as `deferred` with `rules_changed`).
- `finding`: optional JSON object carrying a candidate pattern for downstream persistence and library proposals.
- `started_at` / `finished_at`: timestamps for the review.

## The lab notebook

An agent uses `notebook` to record a prediction before it tests an idea. Each entry belongs to one agent. The agent can search by part of the idea. Opening the same idea again returns its entry. Case, Unicode normalization and repeated spaces do not distinguish ideas. The prediction stays fixed.

A try records the method, turn and time. The agent supplies one measured line from a source it read in that turn after opening the entry. The notebook finds the whole line and keeps a span of the source. For example, a prediction of `Missing dates: 1` does not match `Missing dates: 10`.

The person can ask the agent to drop or reopen an entry in conversation. After a drop, another try requires a reason that explains what changed. Only a matching result after the last drop can support `kept`.

### Read an entry

`GET /agents/{agent}/notebook` lists entries in reverse order of opening. `GET /agents/{agent}/notebook/{id}` returns an entry and its tries in time order. The [talk API](../../contracts/openapi/talk.yaml) defines both responses.

`memory.notebook_evidence` checks ownership, the turn and both source and span digests on each read. The measured line comes from that span. A missing or invalid span removes the try from the response. Forgetting a source also clears the method and retry reason. An entry with no remaining match loses its kept verdict.

### Evidence for learning

A kept entry is evidence for review. A review can join `memory.notebook_entries.id` to `memory.notebook_evidence.entry_id` in the agent's scope. Only rows with `verdict = 'kept'` and `matches` qualify. The turn identifies the session. The source and span identify the original passage. Recheck them before using the evidence.

The review decides whether independent sessions on distinct subjects support a finding in Memory. Only a certified library change can alter how agents work. The notebook writes no finding, skill, library file or fixed rule.
