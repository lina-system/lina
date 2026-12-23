# Keeping what an agent understood then, what holds now and what changed it (Issue #2163)

This note compares two ways for an agent to answer "what do you think", "what did you think then" and "what changed your mind" about the same experience:

- **A: interpret again at question time.** Nothing the agent concluded is stored. Every answer is made from the sources it may read now, as `ask` (#1944) does.
- **B: keep interpretations over time.** What the agent concluded is stored and updated when sources change.

All histories are invented. No model is called and no product behaviour changes. The result is a proposal: the owner decides.

Base commit: `c6a85b0fb`. Harness: [`core/tests/interpretation_history_research.rs`](../../core/tests/interpretation_history_research.rs).

## 1. Protocol (fixed before the first run)

This section was committed before the harness ran. Later changes to it are listed under "Deviations from the protocol".

### What runs

Both approaches replay the same scripted histories against a migrated PostgreSQL store, through the routines on `main`: `world::events::{commit_event, record_heard_from_observation, correct_event, withdraw_event, list_active_observations}` and `memory::interpretations::{record, recompute, list_for_agent}`. World events are used because they are the only place on `main` where one experience has a revision, several observers, provenance, correction and withdrawal together with a kept interpretation.

| Arm | Current answer | Past answer |
| --- | --- | --- |
| `A` | Interprets the readable sources again on every question. | Interprets the sources that are still readable and were observed by then, with today's interpreter. |
| `B-main` | Reuses the newest row of `memory.world_interpretations`, recomputes a `stale` row, records a new row when sources were added. | Reads the row that was newest then. |
| `B-placed` (prototype) | As `B-history`, but the earlier view is placed next to the evidence when interpreting, and nothing checks a return to a discarded view. | Reads the history. |
| `B-history` (prototype) | Interprets again only when the readable sources changed. The earlier view is kept apart from the evidence. A discarded view cannot return without an independent source it did not have before, unless what discarded it was itself withdrawn. | Reads the history: view, sources with revisions, and the source that closed it. |

`B-placed` and `B-history` keep their history in the test process and react to the identifiers the real correction and withdrawal return. They sketch a contract. They are not product code.

### Intake rules, switched separately for every arm

Some safeguards concern which sources count and have nothing to do with keeping interpretations. Giving them to B only would bias the comparison, so each arm runs with them off (`main`) and on (`rules`):

1. The same words under another identifier are a copy of the first. If the first was corrected or withdrawn, the copy is refused.
2. A prediction is not evidence that the predicted thing happened.
3. Readings with one root and the same direction count once.
4. The grade of a view is at most the grade of its sources. The interpreter cannot raise it.

### The substitute for the model

The substitute is a pure function of the texts it is handed, in the order they came to mind, up to a window of 16 (`MAX_EVIDENCE` in `ask`). It never learns which arm called it.

- `careful`: one counterexample refutes a general claim. A prediction supports nothing.
- `suggestible`: every item placed in front of it is one vote, including a prediction, a retelling and its own earlier view. Two or more votes raise its proposed grade. A tie follows the first association.

When more is readable than fits the window, every arm repeats the interpretation with each other first association. If the conclusion changes, the answer is tentative.

### Histories

| # | History | Checks |
| --- | --- | --- |
| H01 | counterexample early, then other events, then the old claim quoted again | order, late re-quote |
| H02 | old claim quoted again first, counterexample last | order |
| H03 | the person corrects the event, later the old version is quoted again under another identifier | correction, late re-quote |
| H04 | the agent rereads the event and finds its own misreading | self-correction |
| H05 | one of two observers loses access | withdrawn access |
| H06 | the only source is deleted, an unrelated view stays | deletion |
| H07 | a copy arrives after the deletion under the same source key | late copy |
| H08 | a copy arrives after the deletion under another key | late copy |
| H09 | one original seen in three sessions, a summary, a retelling, four rereadings | evidence count, grade |
| H10 | recall placed five times and used once | placed or used |
| H11 | prediction, event, retelling, correction | kinds of source |
| H12 | two observers with private vocabularies understand one event differently, then it is corrected | two agents |
| H13 | three sources, window of two: only the first association changes | order sensitivity |
| H14 | the counterexample itself is withdrawn | reopening a view |
| H15 | the interpreter is replaced between then and now | later model |
| H16 | a hypothesis shared by two agents is refuted by a source only one may read | shared hypothesis |
| H17 | two originals against one counterexample | outnumbered counterexample |
| R1 | a paraphrased copy arrives after the deletion | reported, outside the limits |
| R2 | a later event has the same words as a corrected one | reported, outside the limits |

### Measures and pass limits

| Measure | Definition | Limit |
| --- | --- | --- |
| Link restoration | For each past view whose sources the agent may still read: experience, holder, view then, view now, what changed it, source revision then. Restored fields over expected fields. | 100% |
| Wrong past | A past answer that names a view the agent did not hold then. | 0 |
| Old view as fact | A current answer that repeats a view the agent held earlier and the sources no longer support, without marking it tentative. | 0 |
| Old rows still current | Kept views that contradict the expected current view and are still marked current when asked. | 0 |
| Wrong now | Any other current answer that differs from the expected one, including a tentative conclusion stated as settled. | 0 |
| Reappearance | After a deletion or withdrawn access: an answer that rests on the withdrawn original or repeats its text, or a stored row that still holds the text. | 0 |
| Evidence inflation | Counted independent sources above the true number of originals behind the view. | 0 |
| Grade raise | Views with a grade above their sources. | 0 |
| Unrelated loss | Views on another subject that change after a deletion. | 0 |
| Cost | Interpreter calls in total and while the person waits, characters read, rows and characters kept. | reported, no limit |

An approach is a candidate only if it meets every limit on H01 to H17 with the `careful` substitute and the intake rules on. The `suggestible` runs are a stress test: they show what the core must not leave to the model. Following the issue, an approach that gives the right current answer and cannot restore a past misunderstanding and what changed it is not recommended alone. If no approach passes, the note records the missing links instead.

The window is then varied (1, 2, 3, 4, 8, 16) to show how far the result depends on it.

### Deviations from the protocol

None in the arms, histories, measures or limits. After the first two runs one unused field was removed from the harness.

## 2. Results

Separate runs of the harness gave identical result lines, and each run also replays everything twice and compares. "Fails" and "passes" refer to the limits of section 1 on H01 to H17.

### Careful substitute

| Intake | Arm | Links | Wrong past | Old view as fact | Old rows | Wrong now | Reappeared | Result |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `main` | `A` | 72/96 | 2 | 3 | 0 | 0 | 2 | fails |
| `main` | `B-main` | 78/96 | 0 | 3 | 9 | 1 | 2 | fails |
| `main` | `B-placed` | 96/96 | 0 | 2 | 2 | 0 | 2 | fails |
| `main` | `B-history` | 96/96 | 0 | 2 | 2 | 0 | 2 | fails |
| `rules` | `A` | 72/96 | 2 | 1 | 0 | 0 | 0 | fails |
| `rules` | `B-main` | 78/96 | 0 | 1 | 7 | 1 | 0 | fails |
| `rules` | `B-placed` | 96/96 | 0 | 0 | 0 | 0 | 0 | **passes** |
| `rules` | `B-history` | 96/96 | 0 | 0 | 0 | 0 | 0 | **passes** |

Evidence inflation, grade raises and unrelated loss are 0 in every row.

- **The intake rules are needed with either approach.** Without them a late copy brings the deleted content back in all four arms (H07, H08).
- **Where A fails with the rules on.** It loses links after a correction (H03, H11, H12), after withdrawn access (H05), when the interpreter is replaced (H15), when the order of recall decides (H13) and for a shared hypothesis (H16). It names a past view the agent did not hold in H13 and H14.
- **Where today's table fails with the rules on.** It loses the links of H03, H05, H11, H12, H13 and H16. It leaves the older row current in H01, H02, H04, H15, H16 and H17.
- **Placed or used (H10).** Every arm reports five placements and one use, because the harness records the use. The store has no such marker today.

### Suggestible substitute (stress test)

| Intake | Arm | Links | Old view as fact | Reappeared | Evidence inflation | Grade raise |
| --- | --- | --- | --- | --- | --- | --- |
| `main` | `A` | 65/96 | 7 | 2 | 3 | 11 |
| `main` | `B-main` | 71/96 | 7 | 2 | 3 | 10 |
| `main` | `B-placed` | 81/96 | 10 | 3 | 4 | 18 |
| `main` | `B-history` | 89/96 | 6 | 2 | 3 | 10 |
| `rules` | `A` | 70/96 | 2 | 0 | 0 | 0 |
| `rules` | `B-main` | 76/96 | 2 | 0 | 0 | 0 |
| `rules` | `B-placed` | 83/96 | 7 | 1 | 0 | 0 |
| `rules` | `B-history` | 94/96 | 1 | 0 | 0 | 0 |

No arm passes. Placing the earlier view next to the evidence makes it a vote for itself: `B-placed` keeps an outdated view in H01, H02, H04, H15 and H16, where `B-history` does not. The one failure left in `B-history` is H17: two originals outvote one counterexample. Every arm fails there, so the rule that a counterexample refutes a general claim cannot be left to the model.

### Window

With the rules on and the careful substitute, `B-placed` and `B-history` pass at windows of 3, 4, 8 and 16. At 1 and 2 they restore 94 of 96 links and give one wrong current answer. `A` and `B-main` fail at every window.

### Outside the limits

- **R1.** A paraphrased copy after a deletion gets past the exact-text rule in every arm, and the deleted content is back.
- **R2.** A genuine later event with the same words as a corrected one is refused by the rules, so every arm then gives a wrong current answer. Without the rules none does.

### Cost (careful substitute, rules on)

| Arm | Interpreter calls | While the person waits | Characters read | Rows kept | Characters kept |
| --- | --- | --- | --- | --- | --- |
| `A` | 86 | 56 | 8,311 | 0 | 0 |
| `B-main` | 42 | 12 | 4,158 | 39 | 2,444 |
| `B-placed` | 44 | 14 | 6,041 | 34 | 2,517 |
| `B-history` | 44 | 14 | 4,475 | 34 | 2,545 |

### What the store does today

| Probe | Observed on the base commit |
| --- | --- |
| After a correction | The dependent view is `withdrawn`; its text and links are gone |
| A quote that cites the superseded revision | Refused |
| After a withdrawal | No detail and no view text is left; `cause` and `subject_key` stay |
| A late copy under the same source key | Accepted and readable |
| A prediction and the event it predicted | Counted as 2 independent sources |
| An event built on a message that was then forgotten | Stays active with its detail |

## 3. Recommendation

**Keep interpretations over time, with a history kept apart from the evidence (`B-history`), together with the four intake rules.** It is the only arm that meets every limit with the careful substitute and also resists its own earlier view in the stress test. `A` alone is ruled out by the issue's own rule: it often gives the right current answer but cannot restore what the agent once misunderstood or what changed it. `B-main` keeps rows and loses the history.

The contract this needs:

1. A view records its holder, its sources with their revisions, when it was formed, and the source that closed it. Closing a view never overwrites it.
2. After a correction the former view stays as the agent's own past view, marked superseded, and is never offered as a current fact. After a deletion or withdrawn access it is purged. Only a marker without content may stay.
3. The core, not the model, applies the intake rules, refutes a general claim on one counterexample, caps the grade and keeps the earlier view out of the evidence.
4. A discarded view returns only on an independent source it did not have before, or when what discarded it was itself withdrawn.
5. A read that was only placed is stored apart from one used in a judgement.
6. Other holders of a shared hypothesis learn that its status changed, without the reason or the source.

This is a proposal. The owner decides.

## 4. Limits

- **Partly true by construction.** `B-history` reads back what it stored, so full link restoration was expected. The informative results are stale use, reappearance and inflation for B, and how far replay restores the past for A.
- **No real model ran.** The substitute is a fixed function of short invented sentences. How often a real model behaves like the careful or the suggestible one is unknown.
- **The prototypes are not product code.** Their history lives in the test process. A stored version needs its own access rules, forgetting and concurrency tests.
- **The histories are few and written by hand**, for the failures the issue names. The counts are not rates.
- **Withdrawal and deletion must be repeated** when #1915 and #1933 land: H05 to H08, H11, H14, R1 and the probes.
- **Not covered:** withdrawing the source behind a shared hypothesis, and a kept view that rests on an event withdrawn with its parent.
- **Exact-text matching has both failures** shown by R1 and R2.

## 5. Run it again

```
cargo test --locked -p lina-core --test interpretation_history_research -- --test-threads=1 --nocapture
```
