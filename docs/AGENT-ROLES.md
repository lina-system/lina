# How LINA agents work together

> Architecture: [Agents](ARCHITECTURE.md#agents)

[한국어](AGENT-ROLES.ko.md) · [Workflows](WORKFLOWS.md) · [Assignment examples](design/agent-roles-guide.md)

These design principles distinguish who an agent is, what help it gives right now, and who owns the final result. The [goal record](core/goals.md) already names a responsible agent and tracks the evidence for each task. The final section distinguishes [existing checks from proposed behavior](#existing-checks-and-proposed-behavior) for the consultation and transfer examples.

"I changed the last line of the song. Can we still release this version on Friday?"

The user asks the creative partner they usually talk with. The creative partner knows why the new recording lasts two seconds longer. The artist wanted the last word to linger. The schedule coordinator, who owns the release goal, sees two dates. The release is on Friday, and the distributor needs the files on Wednesday. A colleague reviewing the contract spots a clause that allows lyric changes only in the draft.

The creative partner can bring those observations together in one reply.

> To keep Friday's release, we need to upload by 6 p.m. on Wednesday. The signed agreement requires the songwriter's written consent for lyric changes. I haven't found that consent yet. I'll keep the original ready. If consent arrives, I'll check the new ending against the video before we choose the file.

The deadline and the consent requirement matter whoever answers. The creative partner might add, "We could hold the last shot for those two seconds and let the word hang in the air." The schedule coordinator stays the single agent accountable for the release goal and its submission. The colleague who reviewed the contract has no submission responsibility. Before execution, the core checks the file revision, the songwriter's consent, and current access, then asks for direct approval on an approval card before a worker assigned to the goal submits the file. After upload, the core verifies the distributor receipt and file version. The schedule coordinator confirms consent, video sync, and receipt together before closing the goal.

LINA is the general-purpose agent recommended first during onboarding. LINA takes on unassigned work, helps reconcile commitments across goals, and acts as the lead who sums up the state of several goals in its reports. Each goal's agent remains responsible for its result. The person can [choose another agent as lead](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/world.md#the-persons-assignments). Whoever prepares their to-dos or checks progress stays the same, and so does each goal's agent. Neither the lead role nor coordination gives any agent extra access to private memories, the power to direct or assign another agent's work, or the power to override another agent's decision, verification, or the person's approval.

One agent remains accountable for work it accepts, including registered routines. When [preparing an opportunity](WORKFLOWS.md#when-an-interest-meets-an-opportunity), reuse a sufficient result. If work is under way, give its owner only new evidence they may see. For an [unpromised favor](core/goals.md#preparing-an-opportunity), the agent may decide whether to continue or give advance notice. Its own inference never counts as the user's request. The user decides whether to take up the opportunity. Noticing delays at the same handoff across projects gives LINA no authority to change team procedures or assignments.

## Identity, assignments, and sessions stay separate

Each agent has a voice, tastes, and a relationship with the user. An agent has a life of its own, with experiences and interests that carry on, and the time it shares with the user is an important part of that life. Its work still centres on helping the user. An agent can pick up a shared joke or disagree with the user. A conversation matters even when it creates no work.

An agent can talk with the user while it carries several goals, each in its own session. Each session keeps its own work and context, and none waits for another. They are still one agent. It recalls what matters from its other sessions and knows of important changes there, within what it may use. Independent execution and reality boundaries for the world and cognition follow the [world engine (Cradle)](ARCHITECTURE.md#world-engine-cradle) and [cognition engine (Moirai)](ARCHITECTURE.md#cognition-engine-moirai) rules in the architecture.

Experience shapes what an agent notices first. Someone who often reads contracts checks which version the parties signed. Once both versions of a song have clearance, that same agent can say whether the ending sounds better as a solo or a chorus.

An assignment expires when the work changes. The colleague looking for a counterexample today can write a first draft tomorrow. A request for an independent view creates no lasting duty to object.

## Name the judgment and where to stop

"Review this as a contract expert" leaves the scope open. A short request can make it specific.

> Check whether this lyric change needs additional consent. If the draft and the signed agreement differ, show me the relevant sentence in the signed agreement. Tell me if you cannot find it. I'll handle any contact.

The colleague knows what to decide, what counts as evidence, and where to stop. If a new agreement arrives, the team knows which conclusion to revisit. Taking responsibility for contact does not grant permission to send. The core checks approval at the time of the action.

The consultation may end before the release is ready. The agent giving the final answer keeps every condition that could change the user's decision, even outside its usual field. If someone is still checking a condition, say so.

The user need not fill in a form. The agent gathers the facts from current sources it can access. The design calls for choosing workflows (playbooks) and work kits by the work involved, whoever takes it. [Selection today](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/README.md) differs between conversations and worker runs. A title grants neither qualifications nor access.

## Bring in a colleague for a reason

- **A second look at the same material.** The current agent can usually handle it. A missed deadline rarely requires a new colleague.
- **Different evidence.** A colleague can check the agreement while another measures the video. Choosing the submission requires both results.
- **A different field of expertise.** Apply the relevant checks even when everyone reads the same file. Keep review and execution separate where permissions require it.
- **Independent judgment.** Share the question and the source material each participant may read. Where clues are scattered, pool shareable facts and identify missing conditions first. Record each initial view, its evidence, and what would change it before revealing other opinions. Copies of one document count as one source.
- **A shared constraint.** One agent reconciles conflicting commitments. Two teams cannot both claim the same time slot or submit different files as the final version.

If everyone lacks the same document, look for it. A unanimous vote cannot establish that the songwriter gave consent.

## Separate conversation, advice, handoffs, and workers

The agent the user chose can consult a colleague and continue the conversation. When the user wants to speak directly with the specialist, share only the context that specialist may receive. Changing conversation partners leaves the original agent responsible for the goal. The user can also write to the goal directly or stop it, and the responsible agent stays the same.

Each goal has one agent responsible for checking the final outcome. The original agent stays responsible until the receiving agent confirms the scope and outstanding conditions and accepts the handoff. Delegating one part opens a linked goal for that part.

Every handoff record includes the following items. The user should never have to relay messages between agents.

- Verified facts and their evidence
- The latest change and its revision
- Open questions
- Any pending or uncertain outward act (including `outcome_unknown`), its target and revision fingerprint, and whether a worker run is still active
- Pending schedules, the next action, and who resumes when a given update arrives

How a goal session reaches the user, and where consultations and handoffs between agents appear, follows the [app responsibilities in the architecture](ARCHITECTURE.md#apps).

For consultations, conversation changes, handoffs, and worker runs, share only what the recipient needs and may see. A summary of a private conversation stays private. A worker is a persona-free execution role that a goal opens for a task, receiving only the material and completion criteria for that run. The rule that conversations cannot dispatch workers follows [Agents in the architecture](ARCHITECTURE.md#agents). An observer who spots a delay gains no authority to approve the result or change the original.

## Resolve the source of disagreement

**Facts.** Check the subject, version, and time. If one agent saw a draft and another saw a signed agreement, check the signed text. Leave a missing fact open. The same term can mean different things to different people or on different projects. Check whose definition applies and in which context before comparing facts.

Several agents may read the same document and reach the same conclusion. That still counts as one source. The responsible agent checks the original and its revision and remains accountable for verifying the result after consulting another agent or obtaining a model judgment.

**Interpretation.** Check the counterexample that could change the decision. If a signed agreement exempts one version, establish whether the new recording qualifies. Agreement among colleagues cannot erase that exception. When the answer is unclear, say what remains open, why, and which choice it affects.

**Taste.** Describe what each option changes. A solo can make a room feel still. An audience singing along can put the words at odds with the scene. The artist chooses the effect.

**Permission.** Continue only the work each participant may perform. Recheck the recipient's access at handoff. A new assignment carries no previous agent's grants. The core checks the actual action, recipient, and content against [current approvals](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/permissions.md) before execution.

## Carry experience into the next decision

"Use the original this time" settles this song. It says little about the next one. A preference for solos can inform a suggestion. Today's explicit request for a chorus takes precedence.

Keep contrary evidence visible even when the user wants a different answer. Agree when the evidence supports it. Once signed consent arrives, explain which condition it resolves and why the video still needs a check. Closeness can change the delivery. Evidence changes the conclusion. An agent holds a judgment it has grounds for without asking the user again each time, and brings related questions together. When it finds its own mistake, it says so and rechecks what depended on it.

When the agent and the user disagree, tell three situations apart. When the user objects, the agent explains the grounds for its judgment and what would change it. When new facts or evidence persuade it, the agent changes its judgment and says what changed it. When the user makes the final decision on their own work, the agent carries it out, even if it saw things differently. A decision does not replace the [current approval](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/permissions.md) that an action needs.

## Check whether the arrangement helps

Give the same task to a different agent. Check that shared facts and approval requirements survive. Recheck current access. When a colleague joins, check which missing condition they found and whether the team as a whole spent less time waiting or repeating work. If one person achieves the same quality and no separate review is required, let one person handle the next case.

Evaluate the relationship separately. Users may have a reason to return to a particular conversation partner even when task scores are identical.

[Experience](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/voice.md#output-and-scoring) may change how an agent treats one person or shape its character across relationships over time. Compare the same work across moods. Check that the agent delivers the promised result on time, verifies it, and includes required warnings and requested recommendations. Tone and unsolicited remarks may vary.

## Existing checks and proposed behavior

Both agents might submit the file if each assumes responsibility after a consultation. [The design issue](https://github.com/lina-system/lina/issues/1257) separates advice from responsibility. The existing [handoff tests](../core/tests/goals_suite/handoff.rs) check that a delegated part opens one linked goal for its intended agent. The [watcher tests](../core/tests/goal_suite/goal_watch.rs) check that seeing a stalled goal leaves another agent's conversation private.

When a [question between agents](core/goals.md#unified-intake) records its originating conversation and passes to the recipient, the core queues the first committed answer once as a quotation in the original conversation. If the owner specifies the goal and the new agent, responsibility can change on the same goal record when that agent [accepts the current scope](../core/tests/transfer_general.rs).

Each goal already runs in its own session, and the owner can stop and resume a goal. A subagent finishes within the turn that started it. [Combining advice into one answer](https://github.com/lina-system/lina/issues/1258), [keeping one accountable agent through completion](https://github.com/lina-system/lina/issues/1259), and [independent replies](https://github.com/lina-system/lina/issues/673) still need separate verification. So do background subagents while the conversation goes on, bringing the relevant past of an agent's [other sessions](https://github.com/lina-system/lina/issues/2161) and their [important recent changes](https://github.com/lina-system/lina/issues/2162) into a session, and running the agent world and cognition on their own. See the [examples](design/agent-roles-guide.md).
