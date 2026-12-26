# How LINA gets work done

**A workflow library for goals and tasks**

[한국어](WORKFLOWS.ko.md) · [Agent roles](AGENT-ROLES.md) · [Agent runtime (Icarus)](ARCHITECTURE.md#agent-runtime-icarus) · [Library](ARCHITECTURE.md#library)

These design principles describe how LINA takes on work, hands it off, and verifies the result. The examples distinguish goals, tasks, and personal to-dos for this workflow. Check the [architecture](ARCHITECTURE.md#authority-and-recovery) and current service support for what can run. Examples confer no permissions.

"Is there a train I can take on Friday evening?"

LINA checks the timetable and replies with the trains that run on Friday. At that point, LINA knows only the scheduled departure times. LINA does not yet know whether two seats are open on any of those trains right now.

"Then book one with two seats side by side."

Even for the same train, work remains after that answer. Two people need to travel together. LINA has to check whether a booking connection exists, whether adjacent seats are open, and how much is due and by when. If the service supports only opening the booking screen, the user takes over there. The booking is not confirmed yet.

Contract definitions for goals, tasks, routines, to-dos, and questions follow [Agents in the architecture](ARCHITECTURE.md#agents). A responsibility with no end, such as a check every Monday, is a [routine](core/routines.md) rather than a goal. The agent responsible for it runs each check as defined until the routine's own stop condition, and a mood is no reason to skip one.

## When conversation becomes a goal, subagent, or routine

A conversation is enough on its own. A new goal should not appear every time the user asks for an explanation, checks on ongoing work, or talks through an idea. Otherwise, every chat leaves behind work for the user to clean up.

LINA first checks what it still needs to own after this reply.

- Work that LINA must keep managing after the user steps away, wait on for a later check, or build from the results of several workers becomes a goal. Ongoing responsibility decides this, not how long the work takes. Work that requires a node or a work kit also goes into a goal, even when it has only one task. The rule that conversations never dispatch workers follows [Agents in the architecture](ARCHITECTURE.md#agents).
- When LINA can compare materials and reach a judgment inside the conversation, LINA attaches only the workflow (playbook) needed for that turn. Many requests end once LINA gives the answer and its evidence.
- When a short answer or a lookup is enough, LINA replies directly. A simple lookup or comparison stays a lookup even when it takes a while. The design runs it as a subagent in the background so the conversation can go on, and the agent brings the result into the conversation when it is ready. Today a subagent finishes within the reply that started it.

LINA answers "How far along are the preparations?" with the verified status. "Change the period to last month" updates the period on the existing goal and rechecks the results that used that period. When the user says "Do not create anything new", LINA checks what that instruction covers, including whether to stop the review of work already created. Any message that changes ongoing work must reach the place where that work runs. Each goal runs in its own session, apart from the conversation and from other goals, so none waits for another. The user can write to a goal directly, redirect it, or stop it. The conversation and other goals carry on. Goal screen display rules follow [Apps in the architecture](ARCHITECTURE.md#apps).

"What format do we usually send? Give me the original this time." LINA explains the usual practice for the first sentence and delivers the original for the second. Even when the user adds a new condition, the earlier question still requires an answer.

Recommendations, wait windows, and hold rules for ordinary questions follow [Apps in the architecture](ARCHITECTURE.md#apps) and [unanswered question records](core/goals.md#questions-nobody-answers). If evidence is missing, state what remains unknown instead of inventing a recommendation. Suppose the user says, "Hold off on the print run until I choose the quantity." Record which work depends on the quantity and what will let it resume. A message that says only "I'll decide later" can put the question card on hold. The explicit hold on the work stays in effect either way, so the quantity remains undecided until the user chooses. Proofreading can continue.

## When an interest meets an opportunity

**Explicit interest.** "I'd love to try a beginner's pottery wheel class on a weekend." The user has expressed this interest in recent conversations. Two studios announce in newsletters LINA may read that enrollment opens tomorrow. One studio charges separately for materials. The refund terms also differ. Enjoyment, learning, and new experiences justify setting a goal even without a loss to prevent or a deadline. Here the goal is to **let the user judge whether either class suits them before enrollment opens**.

There is [no existing comparison or agent working on one](AGENT-ROLES.md), and ample capacity remains for direct requests. LINA starts a new goal and uses a small share of the quota to compare class times, total price including materials, refund terms, beginner eligibility, and permitted travel times. Even with rolling enrollment and plenty of places at both studios, LINA prepares the comparison. Preparing it and presenting it are separate decisions, and this example leaves the timing and wording of the offer open. Stop researching once the user has enough information to choose. Offering the comparison once while the choice remains open completes the goal. Do not automatically create a question or a personal to-do. If the user stays silent, leave the offer there. Pause preparation for a direct request or a shortage of quota, and check that the opportunity still exists when capacity returns. Stop if the user withdraws interest or the class is cancelled. See the [proposed conditions for resuming or stopping](core/goals.md#preparing-an-opportunity).

**Inferred interest.** If LINA infers an interest the user never stated directly, it may run a light check within permitted sources and offer the suggestion at most once while the opportunity remains open. Do not open a goal or dispatch a worker for that check. Inference, an offer, or silence never authorizes follow-up work or outward actions. If the user accepts the offer, record who proposed it and what scope the user accepted. Acceptance never turns the agent's guess into a fact about the user.

In either case, choosing a class or accepting a suggestion leaves contacting the studio, enrolling, paying, and sharing information as separate actions that require their own intent and approval.

## How to split goals, tasks, to-dos, and questions

A single request can cover both preparing a guide and booking a train. Each outcome can be verified and cancelled independently, so each gets its own goal. LINA divides the work within each goal into **tasks**. Someone else must be able to verify each task's result independently and pick up the work from there.

Suppose someone asks, "Get the guide for this weekend's exhibition ready for the printer." One task is to check the titles and artists' names against the exhibition list. Another is to prepare the photographs for print. Once the two come together, one agent opens the final print file. Does it include every work? Does each caption match its photograph? Will any text be cut off? The user asked for a file ready to send. Sending it to the printer is a separate action.

"I'll check the printer's deadline myself." The user's commitment is clear, so the agent adds "Check the printer's deadline" as a **to-do** without asking for another entry. "We should check the deadline" leaves the person responsible unclear. The agent can suggest that the user take it or ask if necessary. A to-do can stand on its own without a goal. If the user later says, "The printer's deadline is next Monday," update the date. Non-substitution among to-dos, questions, and approvals, and numbered-reply completion rules, follow [Apps in the architecture](ARCHITECTURE.md#apps) and [cards](design/cards.md#questions-and-approvals).

"Which cover should we use?" needs only an answer. If the user wants to inspect the proofs before choosing, link the to-do "Inspect the proofs" to the question. The same applies when the agent hands back a step that requires the user in person. Record each action once in the same list. Checking off the inspection leaves both the cover choice and approval to send the guide unresolved. The agent responsible for the goal prepares the comparison, reminds the user when needed, and resumes the work when it can proceed.

Feedback is due Friday, but the editor needs to plan next week's work on Wednesday. The agent checks the conversations, work records, and latest guide it can access. Without waiting for a separate report, it updates the commitments, open points, follow-up dates, and dependencies as the work changes. Delivery alone does not establish whether the recipient knows about the request, which version they reviewed, or whether they approved it. Before Wednesday, the agent identifies the changed pages and prepares those that can proceed without feedback. If the schedule still depends on a decision, the agent asks for it and explains why.

Suppose the title of one work changes at the last minute. LINA rechecks only the contents page, the caption, and the final print file. A longer title might wrap onto a second line and push a photograph onto the next page, yet if the photographs themselves are unchanged, LINA reuses the color corrections. Correcting the final delivery date to Wednesday leaves Friday's demo on the calendar. Check the tasks and reminders based on the old date, along with any tasks that meet the new conditions for the first time, without resending a notification that has already gone out.

When the goal is an improvement, LINA first defines what must change and by how much. LINA compares before and after under the same conditions and tests cases where the output could be wrong. Repeated mistakes become checks that catch the same failure in future tasks.

Only one person or agent writes to a given output at a time. Work on separate files can proceed in parallel. One agent opens the merged file, checks it against the exhibition list, and records the version and page where each work appears. Even when every task under the goal finishes, the goal stays open if the guide leaves out one work.

## Work state survives interruptions, handoffs, and revocation

If the connection drops just after a booking request, the outcome is uncertain. Do not repeat the purchase automatically. "Try again" records a request to retry. The core warns about duplicate bookings on the next approval card. A new purchase requires fresh approval. The [recovery design](core/goals.md#outward-acts-goalsacts) calls for checking the booking service using the target and revision fingerprint before retrying and stopping if it already accepted the request. The current core cannot query that service.

The booking screen shows "Paid" for last week's ticket beside a payment button for this week's train. The recovery design calls for checking the reservation against this week's date and train. Payment stays on hold while the outcome is unknown.

Work waiting for a limit to clear, work stopped by the user, and work that only lost a response all have different restart conditions. Handoff responsibility transfer and required handoff records (including `outcome_unknown` status, target and revision fingerprints, active worker status, and pending schedules) follow [Agent roles](AGENT-ROLES.md#separate-conversation-advice-handoffs-and-workers). Even after the previous owner finishes its part, LINA keeps track of the outcome promised to the user.

If access permissions are revoked during a run, that action stops. A version pinned when execution started cannot restore past permissions. The core evaluates costs, external delivery, and irreversible actions under [Authority and recovery in the architecture](ARCHITECTURE.md#authority-and-recovery). If the train or fare changes, LINA shows the new terms and asks for approval again.

## What proves work is done and feeds back

A report from a worker must point to something that can be checked. The core reopens files that can be inspected and reruns checks that can be repeated. The resolution of each photograph in the guide can be measured. Judging whether the layout helps a reader understand the work takes a reader's eye. LINA records the evidence for each judgment separately.

Even when the output is right, LINA records any step that exceeded the assigned scope. If a draft is well written but was sent without permission, LINA cannot report the draft as a simple success. If the user refused before the send started, report that nothing was sent. If the response to a send request was lost, the first outcome remains `outcome_unknown` even if the user refuses another attempt.

LINA fixes the current output first when the user says, "That is the wrong version. Use this one." If the same mistake could happen again, LINA traces where the wrong choice occurred. When LINA selects the wrong source, the selection criteria change. If LINA trusts a wrong result, the verification check changes. Personal choices stay with that user, while practices that work for many users enter the library only after review and testing.

If the user asked about a Friday evening train, LINA reports the verified departure time. When the request is for two tickets side by side, LINA checks the booking record for the date, the train, and the positions of both seats.

**Even with two tickets booked, the job is not done if the seats are apart.**

## Connecting repeated work to reusable assets

The agents module owns shared behavior rules and worker role instructions. The core owns session assembly and judgment prompts. Larnax holds the parts that stay reusable when today's date and target change.

| Reusable asset | Question it answers | Train ticket example |
| --- | --- | --- |
| Skill | What reusable instructions help with a specific task? | A worker uses a timetable-reading skill to check a connection. The skill grants no account access. |
| Workflow (playbook) | Which target criteria and method guide judgment, and when does work move into a goal? | It separates the completion criteria for checking a timetable from those for securing seats. |
| Work kit | What can a worker use, and what outcomes can it prove? | It declares required access, outbound destinations, charges, and checks to verify seat availability and results. |
| Official scenario | What familiar job does the user want to start in one step? | "Book a train ticket" shows the itinerary, required connections, and where the user takes over. |

A playbook combines a target (constraints to preserve) and a method (how far to go and where to stop), so new request combinations do not need new documents. A tool performs one action, a skill explains how to apply tools, and a work kit bundles the means and limits to prove one class of outcome. Opening a scenario card starts no work, and changing the agent leaves completion and approval criteria intact. Today's date, companions, approvals, and confirmation numbers stay in the run record, and personal accounts stay in owner settings.

Authoring principles, kit splitting rules, and declarative Scenario Studio rules live in the [Larnax guide](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/LIBRARY-GUIDE.md).
