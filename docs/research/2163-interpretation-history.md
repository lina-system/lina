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
