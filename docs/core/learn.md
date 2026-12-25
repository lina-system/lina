# Learning

> Architecture: [Cognition engine (Moirai)](../ARCHITECTURE.md#cognition-engine-moirai)

## Learning review gate

The learning review gate prevents LINA from generalizing from a single case. What a learning review finds stays in Memory as data with its sources; nothing in the built-in library and nothing a model reads as instructions is created or edited at run time.

### Evidence intake and queueing

Candidate evidence is recorded in `learning.evidence` (scoped per agent via `lina_agent_rows`) from two triggers:

- **Goal end (`goal_end`):** when an open goal in `goals.goals` transitions to `done` or `stopped`, the `learning.on_goal_end` trigger collects the canonical sources cited in that goal's session (`memory.sources` and `memory.reads`) and its normalized subjects (referenced page slugs, goal area, or goal title). Opening a page references it and the passages its shown lines cite; when one of those lines goes, also by an edit of the Brain file, the goal leaves no evidence: none is recorded if it is still open, and what was recorded is removed if it has ended.
- **Extraction page change (`page_change`):** when background extraction (`core/src/memory/refine/extract.rs` and `reads.rs`) writes lines to a Brain page, it records the source session, canonical source key, changed page slug, and extracted fact summary.

A review is queued in `learning.review_queue` (at most one unsettled review per agent) **only** when unshown evidence (`shown_in_review_id IS NULL`), aggregated across all unshown rows belonging to each session, contains two sessions that satisfy all three independence conditions:

1. **Different sessions:** `session_id` values differ.
2. **Independent sources:** each session's combined source set includes at least one canonical source key the other session never cited.
3. **Non-overlapping subjects:** their combined normalized `subjects` sets are disjoint.

With only one session, or with sessions that share all sources or overlap in subjects, no review is queued.

### Rate limits

Before calling the model, `memory::learn::step_at` checks `learning.reviews` for previous reviews that actually reached the model (`reached_model = true`):

- **Cooldown:** at most one model-backed review in any 6-hour window (`COOLDOWN`). A second review within 6 hours waits until `latest_started_at + 6 hours`.
- **Rolling day cap:** at most four model-backed reviews in any rolling 24-hour window (`ROLLING_DAY`). A fifth start waits until the oldest of the four most recent model-backed reviews rolls past 24 hours.

Reviews that did not reach the model (`reached_model = false`, such as `deferred` with `insufficient_sessions`) do not count toward either limit.

### Bounded input and evidence deduplication

- Each review makes **one** one-shot model call without tools through `refine::ask` (`Magpie::complete`), recorded in `public.model_calls` under `purpose = 'learning_review'`.
- The user input is capped at **12,000 characters** (`MAX_INPUT_CHARS`), with the person's active fixed rules (`memory::briefing::rules`) placed first. Budget is reserved for both required independent-pair rows with bounded metadata; if both sides cannot fit, the review defers as `input_budget_exceeded` (`reached_model = false`) with zero model calls.
- Before releasing the claim transaction and calling the model, the review inserts its attempt row into `learning.reviews` (`reached_model = true`, `reason_code = 'in_progress'`, `finished_at = NULL`), records `attempt_review_id` on `learning.review_queue`, and stamps every included evidence row with `shown_in_review_id = <review_id>`. A database trigger (`learning.lock_shown_evidence`) prevents clearing or reassigning `shown_in_review_id`, so reserved evidence is never shown again. If the process restarts after the claim lease expires, recovery finalizes the unfinished attempt via `learning.finish_review` as `failed` / `interrupted` (preserving `evidence_withdrawn` if withdrawal already fired) while keeping the original `started_at` for cooldown and daily-cap enforcement.

### Recorded outcomes (`learning.reviews`)

Every review leaves an append-only row in `learning.reviews` (even when nothing was kept):

- `status`: `kept`, `refined`, `deferred`, or `failed`.
- `reason_code`: machine-readable reason such as `pattern_kept`, `pattern_refined`, `no_reusable_pattern`, `insufficient_sessions`, `input_budget_exceeded`, `in_progress`, `interrupted`, `rules_changed`, `evidence_withdrawn`, `model_error`, or `invalid_response`.
- `evidence`: JSON array snapshot of the evidence rows shown to the review.
- `rationale`: plain-text explanation of the outcome.
- `reached_model`: whether the review reached the model gateway.
- `rules_digest`: SHA-256 digest of the fixed rules used to build the prompt (if the person's fixed rules change while the model call is in flight, the review settles as `deferred` with `rules_changed`).
- `finding`: optional JSON summary of the persisted versioned finding, proposal, custom-skill offer, or knowledge refinement outcome.
- `started_at` / `finished_at`: timestamps for the review.

### Findings, proposals, offers, and Brain knowledge

- **Prompt rules:** deferring is the default, the person's fixed rules come first, and every cited id (`evidence`, `span`, `source`, `notebook`, or `finding`) must appear in the input. Outputs citing an unshown id are refused with `uncited_id`.
- **Versioned findings (`memory.findings`, `memory.finding_versions`, `memory.finding_version_spans`):** a kept finding cites at least two live spans from at least two distinct sources. Refinements require `base_version = current_version` (refused with `stale_version` otherwise) and keep the earlier version's summary in `previous_summary`.
- **Owner edits, selective revert, and withdrawal:** `memory.edit_finding_passage` writes a new owner-authored version. `memory.revert_finding_passage` reverts one passage against `current_version`, returning `conflict` if it overlaps a later edit and preserving unrelated owner edits otherwise. Deleting a source or span triggers `memory.withdraw_finding_spans`, scrubbing withdrawn passages from version rows, `previous_summary`, diffs (`memory.diff_finding_versions`), and restores (`memory.restore_finding_version`).
- **Quotes of a forgotten text (`memory.clean_quoting_findings`):** forgetting a message, kept channel message, source, or span compares its text with every finding of the same person, of every agent, whether or not the finding cites it. A passage that quotes the text is removed from every version, a quoting title becomes the start of the summary, a quoting key is replaced, and a review that is still running does not save its answer. A review record, proposal, or skill offer of a finding is withdrawn when it quotes the text itself; a review record also when the evidence stored in it does, and that evidence is removed. A row in `learning.evidence` that quotes the text without a link is deleted, so no later review is shown it. A review that is saving its answer, an owner's edit, revert, or restore, and a forget take turns. The finding text inside earlier `search` and `open` results is compared too, so the order of two forgets does not matter. A version left without a summary is no longer shown. The finding is withdrawn when fewer than two sources are left.
  - *With a link:* the finding cites the text, or its review was shown it. Three words in a row count, and so does a forgotten text of one or two words, unless all of the words are very common. A number or code of four or more characters counts as well, and so does a web address, also a site alone.
  - *Without a link:* only five words in a row, a whole web address or file path, a number of five or more digits, or a code that mixes letters and digits counts, because removed text cannot come back. A word with a short number or a year (`top-10`, `mid-2026`) is no such code.
  - *Addresses, numbers, dates:* in a run, a whole web address, a whole file path and a date without its time each count as one very common word. So a sentence with a date or a site is compared like any other, and a shared folder or day alone is no quote, nor a shared site without a link. Quotation marks and brackets, also curly and Korean ones, end an address. Neighbouring groups of digits with 9 to 15 digits together count, so a year beside a phone number hides nothing. A code with hyphens is the same as without them (`VK-60318`, `VK60318`). A date counts by itself only with a link; a compact date (`20261224`) never does.
  - A forgotten passage and the ones that overlap it are compared once, as one text.
  - The marks and the list of very common words are in `memory.quote_marks`. They are provisional.
- **Library proposals (`learning.proposals`):** at most one proposal per finding; a second review appends its evidence to the existing row. `branch_pr` proposals need no approval card; only a `public_issue` on a public repository asks under the `post_publish` approval floor (`goals::open_proposal_cards`).
- **Owner custom-skill offers (`learning.custom_skill_offers`):** data-only offers for the person to register; reviews never create or edit skills, `library/`, or the frozen prompt prefix.
- **Brain knowledge (`memory.apply_learned_knowledge`):** applies corroborated non-instruction facts directly to shared database-only Brain pages (`Refinements/<page_id>.md`, revertible in Forge history) with no draft or accept step, refusing owner files, marked person files, agent pages, and `owner`-grade lines.

### Delivering findings as data and retiring them

- **Single switch (on by default):** learned-finding delivery is enabled by default (`memory::learn::findings::delivery_enabled`, `DELIVERY_DEFAULT = true`) after passing the multi-session scenario check (`#157`). `LINA_LEARNED_FINDINGS=off` disables delivery; `"on"`, unset, or any other value keeps the default.
- **Marked data after the stable prefix:** when enabled, active unretired findings appear in a turn's opener notes (`say.notes`, never in `system_prompt` or instructions) inside one `<external-data>` quoted block (`TURN_FINDINGS_CAP = 2,000` chars, `TURN_FINDINGS_MAX = 5`), ranked by term match then recency, with every line prefixed `> `, fence tags escaped, and backing `span:<id>` / `source:<kind>:<sha>` listed. `search` returns matching findings inside its quoted `external` block, and `open` accepts `finding:<id>` or `finding:<id>@v<version>` returning only the quoted block with no raw `text`.
- **Citations and receipts (`memory.reads`):** the quoted block note instructs models relying on a finding to cite `[finding:<id>@v<version>]` with its source. Every delivered finding records a row in `memory.reads` (`via = 'briefing' | 'search' | 'open'`, `finding_id`, `finding_version`, frozen `finding_spans`) under the caller's agent and holder RLS, deleted when any backing source message or span is forgotten.
- **Owner retirement:** `rule` `action: "end"` (via `memory.retire_finding`) retires an active finding on a live owner message (`status = 'retired'`, `retired_at`, `retired_by_uid`), withdraws linked proposals (retracting approval-floor cards) and custom-skill offers, and hides the finding from turn notes, `search`, `open`, `rule list`, and review summaries. `memory.save_finding`, `edit_finding_passage`, `revert_finding_passage`, `restore_finding_version`, `learning.upsert_proposal`, and `learning.offer_custom_skill` all refuse retired findings so they are neither listed nor proposed again.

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
