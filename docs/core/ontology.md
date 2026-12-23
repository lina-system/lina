# Proposal for a personal and shared ontology

> Architecture: [Cognition engine (Moirai)](../ARCHITECTURE.md#cognition-engine-moirai)

> Design proposal for review. The types, calls, and checks below describe proposed behavior. This document changes no runtime behavior.

A person corrects a project schedule. Friday is the demo. The final delivery is due on Wednesday. A useful answer keeps both dates. A reminder for final delivery must move, while the demo reminder stays put. Another agent preparing the delivery must see the correction before acting, within its own access rights.

An ontology defines which things exist in a domain, how they relate, and what a statement about them means. A project has milestones. A milestone has a kind and may have a due date. The two dates above are claims about particular milestones. An instruction to notify someone is a separate decision.

## Ownership and existing behavior

Follow [Cognition engine (Moirai)](../ARCHITECTURE.md#cognition-engine-moirai). Keep one authority for each change.

| Owner | Existing responsibility | Proposed connection |
| --- | --- | --- |
| [Memory and Brain](pages.md) | Source passages, aliases, protected lines, conflicts, search, and read receipts | Own definitions, entity references, evidence, and the resolution of claims within scope. |
| [Talk](talk.md) | Interpret requests and attach relevant guidance | Ask Memory for the meaning and evidence behind an answer or a proposed change. |
| [Goals](goals.md) | Decisions, tasks, to-do due dates, and proof | Own the operational deadline. Bind it to the milestone and the evidence used to set it. |
| [Routines](routines.md) and core delivery | Scheduled checks and notifications | Reconcile affected occurrences against the latest authorized decision before delivery. |
| [Permissions](permissions.md) | Authority, approval, and decision records | Check the actual action, recipient, and content at execution. A resolved fact grants no authority. |

[Playbooks and skills](../WORKFLOWS.md) describe how to judge or perform work. They can refer to the same milestone type. Storing a separate definition in each playbook would leave scheduled work and direct queries with different answers. Keep the definitions in Memory. Keep task procedures in the library and execution checks in the kit. The agent world continues to own subjective state.

The target design uses PostgreSQL and [Neo4j](#trace-the-impact-of-a-correction-with-neo4j) together from the first integration. PostgreSQL alone owns facts, evidence, amounts, bindings, and approvals. Keep keyword and pgvector search in PostgreSQL for finding candidates. The resolver checks identity, scope, dates, and constraints. The separate [embedding migration](https://github.com/lina-system/lina/issues/1533) targets 2,048 dimensions. This design must work before and after it. Neo4j follows dependencies between identified records. Changing vector width never changes a relationship.

## What the existing checks cover

The [reconciliation code](../../cognition-engine/src/ontology.rs) compares supplied reads. Its [tests](../../cognition-engine/src/ontology/tests.rs) cover the calculation in isolation. `memory::impact` ([#1543](https://github.com/lina-system/lina/issues/1543)) reads PostgreSQL for it: prior uses, current uses and selectors that matched nothing before. [Updating a deadline and reminder](https://github.com/lina-system/lina/issues/1544) requires a separate integration check.

In the proposed design, a [judgment](goals.md#proposed-use-of-judgment-candidates) may put two passages first for comparison. Check the original revision, subject, scope, effective time, and time of recording. Count several summaries of the same passage once. A read receipt alone cannot establish which claim a decision used. If a source is withdrawn, check what independent support remains. Replaying a prior decision must preserve withdrawals and deletions.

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

During proposed background refinement, distinguish a [personal interpretation](pages.md#reading-reactions-proposal) from a hypothesis shared within an authorized scope and from verified knowledge. Review new concepts against the common vocabulary and its scoped extensions. Sharing a hypothesis neither verifies it nor widens access to its sources.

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

[The M4 integration](https://github.com/lina-system/lina/issues/1536) must exercise both databases. The adapters, queries, and checks below are proposals. None has run.

| Request | Normal path |
| --- | --- |
| What is the final deadline? | Read the identified milestone and its evidence in PostgreSQL. Use search only to resolve an uncertain reference. |
| What depends on the corrected deadline now? | Traverse the current authorized relationships in Neo4j. PostgreSQL checks the paths and completes the impact set. |
| What applied at an earlier cutoff? | Read the relevant versions in PostgreSQL under current access and erasure rules. |
| May a reminder change or go out? | Each owner reads current PostgreSQL records. Goals checks the deadline and its binding. Routines and core delivery reconcile the pending occurrence and prevent duplicates. They never resend a completed occurrence. Permissions checks the actual action, recipient, and content. |

LINA must start without Neo4j. When the graph cannot answer completely, PostgreSQL must supply the same authorized result. This recovery path must preserve service during bootstrap, repair, and outages.

A person corrects the final deadline for an original recording. Follow incoming `DEPENDS_ON` edges from that claim to the final delivery milestone, then to its preparation task and the reminder for that task. The milestone is an intermediate record. Return exactly two pending consumers, one task and one reminder. Exclude the demo and the remix even when they share the same project and date.

### Compare current dependents, then build the full impact set

`impact(context, changedRef, revision, validAt, knownAt) -> Complete(consumer references with their binding IDs) | Unavailable` belongs to Memory and returns the full impact set. Each adapter answers a narrower question: which pending consumers depend on the reference now? Both adapters walk intermediate records and must return the same current dependents for the same request. A known empty set requires complete coverage. After an unavailable result, follow [Act on an unsettled meaning](#act-on-an-unsettled-meaning).

Every read follows one rule, in full comparison and in the narrower mode.

- Pin one PostgreSQL snapshot. Bind the request to the holder, agent, access revision, policy and definition versions, selector, direction, and both time cutoffs. For a relative request such as today, resolve both cutoffs and the next time boundary first.
- For a read that uses Neo4j, match the graph generation and contiguous checkpoint to that snapshot. Check them again after the last level. If either view changed, discard the walk.
- Recheck access and deletion immediately before returning a result. Recheck the binding, evidence, and Permissions immediately before an action.

Memory then builds the full impact set.

1. In the change transaction, PostgreSQL captures the affected bindings before links disappear. Keep selectors even for previously empty matches. Evaluate newly applicable conditions against the corrected records. Memory includes the indirect dependents of both the earlier links and the new matches. A retroactive exception can affect a recording that had no previous link to it.
2. For current dependents, both adapters start at the same authorized reference under the shared read rule. In M4, compare every Neo4j traversal with an independent PostgreSQL recursive traversal of the same current dependencies. A mismatch fails verification. In service, use the PostgreSQL result, isolate the suspect graph, and follow [Return to the graph after a fault](#return-to-the-graph-after-a-fault). If the independent expected answer also contradicts PostgreSQL in a test, fail the test even when both readers agree.
3. Combine the verified current set with the prior uses and new matches from PostgreSQL. Show each consumer once, in stable order. Keep every binding ID that led to it, or read those bindings again from PostgreSQL. Recheck pending status, access, and erasure. Apply each change once per binding and revision. The existing action key prevents a second delivery when several bindings reach the same consumer. This set identifies work to recheck. It grants no permission to act.

The core supplies fixed, parameterized Cypher. A model cannot supply or modify the query. Fetch all inputs at one depth together. Validate each hop before marking it visited. A denied path must leave a separate permitted path to the same consumer available. If a path changes which rules apply, include that context in the visited key or use PostgreSQL. Discard partial walks when a time, depth, or row limit leaves any path unexplored.

The following query retrieves one level. The adapter accounts for every requested input, including inputs with no returned row.

```cypher
MATCH (input:Ref)<-[link:DEPENDS_ON]-(consumer:Ref)
WHERE input.id IN $frontier
  AND all(x IN [input, link, consumer]
          WHERE x.scope = $scope AND x.generation = $generation)
RETURN DISTINCT input.id AS source, link.id AS edge, consumer.id AS dependent,
       link.revision AS revision, link.validFrom AS validFrom, link.validUntil AS validUntil
ORDER BY source, edge, dependent
```

### Keep the projection small and replaceable

Export only eligible opaque IDs, allowlisted types and edges, scope and generation keys, revisions, and interval bounds. Exclude source text, labels, embeddings, private notes, credentials, and approval data. Keep the query contract in Memory. Package the Neo4j adapter separately and keep the database software outside the core tree. Use an isolated projection for each authorized visibility set. Disable graph reads when that boundary cannot be enforced. Do not expose hidden paths through counts, explanations, or errors.

1. Write the source revision, affected selectors, and an outbox event in one PostgreSQL transaction. Assign a gap-free sequence under the scope lock in commit order. Include the generation and stable event ID. Delivery can repeat.
2. Load a consistent PostgreSQL snapshot into an inactive generation at its sequence. Replay later events in order. Apply every change in one event and advance the contiguous checkpoint in one graph transaction. Acknowledge after commit. Ignore an exact replay by event ID. Reject different payloads under the same ID. Distinct events may share a revision. A gap blocks the checkpoint. A deletion marker rejects older writes. Preserve only opaque suppression metadata until stale generations and replay sources expire.
3. On withdrawal, erasure, or an access change, make the old generation ineligible in PostgreSQL immediately. Remove affected graph data from active and rebuilding copies. A retry reads the current authorized state before writing. Rebuild from a clean snapshot after damage or restore. Validate coverage and scoped edge sets, catch up through the target revision, then switch generations atomically in PostgreSQL. Discard superseded copies.
4. Use Neo4j only when the authorized generation and contiguous checkpoint match the requested snapshot. Check visibility, effective time, and current erasure status for every node and edge, including intermediate hops. Recheck the entire supporting path in PostgreSQL. If the scope or revision changes during a read, discard the result and retry once against a fresh snapshot. If either changes again, discard that result too. Read the full impact set again from PostgreSQL under the latest access. Use PostgreSQL on lag, partial results, timeout, outage, or an invalid path. If PostgreSQL cannot establish a complete and stable answer, return `Unavailable`. Run no dependent action and send no notice based on it.
5. Treat results as candidates for reconciliation. Before changing a due date, dispatching a worker, or sending a notice, reread the current binding and evidence in PostgreSQL and apply Permissions. Reuse the existing action key. No graph record authorizes execution.

### Reduce repeated traversal after M4

Keep full comparison as the reference mode and the default. A narrower mode may skip the second recursive walk only for a verified query shape, scope, and generation. The following checks still apply on every such request.

1. Apply the shared read rule, the single retry, and the PostgreSQL fallback above without exception.
2. Starting at the authorized root, verify the complete eligible relationship set for each input at each depth. The core derives the next frontier itself from the validated results. It tracks terminal inputs even if the graph omits them. Batch the PostgreSQL checks for that level. Verify both endpoints, the intermediate records, and each edge under the same visibility and time rules. Continue through all permitted successors. Verify every terminal input has no further eligible edge. Missing evidence of completeness requires the recursive PostgreSQL result.
3. Compare the actual returned relationships with authoritative entries. An exact set comparison is the baseline. A possible optimization compares counts and a versioned digest of canonically encoded, sorted tuples of source, direction, type, edge ID, target, revision, and validity bounds. Compute the observed digest from the rows actually received. Maintain the expected value from authoritative changes in the same PostgreSQL transaction, independently of graph delivery. Use it only for a scope and interval where it covers the exact eligible set. A collision-resistant digest provides probabilistic evidence. Require exact comparison where policy requires certainty. A stored digest, matching checkpoint, or equal count alone proves nothing. If an index cannot cover a rule, permission change, or time boundary, use PostgreSQL.
4. Reuse a completed read only under the same context and revision, before its next validity boundary. Recheck the current access and deletion version before returning a result. Never cache an approval. Any correction, newly matching selector, withdrawal, or permission change invalidates affected entries, including cached empty answers. Bypass the cache during repair.

For a verified root, complete expansion at each level covers every reachable consumer under the validated traversal rules. The argument fails if a frontier is skipped, an unauthorized path suppresses an authorized one, or a rule changes mid-read.

### Return to the graph after a fault

1. On an outage or a discrepancy, serve from PostgreSQL alone. Isolate the suspect graph and discard its answers.
2. Repair or rebuild the projection. Then run an independent full comparison for each scope and generation. A restored connection or a matching checkpoint does not return the graph to service.
3. After the full comparison passes, resume Neo4j traversal with full comparison on every request.
4. Resume the narrower mode only after the correctness, recovery, performance, and cost requirements all pass again for that scope and generation.

### Verify this stage in isolation

Run the real PostgreSQL and Neo4j adapters against disposable databases and synthetic records. For the healthy case, disable fallback so that no PostgreSQL lookup can replace the graph result. Require evidence that Neo4j executed the Cypher query. Still compare both sets at the same PostgreSQL snapshot. A difference fails the check. Enable fallback for fault cases. Record which adapter ran, its generation and checkpoint, and the exact expected and actual reference sets. Use a local delivery recorder with no external sends.

- Compare both results to an independently specified answer. The three-hop example must return exactly the preparation task and its reminder. Exclude the milestone, demo, and remix. Matching wrong answers fail. Add a cycle, a duplicate path, the first match for an empty selector, and a removed dependency. Check the current dependents and the full impact set separately. Give one task two bindings, A and B, and remove A with the correction. Return that task once and recheck both bindings.
- Hide a middle node while leaving both endpoints visible. No result, count, or reminder may disclose that path. Add an independent allowed path and require its result regardless of traversal order. Repeat with two holders using the same label.
- Interrupt bootstrap and replay. Deliver duplicates, a missing event, and an older update after deletion. Change a source during rebuild. Verify that the rebuilt graph agrees with PostgreSQL and that erased data never reappears.
- Force an incomplete path, a stale checkpoint, a missing edge at a current checkpoint, a timeout, and a stopped graph. Each must return the complete PostgreSQL set. Change the scope again during the retry. Discard both earlier results and return the PostgreSQL impact set or `Unavailable`. Reconnect the graph and confirm that neither graph mode resumes before its required checks pass. With no authoritative read, send nothing.
- Swap the reminder edge for a remix edge without changing the count. Omit a terminal input, reuse a stale digest, and cross an effective date without a write. Reject the incorrect results even when the revision number matches.
- Correct the date again after lookup and revoke approval before dispatch. The stale action must not run. Replaying the valid correction must update the pending reminder once. Stop both databases and discard the test data after verification.

### Decide when to reduce verification work

Compare full dual traversal, the proposed narrower path, and a PostgreSQL control. Keep input records, access, time cutoffs, indexes, concurrency, warmup, and expected answers equivalent. Alternate at least five runs per path. Measure cold, repeated, and first reads after a correction separately. Record actual adapter calls, cache hits, fallbacks, errors, sample counts, and distributions. Include network round trips, access checks, and completeness checks in end-to-end latency. Report median and p95 with enough observations to estimate the tail. Track correction-to-reminder time, replication lag, rebuild time, and combined CPU, memory, storage, and write costs.

Enable the narrower path only after all correctness and recovery cases pass, repeated end-to-end gains exceed run variation, and maintenance costs stay within agreed limits. Keep full comparison when evidence is insufficient. Continue independent full audits after promotion. Reset to full comparison for a new generation, changed traversal rules, or a rebuilt projection. A missing consumer, disclosure, stale action, or duplicate effect blocks promotion. In service it triggers the [fault sequence](#return-to-the-graph-after-a-fault). A speedup on repeated reads applies only to the measured workload.

### Decisions left open

Keep full comparison until these are decided.

- Which installation types include Neo4j by default.
- Whether the narrower mode saves enough work. A generation can end on each withdrawal or access change, and each new one needs verification again. PostgreSQL may also have to follow the indirect dependents of earlier links, which can repeat the graph traversal.
- How often independent audits run, what they cover, how much they may cost, and who sets those limits.
- Who decides to enable the narrower mode again after a reset.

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
- **Proof.** Existing tests cover only the behavior this proposal reuses: [contested facts](../../core/tests/store_rules/contested_facts.rs), [trusted sides in search and briefings](../../core/tests/talk/contested.rs), and [area corrections](../../core/tests/goal_suite/goal_watch.rs). The seven acceptance cases above are design examples. No test has run them. Each implementation issue must turn the cases it covers into tests. [The graph lookup issue](https://github.com/lina-system/lina/issues/1536) must report its integration evidence separately.
