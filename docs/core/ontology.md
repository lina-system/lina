# Proposal for a personal and shared ontology

> Architecture: [Core domains](../ARCHITECTURE.md#core-domains)

> Design proposal for review. The types, calls, and checks below describe proposed behavior. This document changes no runtime behavior.

A person corrects a project schedule. Friday is the demo. The final delivery is due on Wednesday. A useful answer keeps both dates. A reminder for final delivery must move, while the demo reminder stays put. Another agent preparing the delivery must see the correction before acting, within its own access rights.

An ontology defines which things exist in a domain, how they relate, and what a statement about them means. A project has milestones. A milestone has a kind and may have a due date. The two dates above are claims about particular milestones. An instruction to notify someone is a separate decision.

## Ownership and existing behavior

Follow [Core domains](../ARCHITECTURE.md#core-domains). Keep one authority for each change.

| Owner | Existing responsibility | Proposed connection |
| --- | --- | --- |
| [Memory and Brain](pages.md) | Source passages, aliases, protected lines, conflicts, search, and read receipts | Own definitions, entity references, evidence, and the resolution of claims within scope. |
| [Talk](talk.md) | Interpret requests and attach relevant guidance | Ask Memory for the meaning and evidence behind an answer or a proposed change. |
| [Goals](goals.md) | Decisions, tasks, to-do due dates, and proof | Own the operational deadline. Bind it to the milestone and the evidence used to set it. |
| [Routines](routines.md) and core delivery | Scheduled checks and notifications | Reconcile affected occurrences against the latest authorized decision before delivery. |
| [Permissions](permissions.md) | Authority, approval, and decision records | Check the actual action, recipient, and content at execution. A resolved fact grants no authority. |

[Playbooks and skills](../WORKFLOWS.md) describe how to judge or perform work. They can refer to the same milestone type. Storing a separate definition in each playbook would leave scheduled work and direct queries with different answers. Keep the definitions in Memory. Keep task procedures in the library and execution checks in the kit. The agent world continues to own subjective state.

Use PostgreSQL alongside the existing Memory records. Keyword and vector search suggest candidate references. The resolver checks identity, scope, dates, and constraints. PostgreSQL is the only authority and keeps pgvector for vector search. It needs indexed lookups in both directions and a reverse dependency lookup. An optional [Neo4j projection](#trace-the-impact-of-a-correction-with-neo4j) can serve one of those lookups from a disposable copy. Neither depends on vector width.

## What the existing checks cover

- [Contested facts](https://github.com/lina-system/lina/issues/152) preserve disagreements on the same page and subject. A free-text subject key alone cannot tell a demo from final delivery. Resolve the milestone first. Under the same key, a later dated value ends the earlier one. An exception recorded that way would end its general rule, so this proposal stores the exception as a separate rule.
- [Area corrections](https://github.com/lina-system/lina/issues/118) check certain agent decisions against current owner lines on a shared area page. The [watcher](goals.md#how-the-watcher-checks-area-decisions) keeps the decision history. It does not update due dates or send notifications. Use the same decision history for changes that affect a goal.
- [Scheduled checks](https://github.com/lina-system/lina/issues/671) can avoid unnecessary work. [Period recovery](https://github.com/lina-system/lina/issues/1454) tracks missing results. Neither establishes the project or milestone a correction refers to.
- [Decisions on the person's behalf](https://github.com/lina-system/lina/issues/607) belong to Permissions. This proposal supplies scoped evidence. It assumes no additional delegation rights.
- Open issues own the neighboring writes: [area pages](https://github.com/lina-system/lina/issues/116) in the person's words, [fixed rules](https://github.com/lina-system/lina/issues/89), [record corrections](https://github.com/lina-system/lina/issues/11), and [notes on people](https://github.com/lina-system/lina/issues/533). Link to the rows they define. Add no second store for them.

## Definitions and claims

These are logical records. References reuse existing domain IDs where available. A revision identifies immutable content until an authorized erasure removes it.

| Record | Fields and invariants |
| --- | --- |
| Definition | Stable ID, revision, namespace, kind, labels, aliases, value type or allowed endpoints, units, cardinality, and validity interval. A relation names its source and target types. |
| Entity | Stable ID, type revision, holder, agent visibility, and scoped external identifiers. A local alias can identify multiple candidates. A label never serves as a primary key. |
| Claim | ID, subject, predicate revision, typed value or entity reference, qualifiers, effective interval, observation time, record time, source references, trust grade, and scope. Preserve conflicting claims separately. |
| Evidence | Claim ID and source line, message, or checked passage. A derived claim lists parent claims and rule revisions. Record independent origins separately from copies. |
| Rule | ID, revision, scope, typed conditions, conclusion, validity, authority, and optional reference to the rule it excepts. A rule cannot grant access or execute code. |
| Revision event | ID, predecessor, replacement or withdrawal, actor, source, recorded time, and affected interval. Reject cycles. An ordinary correction preserves history. |
| Use | Consumer kind and ID, field, resolution revision, dependencies, and last applied revision. Track the selector as well as matched IDs so a new exception or the first observation can invalidate a result. |

A common vocabulary defines types and relation signatures. A person or organization can extend it in a separate namespace. An extension names the base revision and can add a label, a subtype, or a narrower constraint. A conflicting meaning needs a separate ID. A change in units or endpoint type needs a new version and an explicit mapping. Existing records keep their original interpretation.

An organization namespace identifies the meaning of a term. It confers no membership or access. A personal alias stays personal. Publishing a definition requires an explicit decision by an authorized owner for the destination scope. Publish only the reviewed definition. Keep its private examples and source conversations out of the shared view. Disable publication when the core cannot establish authority or isolate the destination.

For example, a studio uses “delivery” for a signed master. A producer uses the same word for a preview in a private notebook. In a studio task, the studio definition applies when the task explicitly references it. In a private note, the personal definition applies when the note identifies it. If both interpretations are plausible, follow [Act on an unsettled meaning](#act-on-an-unsettled-meaning) before changing a deadline. Neither scope silently overrides the other.

For the example, identify each milestone by project, deliverable, kind, and occurrence. Use the existing milestone ID when one is available. A recurring demo can have several occurrences. A due date has at most one accepted value per milestone at a given time. Changes to the date leave that milestone's ID intact. Resolve relative dates in the relevant calendar and time zone. Keep a date as a date unless a time was supplied.

## Write and resolve a claim

The proposed internal calls take a core-issued access context. A model cannot supply its own scope, trust grade, or approval.

```text
propose(context, sourceRef, interpretation, idempotencyKey) -> Candidate | Rejected
review(context, candidateId, expectedRevision, decisionRef) -> Change | Conflict
resolve(context, selector, validAt, knownAt) -> Resolution
bind(context, consumerRef, field, resolutionRef, expectedVersion) -> Binding | Stale
recheck(context, binding, intendedAction) -> Current | Replan | Hold
```

1. A refiner proposes the subject, relation, value, dates, and supporting passage. The core rereads the source in scope. It verifies the typed fields, source identity, and permitted use. External text remains evidence. Only a direct authenticated instruction can change the person's instructions.
2. Match an exact scoped ID first. Use aliases and search to find candidates. Keep ambiguous matches separate. Follow [identity linking](channels.md#identity-linking-roster) for external accounts. Retain the original IDs and evidence when a confirmed link is later split.
3. Deduplicate retries by source revision and normalized statement in scope. Attach additional independent evidence to the same statement. A forwarded copy adds no independent vote. Conflicting values for the same key and overlapping effective intervals remain visible as alternatives. Different milestones can coexist.
4. Apply the existing [trust and protection rules](pages.md#contested-facts). An unambiguous owner correction can replace the specified value for the specified interval. A model cannot overwrite protected text. An external claim needs the existing confirmation or corroboration before briefing. An inferred pattern goes through [learning review](learn.md#learning-review-gate). One correction stays local to its case.
5. Validate rules against known types and units. Reject circular exceptions or a scope wider than the author's authority. An explicit, applicable exception overrides its named rule only within its stated scope and interval. Two incompatible applicable exceptions leave a conflict. An unknown condition cannot establish an exception. If the outcome could change, follow [Act on an unsettled meaning](#act-on-an-unsettled-meaning).

`validAt` asks which statement applies to the event. `knownAt` limits the answer to evidence and revisions recorded by that cutoff. Observation time records when the evidence was seen. [Publication date, covered period, and read time](pages.md#source-dates) remain distinct. Use half-open effective intervals. The covered period of a source includes its last day, so its interval ends on the next day. Preserve an unknown bound as unknown unless the source explicitly makes it open. A correction recorded later can apply retroactively. Split only the affected interval. Current access and erasure rules govern every historical read.

Suppose a contract amendment signed in April applies to one edition from March. The core first records it in May. A query for March with a March knowledge cutoff uses the earlier contract. The same March query with a June cutoff uses the amendment for that edition. Neither query changes the original wording. An answer identifies the requested period and the knowledge cutoff.

A resolution returns a revision, authorized evidence references, applicable definitions and rules, and one of the following outcomes.

| Outcome | Use |
| --- | --- |
| Known | Return a typed value and the scope and period that support it. |
| Unknown | Explain missing evidence when permitted. An empty search never proves zero. |
| Partial | Report the covered subset and gaps. Do not present a partial sum as the full amount. |
| Contested | Return the visible alternatives and, when one ranks higher, the trusted side with its reason. A trusted side informs an answer. It does not settle the claim for a [dependent change](#act-on-an-unsettled-meaning). |

Filter inaccessible evidence before matching, counting, or ranking. A hidden record must give the same observable result as an absent one. Reveal no hidden alternatives, counts, identifiers, or timing metadata. Require a complete authorized range, matching units, and a defined measure for a computed zero. A direct statement of zero still needs a source for that measure and period. A numerical match in a passage cannot establish the meaning of the quantity.

## Carry a correction into work

Commit the revision and its change event together. Invalidate dependent resolutions by scope, predicate, entity, and overlapping time range. Include dependents of derived claims, changed definitions, newly matching exceptions, and previously empty selections. Use a visited set to stop repeated traversal. Recompute from current records when events arrive out of order.

Each consumer applies a change once per binding and revision. Goals updates the linked due date only if the claim is settled, the current version still matches, and Permissions allows the change. A clear correction from the person settles the value it names and needs no second confirmation. Preserve an independent manual edit and resolve any conflict. A routine keeps its identity and prior runs. Replace only the affected pending occurrence. An overdue occurrence follows the current scheduling policy. Do not send a second notice for a completed occurrence.

Before a worker acts, the core checks the latest relevant revision and permissions under the receiving agent's context. A stale result triggers a new plan. An open conversation can keep its [frozen briefing](pages.md#frozen-session-briefing) after a correction, so this check reads current records instead of the briefing. Bind the dispatch decision to the checked revision and the existing action key in one transaction. Recheck at the last point the core controls before dispatch. A changed recipient or draft needs a matching approval. A changed premise makes the agent check the draft again even when its text is unchanged. If an external action may already have run, reconcile its outcome before retrying. Record a completed action as history and surface any needed follow-up.

A handoff conveys only authorized facts, remaining conditions, and references the recipient can open. The current agent remains responsible until acceptance. The receiving agent gets no private conversation, grant, or private inference from the prior agent. Rebuild the brief from allowed evidence. If evidence is unavailable, record the outstanding check and continue the permitted work that does not depend on it. A proposed [consultation](https://github.com/lina-system/lina/issues/1258) returns an opinion and leaves the responsible agent unchanged. It depends on [agent messages](https://github.com/lina-system/lina/issues/30).

### Act on an unsettled meaning

Ask the person when two plausible interpretations would change a consequential result and permitted sources cannot settle the choice. Ask once for the smallest missing distinction. For example, ask which of two projects the Wednesday deadline belongs to. A clear correction of one date needs no repeat question.

A question outside the gate carries a recommendation. Follow [Questions nobody answers](goals.md#questions-nobody-answers). When a claim is contested, unknown, or partial, or its evidence ranks equally, the recommendation is to keep the current value and deadline. A change that depends on the claim does not go ahead, even if it can be undone. Send no notice or message based on it. Continue only permitted preparation that does not depend on the claim. This adds no question or confirmation beyond the existing rules. A later answer is a correction. Approval cards, matching of people's accounts, and [decisions on the person's ground](goals.md#held-judgements-and-linked-goals) wait for the person. An approval permits the action shown. It neither settles the claim nor adds authority.

## Trace the impact of a correction with Neo4j

[The follow-up issue](https://github.com/lina-system/lina/issues/1536) covers an optional Neo4j adapter and an isolated integration check for one query. Which pending actions depend on a corrected claim? PostgreSQL remains the sole source of truth. Memory keeps keyword and pgvector search for finding candidates. The graph holds a disposable copy of selected dependencies. LINA starts and answers the same query with PostgreSQL alone. The adapter, the query, and the checks in this section are proposals. None has run.

A person corrects the final deadline for an original recording. Follow incoming `DEPENDS_ON` edges from that claim to the final delivery milestone, then to its preparation task and the reminder for that task. The milestone is an intermediate record. Return exactly two pending consumers, one task and one reminder. Exclude the demo and the remix even when they share the same project and date.

### Read the same impact set through either adapter

`impact(context, changedRef, revision, validAt, knownAt) -> Complete(set of consumer references) | Unavailable` belongs to Memory. The core supplies the access context and captures the PostgreSQL snapshot, scope generation, and revision. Both adapters walk intermediate records and return only distinct pending consumers in stable order. A known empty set requires complete coverage. After an unavailable result, follow [Act on an unsettled meaning](#act-on-an-unsettled-meaning).

The PostgreSQL reader follows indexed links from inputs to consumers with a recursive query and a visited set. It includes dependencies that existed immediately before a correction and selectors newly matched by the change. A deleted edge must not hide the old consumer. Capture affected references in the change transaction. Keep any protected references in PostgreSQL. Use the PostgreSQL reader for historical requests outside the graph snapshot and for impacts that require removed links. Union old and new dependents before reconciliation.

The Neo4j adapter runs a fixed, parameterized Cypher query over the current authorized projection. It follows incoming `DEPENDS_ON` relationships from the changed reference. The core chooses the query. A model cannot supply or modify Cypher. Use bounded traversal with a visited set. If a depth, row, or time limit leaves an unexplored frontier, discard the partial answer. During this stage compare every graph result against the PostgreSQL set at the same revision. A difference returns the PostgreSQL result and marks the projection for repair. This checks omissions as well as extra matches.

For each frontier the adapter can use this one-hop query. The core validates each returned hop before expanding the next frontier. A revision check surrounds the walk.

```cypher
MATCH (input:Ref)<-[link:DEPENDS_ON]-(consumer:Ref)
WHERE input.id IN $frontier
  AND all(x IN [input, link, consumer]
          WHERE x.scope = $scope AND x.generation = $generation)
RETURN DISTINCT input.id AS source, link.id AS edge, consumer.id AS dependent
ORDER BY source, edge, dependent
```

### Keep the projection small and replaceable

Export only eligible opaque IDs, allowlisted types and edges, scope and generation keys, revisions, and interval bounds. Exclude source text, labels, embeddings, private notes, credentials, and approval data. Keep the query contract in Memory. Package the optional Neo4j integration separately and keep the database software outside the core tree. Use an isolated projection for each authorized visibility set. Disable graph reads when that boundary cannot be enforced. Do not expose hidden paths through counts, explanations, or errors.

1. Write the source revision, affected selectors, and an outbox event in one PostgreSQL transaction. Assign a gap-free sequence under the scope lock in commit order. Include the generation and stable event ID. Delivery can repeat.
2. Load a consistent PostgreSQL snapshot into an inactive generation at its sequence. Replay later events in order. Apply each change and advance the contiguous checkpoint in one graph transaction. Acknowledge after commit. Ignore duplicate revisions. A gap blocks the checkpoint. A deletion marker rejects older writes. Preserve only opaque suppression metadata until stale generations and replay sources expire.
3. On withdrawal, erasure, or an access change, make the old generation ineligible in PostgreSQL immediately. Remove affected graph data from active and rebuilding copies. A retry reads the current authorized state before writing. Rebuild from a clean snapshot after damage or restore. Validate coverage and scoped edge sets, catch up through the target revision, then switch generations atomically in PostgreSQL. Discard superseded copies.
4. Use Neo4j only when the authorized generation and contiguous checkpoint match the requested snapshot. Check visibility, effective time, and current erasure status for every node and edge, including intermediate hops. Recheck the entire supporting path in PostgreSQL. Retry once against a fresh snapshot if the scope or revision changes. Fall back to PostgreSQL on lag, partial results, timeout, outage, or an invalid path. If PostgreSQL cannot establish the answer, the result is unavailable.
5. Treat results as candidates for reconciliation. Before changing a due date, dispatching a worker, or sending a notice, reread the current binding and evidence in PostgreSQL and apply Permissions. Reuse the existing action key. No graph record authorizes execution.

### Verify this stage in isolation

Run the real PostgreSQL and Neo4j adapters against disposable databases and synthetic records. For the healthy case, disable fallback so that no PostgreSQL lookup can replace the graph result. Require evidence that Neo4j executed the Cypher query. Still compare both sets at the same PostgreSQL snapshot. A difference fails the check. Enable fallback for fault cases. Record which adapter ran, its generation and checkpoint, and the exact expected and actual reference sets. Use a local delivery recorder with no external sends.

- Verify that the three-hop example returns exactly the preparation task and its reminder, without the milestone, the demo, or the remix. Add a cycle, a duplicate path, and the first match for a previously empty selector. Include a dependency removed by the correction, which the PostgreSQL reader supplies.
- Remove access to a middle node while leaving both endpoints visible. No result, count, or reminder may disclose that path. Repeat with two holders using the same label.
- Interrupt bootstrap and replay. Deliver duplicates, a missing event, and an older update after deletion. Change a source during rebuild. Verify that the rebuilt graph agrees with PostgreSQL and that erased data never reappears.
- Force an incomplete path, a stale checkpoint, a missing edge at a current checkpoint, a timeout, and a stopped graph. Each must return the complete PostgreSQL set. With no authoritative read, send nothing.
- Correct the date again after lookup and revoke approval before dispatch. The stale action must not run. Replaying the valid correction must update the pending reminder once. Stop both databases and discard the test data after verification.

## Withdrawal and rollout

A withdrawal ends the claim's applicability and invalidates its dependents. A correction or withdrawal deletes no source. An authorized forget request removes only the items the person designated. A channel exclusion covers the excluded room. Either one also removes the content derived from that evidence from every readable path, including history, receipts, indexes, graph projections, summaries, queued notifications, and cached briefs. Apply the visibility change before asynchronous cleanup. Recompute from remaining independent sources. Retain only permitted audit metadata. A replay, backup restore, or old worker must not restore erased content. Reapply erasures before serving restored data.

1. Start with milestones in an isolated owner scope. Keep existing source records and original wording. Build proposed links from visible records in batches with restart checkpoints. Leave ambiguous records unlinked. Backfill never schedules work or shares a definition.
2. Resolve in parallel with current reads without changing answers or actions. Review mismatches against original evidence. Check old and new readers on corrections, withdrawals, and concurrent edits. A missing vector must still allow lookup by exact ID.
3. Enable reads for a verified scope, then enable one bound reminder path. The current [scope rules](pages.md#scopes-rls-and-trust-grades) isolate agents. They do not establish a holder boundary across all memory rows. Keep cross-holder use disabled until [holder isolation](https://github.com/lina-system/lina/issues/144) and [forgetting](https://github.com/lina-system/lina/issues/95) pass their checks. Enable [graph reads](https://github.com/lina-system/lina/issues/1536) for a scope only after its isolated checks pass. Verify [handoff](https://github.com/lina-system/lina/issues/1259) and [outward approval](https://github.com/lina-system/lina/issues/572) before enabling those paths.
4. To roll back, stop new bindings and drain or hold pending effects. Turn off graph reads and discard the projection. Return to existing reads with current visibility and erasure rules. Retain source records, corrections, and completed action receipts. Rebuild from these records before retrying. Never undo a confirmed correction by restoring an older reminder.

## Acceptance cases

| Case | Required observation |
| --- | --- |
| Correct the final deadline to Wednesday. Keep Friday's demo. Replay the correction twice and restart. | A new conversation and a permitted second agent report both dates. The final reminder moves once. The demo stays unchanged. A stale worker cannot send the old notice. |
| Record a retroactive exception for one edition after closing a period. | The earlier knowledge cutoff returns the original conclusion. A current review of the same period uses the exception for that edition only. Both answers cite the appropriate version. |
| Give two groups the same project name and hide a private source from one agent. | No cross-group match, hint, count, or action occurs. Removing the hidden source leaves the other agent's response unchanged. |
| Leave a page of results unread, then complete the range with no matching items. | The first count is partial. The second is zero. A source with the same amount for a different measure cannot support either claim. |
| Supply two conflicting exceptions, duplicate one source, then withdraw it. | A copy has no extra weight. While the exceptions conflict, the current value and deadline stay unchanged and no notice or message based on either one goes out. Permitted preparation that depends on neither continues. After the withdrawal the remaining rule is evaluated again under its original scope. |
| Forget the sole source during a handoff and replay an old event. | The recipient cannot retrieve the claim through search, history, a queued brief, or a reminder. No old event restores it. |
| Change a recipient after approval, then interrupt delivery after dispatch. | The changed recipient needs fresh approval. An uncertain delivery is checked before any retry. |

## Invariant, forcing failure, and proof

- **Invariant.** A definition, claim, or exception applies only within its stated scope and interval. It supplies evidence and grants no access or approval. Memory holds this boundary. Permissions decides each action.
- **Forcing failure.** [The proposal issue](https://github.com/lina-system/lina/issues/1534) records the gap. A page and a free-text subject key cannot express which person, milestone, or period a term covers.
- **Proof.** Existing tests cover only the behavior this proposal reuses: [contested facts](../../crates/lina-core/tests/store_rules/contested_facts.rs), [trusted sides in search and briefings](../../crates/lina-core/tests/talk/contested.rs), and [area corrections](../../crates/lina-core/tests/goal_suite/goal_watch.rs). The seven acceptance cases above are design examples. No test has run them. Each implementation issue must turn the cases it covers into tests. [The graph lookup issue](https://github.com/lina-system/lina/issues/1536) reports its integration evidence separately.
