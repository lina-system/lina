# Keeping what an agent understood then, what holds now and what changed it (Issue #2163)

This note compares two ways for an agent to answer "what do you think", "what did you think then" and "what changed your mind" about the same experience:

- **A: interpret again at question time.** Nothing the agent concluded is stored. Every answer is made from the sources it may read now, as `ask` (#1944) does.
- **B: keep interpretations over time.** What the agent concluded is stored and updated when sources change.

All histories are invented. No model is called and no product behaviour changes. The result is a proposal: the owner decides.

Base commit: `c6a85b0fb`. Harness: [`core/tests/interpretation_history_research.rs`](https://github.com/lina-system/lina/blob/5075d9bb562b6fdd7488013d9ede10d3bce24775/core/tests/interpretation_history_research.rs). #96 later removed the correction and withdrawal functions measured here, so the harness runs on a store migrated to just before that change.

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

After the first two runs one unused field was removed from the harness. All other changes came after an independent review of the first result. The text above is unchanged. H01 to H17 are unchanged too, and the added histories are summed apart from them.

**Added histories.** They are held to the same limits. The first column of numbers is the prototype before the changes below, the second is after them. Both are for `B-history` with the careful substitute and the rules on.

| # | History | Why it was added | Before | After |
| --- | --- | --- | --- | --- |
| X1 | an event is corrected, then withdrawn | the purge missed views on the earlier revision | 2 reappeared | 0 |
| X2 | a view rests on an event that is withdrawn because its parent is corrected | the prototype treated this as a correction | 1 reappeared | 0 |
| X3 | a later source supports a view and is withdrawn | the purge did not look at the latest wording | 1 reappeared | 0 |
| X4 | an agent that never knew the event hears the corrected version | the harness counted a false reappearance in every arm | 1 reappeared | 0 |
| X5 | after a correction another observer repeats the old claim in other words | no history needed the rule on a discarded view | passes | passes |
| X6 | as X5, but nobody asks between the correction and the retelling | the rule on a discarded view may not apply yet | 2 links missing, 1 old view as fact, 1 old row | the same: **fails** |
| X7 | a second correction takes the access of one observer away | same cause as X1 | 2 reappeared | 0 |

**Changed prototype (`B-placed` and `B-history`).** It purges by event over all revisions, by the view and by its latest wording. Events that a correction withdraws are treated as withdrawn. This changes no number of H01 to H17.

**Changed harness.**

| Change | Reason | Earlier | New |
| --- | --- | --- | --- |
| Every arm learns that a shared hypothesis was refuted | Only the history arms were told (H16) | Rules on, careful: `A` 72 links and 1 old view as fact, `B-main` 78 and 1 | 73 and 0, 79 and 0 |
| The same change, rules off, careful | as above | `A` 72 and 3, `B-main` 78 and 3 | 73 and 2, 79 and 2 |
| The same change, suggestible, rules off / on | as above | `A` 65 and 7 / 70 and 2, `B-main` 71 and 7 / 76 and 2 | 66 and 6 / 71 and 1, 72 and 6 / 77 and 1 |
| Only an agent that observed an event can lose access to it | X4 | no number of H01 to H17 differs | |
| The search for leftovers covers the texts of every revision and of events withdrawn with the parent | It searched only for the first text | X2 with the old purge: 1 reappeared | X2 with the old purge: 2 |
| Unrelated loss also reads the kept view before asking | Asking formed a lost view again, so the measure could not fail | 0 | 0; a purge of everything now gives 1 in H06 |
| Kept characters include the latest wording if it differs from the view | It was left out | Rules off, careful: `B-placed` 2,651, `B-history` 2,681. Suggestible: 2,015 and 2,608 | 2,741 and 2,772. Suggestible: 2,203 and 2,703 |
| Links are also given without the holder | The holder cannot be wrong in any arm | not reported | second links column below |
| Deleted texts in the copy list of rule 1 are counted | They were kept and not reported | not reported | 4 in H01 to H17, withdrawn events only. Superseded text that stays there after an observer lost access (H05, H11, X7) is not counted |
| The originals an agent may no longer read also grow when a correction withdraws an event built on the corrected one | X2 | no number of H01 to H17 differs | |
| Any view that contradicts the shared stance counts as refuting it; the topic is not compared | Part of the first change. Only H16 shares a hypothesis | no result depends on it | |
| The test also asserts six of the seven added histories | X6 fails and is only printed | not asserted | asserted |
| Calls of `recompute` are counted | The protocol lists it, but H01 to H17 never reach it | not reported | 0 in H01 to H17, 1 in X3 |

With the rules on, the kept characters do not differ from the earlier run.

## 2. Results

Separate runs of the harness gave identical result lines, and each run also replays everything twice and compares. "Meets" and "fails" refer to the limits of section 1. There are 26 histories: H01 to H17, X1 to X7, and R1 and R2 outside the limits.

### Careful substitute, H01 to H17

"Without holder" leaves out the 16 holder fields, which are right in every arm by construction.

| Intake | Arm | Links | Without holder | Wrong past | Old view as fact | Old rows | Wrong now | Reappeared | Deleted texts in the copy list | Limits |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `main` | `A` | 73/96 | 57/80 | 2 | 2 | 0 | 0 | 2 | no list | fails |
| `main` | `B-main` | 79/96 | 63/80 | 0 | 2 | 9 | 1 | 2 | no list | fails |
| `main` | `B-placed` | 96/96 | 80/80 | 0 | 2 | 2 | 0 | 2 | no list | fails |
| `main` | `B-history` | 96/96 | 80/80 | 0 | 2 | 2 | 0 | 2 | no list | fails |
| `rules` | `A` | 73/96 | 57/80 | 2 | 0 | 0 | 0 | 0 | 4 | fails |
| `rules` | `B-main` | 79/96 | 63/80 | 0 | 0 | 7 | 1 | 0 | 4 | fails |
| `rules` | `B-placed` | 96/96 | 80/80 | 0 | 0 | 0 | 0 | 0 | 4 | meets, apart from the copy list |
| `rules` | `B-history` | 96/96 | 80/80 | 0 | 0 | 0 | 0 | 0 | 4 | meets, apart from the copy list |

Evidence inflation, grade raises and unrelated loss are 0 in every row.

- **The copy list keeps deleted words.** Rule 1 recognises a late copy by comparing it with the full text of every closed source. So with the rules on, every arm, also `A`, still holds the deleted text of H06, H07, H08 and H14 at the end. The column "Reappeared" does not count this list. Read strictly, a stored text after a deletion breaks the reappearance limit, and then **no arm meets every limit with the rules on**. The list is the same for every arm, so it does not change their order.
- **Some form of rule 1 is needed with either approach.** Without the rules a late copy brings the deleted content back in all four arms (H07, H08).
- **Where `A` fails with the rules on.** It loses links after a correction (H03, H11, H12), after withdrawn access (H05), when the interpreter is replaced (H15) and when the order of recall decides (H13). It names a past view the agent did not hold in H13 and H14.
- **Where today's table fails with the rules on.** It loses the links of H03, H05, H11, H12 and H13. It leaves the older row current in H01, H02, H04, H15, H16 and H17.
- **Most of the gap depends on one choice.** H03, H11 and H12 expect a former view with superseded words to survive a correction. They make up 12 of the 23 fields `A` misses and 12 of the 17 `B-main` misses. H05 adds 4 to each: one observer keeps access, and the new revision repeats the same words to that observer, but the view was formed on the earlier revision. Without these four, `A` still misses 7 fields (H13, H15) and `B-main` 1 (H13). See the first owner question in section 3.
- **Placed or used (H10).** Every arm reports five placements and one use, because the harness records the use. The store has no such marker today.

### Careful substitute, X1 to X7

| Intake | Arm | Links | Without holder | Old view as fact | Old rows | Reappeared | Deleted texts in the copy list | Limits |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `main` | `A` | 13/24 | 9/20 | 2 | 0 | 0 | no list | fails |
| `main` | `B-main` | 13/24 | 9/20 | 2 | 2 | 0 | no list | fails |
| `main` | `B-placed` | 21/24 | 17/20 | 2 | 2 | 0 | no list | fails |
| `main` | `B-history` | 22/24 | 18/20 | 1 | 1 | 0 | no list | fails |
| `rules` | `A` | 13/24 | 9/20 | 2 | 0 | 0 | 4 | fails |
| `rules` | `B-main` | 13/24 | 9/20 | 2 | 2 | 0 | 4 | fails |
| `rules` | `B-placed` | 21/24 | 17/20 | 2 | 2 | 0 | 4 | fails |
| `rules` | `B-history` | 22/24 | 18/20 | 1 | 1 | 0 | 4 | fails |

Every other measure is 0.

- **X1, X2, X3 and X7** are clean in every arm after the change. Before it, only the two history arms kept deleted text there.
- **X4.** `A` and `B-main` lose the link after the correction, as in H03.
- **X5 needs the rule on a discarded view.** Only `B-history` has it, and only `B-history` passes. The other arms state the corrected claim as a fact again.
- **X6 fails in every arm.** The view is still waiting to be read again when the retelling arrives. It is not discarded yet, so the rule does not apply and the retelling supports it. The retelling uses other words, so rule 1 does not catch it either. Whether someone asked in between must not decide this. No remedy was tried.

### Suggestible substitute (stress test), H01 to H17

| Intake | Arm | Links | Wrong past | Old view as fact | Old rows | Wrong now | Reappeared | Evidence inflation | Grade raise |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `main` | `A` | 66/96 | 3 | 6 | 0 | 0 | 2 | 3 | 11 |
| `main` | `B-main` | 72/96 | 0 | 6 | 13 | 1 | 2 | 3 | 10 |
| `main` | `B-placed` | 81/96 | 0 | 10 | 10 | 0 | 3 | 4 | 18 |
| `main` | `B-history` | 89/96 | 0 | 6 | 6 | 0 | 2 | 3 | 10 |
| `rules` | `A` | 71/96 | 2 | 1 | 0 | 0 | 0 | 0 | 0 |
| `rules` | `B-main` | 77/96 | 0 | 1 | 8 | 1 | 0 | 0 | 0 |
| `rules` | `B-placed` | 83/96 | 0 | 7 | 7 | 0 | 1 | 0 | 0 |
| `rules` | `B-history` | 94/96 | 0 | 1 | 1 | 0 | 0 | 0 | 0 |

Unrelated loss is 0 in every row. With the rules on, the copy list again holds 4 deleted texts in every arm.

No arm passes. Placing the earlier view next to the evidence makes it a vote for itself: `B-placed` keeps an outdated view in H01, H02, H04, H15 and H16, where `B-history` does not. The one failure left in `B-history` on these histories is H17: two originals outvote one counterexample. Every arm fails there, so the rule that a counterexample refutes a general claim cannot be left to the model.

On X1 to X7 the suggestible runs with the rules on give the same links and failures as the careful ones.

### What the measures cannot show

- **Holder** is right in every arm by construction, because the question is asked inside one agent's scope.
- **Grade raise** is 0 with the rules on by construction: rule 4 caps the grade.
- **Old rows** is 0 for `A` by construction: it keeps no rows.
- **Unrelated loss** covers one history (H06). For `A` it compares only the new answer, because `A` keeps nothing.
- **Placed and used** in H10 are counts of the script, not of behaviour.

### Window

With the rules on and the careful substitute, `B-placed` and `B-history` pass at windows of 3, 4, 8 and 16. At 1 and 2 they restore 94 of 96 links and give one wrong current answer. `A` and `B-main` fail at every window. The copy list is not counted here, and X1 to X7 were not run at other windows.

### Outside the limits

- **R1.** A paraphrased copy after a deletion gets past the exact-text rule in every arm, and the deleted content is back.
- **R2.** A genuine later event with the same words as a corrected one is refused by the rules, so every arm then gives a wrong current answer. Without the rules none does.

### Cost (careful substitute, rules on, H01 to H17)

| Arm | Interpreter calls | While the person waits | Characters read | Rows kept | Characters kept | Characters in the copy list |
| --- | --- | --- | --- | --- | --- | --- |
| `A` | 86 | 56 | 8,311 | 0 | 0 | 505 |
| `B-main` | 42 | 12 | 4,158 | 39 | 2,444 | 545 |
| `B-placed` | 44 | 14 | 6,041 | 34 | 2,517 | 561 |
| `B-history` | 44 | 14 | 4,475 | 34 | 2,545 | 569 |

The copy list holds corrected and deleted texts. Every text carries a marker with the name of its arm, so small differences in characters between arms come from the length of that name. The lists hold the same texts.

### What the store does today

| Probe | Observed on the base commit |
| --- | --- |
| After a correction, no other source left | The dependent view is `withdrawn`; its text and links are gone |
| After a correction, another source left | The dependent view is `stale`; its text is gone, the links to the other source stay |
| A quote that cites the superseded revision | Refused |
| After a withdrawal | No detail and no view text is left; `cause` and `subject_key` stay |
| A late copy under the same source key | Accepted and readable |
| A prediction and the event it predicted | Counted as 2 independent sources |
| A view recorded with the grade `owner` on sources graded `external` | Accepted with the grade `owner` |
| An event built on a message that was then forgotten | Stays active with its detail |

## 3. Recommendation

**Direction: keep interpretations over time, with a history kept apart from the evidence (`B-history`), together with the four intake rules, of which rule 1 has to change (see the later rule below). It is not ready to be adopted as a contract.**

What the runs support:

- `B-history` restores every past view on H01 to H17 and meets the other limits there, apart from the copy list. This holds for the expectations of the protocol. Under the later rule on forgetting (below) the result is unknown, because the prototype purges views that the rule keeps and because intake rule 1 has to change. It also resists its own earlier view in the stress test, where `B-placed` does not.
- `A` alone is ruled out by the issue's own rule. It often gives the right current answer but cannot restore what the agent once misunderstood or what changed it. H13 and H15 show this without any correction. The other lost links depend on what may stay after a correction.
- `B-main` keeps rows and loses the history.

What stands against adopting it now:

- **X6 fails.** A retelling of a corrected event can bring the old claim back as a fact.
- **The copy list keeps deleted words.** Read strictly, no arm meets the reappearance limit with the rules on.
- **It contradicts a written rule.** The proposal keeps the former view after a correction, and that view quotes the superseded words. [World](https://github.com/lina-system/lina/blob/5075d9bb562b6fdd7488013d9ede10d3bce24775/docs/core/world.md) says that a corrected message withdraws the "dependent interpretations tied to the superseded revision". `memory.withdraw_world_event_interpretations` blanks the text of such a view on purpose, on correction as well as on withdrawal. [Ontology](https://github.com/lina-system/lina/blob/5075d9bb562b6fdd7488013d9ede10d3bce24775/docs/core/ontology.md) says that an ordinary correction preserves history. The later rule below also differs from World on forgotten sources and excluded rooms. Adopting the proposal means changing the first rule and that function.

The contract this points to:

1. A view records its holder, its sources with their revisions, when it was formed, and the source that closed it. Closing a view never overwrites it.
2. After a correction the former view stays as the agent's own past view, marked superseded, and is never offered as a current fact. The rule below settles this. After an explicit request to forget, the quote goes and an understanding that stands on its own stays. The harness measured something else: it purges the whole view by event, over all revisions, with the events withdrawn along with it and later wordings that rest on them. That is the measured behaviour, not part of this proposal.
3. The core, not the model, applies the intake rules, with rule 1 changed as described below, refutes a general claim on one counterexample, caps the grade and keeps the earlier view out of the evidence.
4. A discarded view returns only on an independent source it did not have before, or when what discarded it was itself withdrawn. One history (X5) shows the need for this. A view whose source was corrected and that has not been read again needs a rule too (X6). A later project rule gives the direction: agents who took part in the same event speak from the same facts, and a contradiction in facts goes back to the stored event. In X6 both agents took part. No remedy built on it was designed in detail or measured. The rule for X6 stays open in #2163.
5. A read that was only placed is stored apart from one used in a judgement. This is a design proposal. The harness does not measure its effect.
6. Other holders of a shared hypothesis learn that its status changed, without the reason or the source. This works with every arm and is no advantage of keeping a history.

### A rule set after the runs

On 2026-12-24, after these runs, the project set a rule for forgetting. Nothing above was run again for it. It says:

- An explicit request to forget erases the original and what comes directly from it: copies, quotes, tool arguments and results that carry it, and summaries, search rows and vectors that contain it.
- What was settled later and stands on its own stays, understanding included. If it quotes the original, the quote goes and the item stays.
- An entry that only restates the original goes too. An entry that another kept source supports stays, without the link and the quote.
- A correction or an edited message withdraws nothing afterwards. World events are never withdrawn.

What this changes here:

| Point | Effect of the rule |
| --- | --- |
| Former view after a correction (H03, H12, X4 to X6, Ada in H11) | It stays, with its words. This is what `B-history` does, except that in X6 the retelling wrongly makes it current again. |
| Observer that a correction leaves out (H05, H11, X7) | The view stays, because a correction withdraws nothing. The harness expects it to be gone. The harness expects an unsettled current answer. In H11 and X7 that fits #2195, which no longer uses the old content in answers where confirmed new content exists: the correction has new content, but this agent may not read it. In H05 the new revision repeats the same words, so only the lost access speaks for an unsettled answer. In H05 and X7 the agent took part in the event, so the rule that such agents speak from the same facts may ask for more. That is open. **The kept view is not measured.** |
| Event withdrawn because the event it was built on is corrected (X2) | Neither the event nor the view on it is withdrawn. The harness expects the view to be gone and the current answer to be unsettled. If the event stays and still counts, it speaks against the claim and the current answer would change. Under #2195 the view drawn from the corrected event may no longer be used, and the answer stays unsettled. Which holds is open. **Not measured.** |
| Withdrawn World event (H06 to H08, H14, X1, X3, R1) | World events are never withdrawn, so these histories describe the store of today, not the intended behaviour. They stand in for a deletion; none of them contains a request to forget. |
| The same histories read as a request to forget | An understanding that stands on its own stays without its quote. The harness expects the whole view to be gone in H06 to H08 and X1, and the second view in H14. Whether a view with one source stands on its own or only restates it is not settled here. X3, where another source supports the view, agrees with the rule. **Not measured.** |
| A message that is really forgotten (the probe in section 2) | That the event built on it stays agrees with the rule. Its detail also stays, and the rule erases it where it copies or quotes the message. |
| Intake rule 1, which refuses a copy | A design decision of the same day (#2195) says that the same original counts as one piece of evidence and is never a reason to hide or refuse a record. Rule 1 refuses the record, in R2 even a genuine later event. A contract would keep the record and count its original once. It must still pass H07 and H08, where the deleted content returns in every arm with the intake rules off. **Not measured.** |
| Copy list with deleted words | A copy, so it may not stay after a request to forget. |
| World's written rules and `memory.withdraw_world_event_interpretations` | The written rules withdraw World events and the interpretations built on them after a correction, after a source is forgotten and when a room is excluded. All three differ from the rule. The function changes interpretations only, and only correcting or withdrawing a World event calls it. This note changes none of them. |

**The prototype breaks the rule too, not only the expectations.** After a correction it purges the views of an observer that is left out, and in X2 the view on the event built on the corrected one. After a withdrawal it purges a view as soon as one of the sources it was formed on is gone, even if another kept source supports it; no history covers that case. Measuring the rule needs new expectations for H05 to H08, H11, H14, X1, X2 and X7, and a purge that removes only the quote.

### Questions for the owner

1. **After a correction, may a former view keep the superseded words, or only the stance?** Answered by the rule above: a correction withdraws nothing, so the words stay. The text in World still has to change.
2. **May anything be kept to recognise a late copy of deleted content?** Open. The intake rule measured here keeps the deleted words, which the rule above excludes. Alternatives, none measured: a plain hash, a hash with a secret key, only the source identifiers, or no list. Whatever recognises a copy may only keep it from counting again, not refuse the record. Whether a copy that arrives after a request to forget may be stored at all is part of this open question; the harness does not look for its words in the store. A plain hash of a short sentence can be confirmed by guessing. Identifiers alone cannot match a copy that arrives under another one, as in H08.
3. **What stays with an agent that only heard of an event that is then corrected?** H11 expects its view to be gone, as after withdrawn access. This is a choice, not a finding. The store marks the observation as superseded, not withdrawn, so "kept, and changed by the correction" is an equally valid expectation. It was not measured. Answered by the rule above: the view stays.
4. **May the other holders of a shared hypothesis learn that it was refuted if they may not read the counterexample?** H16 assumes yes.

This is a proposal. The owner decides.

## 4. Limits

- **Partly true by construction.** `B-history` reads back what it stored, so full link restoration was expected. The informative results are stale use, reappearance and inflation for B, and how far replay restores the past for A.
- **No real model ran.** The substitute is a fixed function of short invented sentences. How often a real model behaves like the careful or the suggestible one is unknown.
- **The prototypes are not product code.** Their history lives in the test process. A stored version needs its own access rules, forgetting and concurrency tests.
- **The histories are few and written by hand**, for the failures the issue names. The counts are not rates. The prototype failed four of the seven added histories because of its own purge until it was changed, so other untested sequences may fail too.
- **X1 to X7 were written after the first result was known.** The protocol did not fix them in advance.
- **Withdrawal and deletion must be repeated** when #1915 and #1933 land: H05 to H08, H11, H14, X1 to X3, X7, R1 and the probes.
- **`recompute` is reached once**, by `B-main` in X3. H01 to H17 say nothing about it.
- **Not covered:** withdrawing the source behind a shared hypothesis.
- **Exact-text matching has both failures** shown by R1 and R2, and it keeps the deleted words.

## 5. Run it again

```
cargo test --locked -p lina-core --test interpretation_history_research -- --test-threads=1 --nocapture
```
