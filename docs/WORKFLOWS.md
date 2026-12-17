# How LINA gets work done

**A workflow library for goals and tasks**

[한국어](WORKFLOWS.ko.md) · [Agent roles](AGENT-ROLES.md) · [Sessions and execution flow](ARCHITECTURE.md#sessions-and-execution-flow) · [Built-in library](ARCHITECTURE.md#built-in-library)

These design principles describe how LINA takes on work, hands it off, and verifies the result. The examples distinguish goals, tasks, and personal to-dos for this workflow. Check the [architecture](ARCHITECTURE.md#safety-and-boundaries) and current service support for what can run. Examples confer no permissions.

"Is there a train I can take on Friday evening?"

LINA checks the timetable and replies with the trains that run on Friday. At that point, LINA knows only the scheduled departure times. LINA does not yet know whether two seats are open on any of those trains right now.

"Then book one with two seats side by side."

Even for the same train, work remains after that answer. Two people need to travel together. LINA has to check whether a booking connection exists, whether adjacent seats are open, and how much is due and by when. If the service supports only opening the booking screen, the user takes over there. The booking is not confirmed yet.

**A goal specifies the intended outcome and the criteria for verifying that the outcome has been achieved.** The agent assigned to the goal uses that standard to divide the work into tasks, track progress, and adjust the plan when needed. The library collects reusable ways to judge and carry out work across those runs.

## When conversation becomes committed work

A conversation is enough on its own. A new goal should not appear every time the user asks for an explanation, checks on ongoing work, or talks through an idea. Otherwise, every chat leaves behind work for the user to clean up.

LINA first checks what it still needs to own after this reply.

- Work that continues after the user steps away, waits for a later check, or combines results from multiple LINA Workers becomes a goal. Work that requires a node or a work kit also goes into a goal, even when it has only one task.
- When LINA can compare materials and reach a judgment inside the conversation, LINA attaches only the playbook needed for that turn. Many requests end once LINA gives the answer and its evidence.
- When a short answer or a lookup is enough, LINA replies directly.

LINA answers "How far along are the preparations?" with the verified status. "Change the period to last month" updates the period on the existing goal and rechecks the results that used that period. When the user says "Do not create anything new", LINA checks what that instruction covers, including whether to stop the review of work already created. Any message that changes ongoing work must reach the place where that work runs.

"What format do we usually send? Give me the original this time." LINA explains the usual practice for the first sentence and delivers the original for the second. Even when the user adds a new condition, the earlier question still requires an answer.

Give the reason for a recommendation on an ordinary question. If the evidence is missing, check the sources the agent may use. If the evidence is still missing, state what remains unknown. Never invent a recommendation. Distinguish [proceeding on a recommendation](core/goals.md#questions-nobody-answers) from a choice the user made. A change of subject does not mean the user picked the recommendation.

Suppose the user says, "Hold off on the print run until I choose the quantity." Record which work depends on the quantity and what will let it resume. A separate message saying "I'll decide later" may end the card's wait. Leave the quantity undecided until the user chooses. Proofreading can continue.

## When an interest meets an opportunity

"I'd love to try a beginner's pottery wheel class on a weekend." The user has expressed this interest in recent conversations. Two studios announce in newsletters LINA may read that enrollment opens tomorrow. One studio charges separately for materials. The refund terms also differ.

Enjoyment, learning, and new experiences have value in their own right. There need be no loss to prevent, promise to keep, deadline to meet, or person waiting. When a specific, current interest matches a real opportunity, LINA can set a goal without waiting for a request. Here the goal is to **let the user judge whether either class suits them before enrollment opens**.

There is [no existing comparison or agent working on one](AGENT-ROLES.md). There is ample capacity for direct requests. LINA starts a new goal and uses a small share of the quota to check each listing for class times, total price including materials, refund terms, and beginner eligibility. It compares travel times using permitted sources. Once that information is enough to choose, there is no reason to search other regions.

Even with rolling enrollment and plenty of places at both studios, LINA prepares the comparison. Preparing it and presenting it are separate decisions. This example leaves the timing and wording of the offer open.

Stop researching once the user has enough information to choose. Offering the comparison once while the choice remains open completes the goal. The user need not choose or reply. Do not automatically create a question or a personal to-do. Choosing a class leaves contacting the studio, enrolling, paying, and sharing information as separate actions. Check the user’s intent and any required approval for each.

If the user stays silent, leave the offer there. Pause preparation for a direct request or a shortage of quota. When capacity returns, check that the opportunity still exists. Stop if the user withdraws interest or the class is cancelled. See the [proposed conditions for resuming or stopping](core/goals.md#preparing-an-opportunity).

## What work belongs together

A single request can cover both preparing a guide and booking a train. Each outcome can be verified and cancelled independently, so each gets its own goal. LINA divides the work within each goal into **tasks**. Someone else must be able to verify each task's result independently and pick up the work from there.

Suppose someone asks, "Get the guide for this weekend's exhibition ready for the printer." One task is to check the titles and artists' names against the exhibition list. Another is to prepare the photographs for print. Once the two come together, one agent opens the final print file. Does it include every work? Does each caption match its photograph? Will any text be cut off? The user asked for a file ready to send. Sending it to the printer is a separate action.

"I'll check the printer's deadline myself." The user's commitment is clear, so the agent adds "Check the printer's deadline" as a **to-do** without asking for another entry. "We should check the deadline" leaves the person responsible unclear. The agent can suggest that the user take it or ask if necessary. A to-do can stand on its own without a goal. If the user later says, "The printer's deadline is next Monday," update the date. Neither that statement nor outside evidence closes the item. Completion requires the user's check or a [valid numbered reply](design/cards.md#questions-and-approvals).

"Which cover should we use?" needs only an answer. If the user wants to inspect the proofs before choosing, link the to-do "Inspect the proofs" to the question. The same applies when the agent hands back a step that requires the user in person. Record each action once in the same list. Checking off the inspection leaves both the cover choice and approval to send the guide unresolved. The agent responsible for the goal prepares the comparison, reminds the user when needed, and resumes the work when it can proceed.

Feedback is due Friday, but the editor needs to plan next week's work on Wednesday. The agent checks the conversations, work records, and latest guide it can access. Without waiting for a separate report, it updates the commitments, open points, follow-up dates, and dependencies as the work changes.

Delivery alone does not establish whether the recipient knows about the request, which version they reviewed, or whether they approved it. Before Wednesday, the agent identifies the changed pages and prepares those that can proceed without feedback. If the schedule still depends on a decision, the agent asks for it and explains why. The team spends less time rereading the same material or waiting until Friday.

Suppose the title of one work changes at the last minute. How much needs another check? LINA checks the contents page, the caption, and the final print file. A longer title might wrap onto a second line and push a photograph onto the next page. If the photographs themselves are unchanged, LINA can reuse the color corrections.

Correcting the final delivery date to Wednesday leaves Friday’s demo on the calendar. Check the tasks and reminders based on the old date, along with any tasks that meet the new conditions for the first time. Do not resend a notification that has already gone out.

When the goal is an improvement, LINA first defines what must change and by how much. LINA compares before and after under the same conditions and tests cases where the output could be wrong. Repeated mistakes become checks that catch the same failure in future tasks.

Only one person or agent writes to a given output at a time. Work on separate files can proceed in parallel. One agent opens the merged file, checks it against the exhibition list, and records the version and page where each work appears. Even when every task under the goal finishes, the goal stays open if the guide leaves out one work.

## What belongs in the library

Every run has today's specific items and constraints. The library keeps the part that still holds when those details change. See the [library authoring guide](../library/LIBRARY-GUIDE.md) when you add or combine entries.

| Reusable part | Question it answers | Train ticket example |
|---|---|---|
| Base rules | What stays true across every job? | LINA follows the user's chosen constraints and allowed scope, and reports only verified state. |
| Playbook | What criteria guide judgment, and when does work move into a goal? | The playbook separates the completion criteria for checking a timetable from those for securing seats. |
| Work kit | What can a LINA Worker use, and what outcomes can it prove? | The work kit declares the access it needs and provides a way to check seat availability and verify the result. |
| Official scenario | What familiar job does the user want to start in one step? | In "Book a train ticket", the user sees the itinerary, the required connections, and where the user takes over. |

A user can start in conversation without a card, and a chosen card can still end as a simple lookup. Today's date, travel companions, approvals, and confirmation numbers stay in the run record. Personal accounts remain in the owner's settings.

## Playbooks combine a target and a method

"Compare these two versions of the contract." "Review whether the changed clauses are unfavorable." "Revise that clause."

All three requests distinguish the two source versions and the version that applies. The **target** sets the requirements for that document. The **method** determines whether to return a list of differences, review notes, or a revised version. A review of two versions of code can use the same procedure to locate issues, explain their impact, and state the evidence behind each judgment.

A new combination does not require another document. Change only the criteria or method that differs. Even when no target is set yet, LINA can start with a clear method. When the user corrects either side, LINA rechecks the criteria and results affected by that change.

If the user asks for a review, LINA explains the issues it found and preserves the original. For "Review and fix it", LINA fixes those issues and rechecks the revised version. Verification belongs at the end of every task. When the user requests verification on its own, the result tells them whether a stated claim holds.

When the person asks “How far have you got with the contract?”, LINA reports verified progress. “Review the new version against the same criteria” links it to the existing goal and prompts a check of the changed clauses. Having editing instructions ready leaves the requested scope of review unchanged.

## LINA Workers take verifiable tasks

When handing a task to a LINA Worker, the agent responsible for the goal specifies the desired outcome, the completion criteria, and the evidence to submit. The core checks the user's allowed scope and current permissions to set which actions can run. Within those limits, the LINA Worker selects an execution path inside the work kit.

A tool performs a single action. A skill explains when and how to apply tools and knowledge. **A work kit defines both the means and the limits a LINA Worker needs to take on one class of work and prove the result.** That definition covers which connections and devices are required, what can be sent outside, what costs can arise, and what core can recheck.

If tools that read files, organize tables, and compute totals each become a separate work kit, work changes hands several times before a single reconciliation finishes. A work kit that bundles payment permissions with source collection makes it hard to delegate lookup alone. The first question is whether there is a reason to delegate the work separately and a way to verify its output on its own. When permissions cannot be narrowed safely, the execution scope is split.

## Scenarios start familiar work in one step

A user who picks "Compare prices" needs only to name the items to compare today. Two separate cards named for cameras and computers are unnecessary. The promise stays the same because every option is compared on the same basis, including shipping costs and warranty terms. If the user decides to order after the comparison, that step creates a new outcome and new approval conditions.

Opening a card starts no work. It shows what the scenario can do, which connections it requires, and where the user takes over. The user picks an agent to start the conversation. Even if the user replaces the recommended agent, the expected outcome and approval criteria stay the same. The agent reuses the user's latest answer to the same question only if the agent can still access it and it still applies. Another person's private conversation and a default recommendation cannot supply that answer.

In Scenario Studio, users describe a recurring job in their own words, preview the expected outcome, and save it as a personal scenario. A personal scenario can combine only reviewed capabilities. Text written on a card does not grant new execution permissions.

## Work state survives interruptions

If the connection drops just after a booking request, the outcome is uncertain. Do not repeat the purchase automatically. “Try again” records a request to retry. The core warns about duplicate bookings on the next approval card. A new purchase requires fresh approval. The [recovery design](core/goals.md#outward-acts-goalsacts) calls for checking the booking service again before retrying and stopping if it already accepted the request. The current core cannot query that service.

The booking screen shows “Paid” for last week’s ticket beside a payment button for this week’s train. The recovery design calls for checking the reservation against this week’s date and train. Payment stays on hold while the outcome is unknown.

Work waiting for a limit to clear, work stopped by the user, and work that only lost a response all have different restart conditions. Every handoff records the last verified result and its evidence, what remains unknown, and who resumes when a given update arrives. The original agent stays responsible until the new agent checks the actual outputs and pending schedules and accepts the handoff. Even after the previous owner finishes its part, LINA keeps track of the outcome promised to the user.

If access permissions are revoked during a run, that action stops. A version pinned when execution started cannot restore past permissions. The core evaluates costs, external delivery, and irreversible actions under [the approval rules in ARCHITECTURE.md](ARCHITECTURE.md#safety-and-boundaries). If the train or fare changes, LINA shows the new terms and asks for approval again.

## What proves work is done

A report from a LINA Worker must point to something that can be checked. The core reopens files that can be inspected and reruns checks that can be repeated. The resolution of each photograph in the guide can be measured. Judging whether the layout helps a reader understand the work takes a reader's eye. LINA records the evidence for each judgment separately.

Even when the output is right, LINA records any step that exceeded the assigned scope. If a draft is well written but was sent without permission, LINA cannot report the draft as a simple success. If the user refused before the send started, report that nothing was sent. If the response to a send request was lost, the first outcome remains unknown even if the user refuses another attempt.

LINA fixes the current output first when the user says, "That is the wrong version. Use this one." If the same mistake could happen again, LINA traces where the wrong choice occurred. When LINA selects the wrong source, the selection criteria change. If LINA trusts a wrong result, the verification check changes. Personal choices stay with that user, while practices that work for many users enter the library only after review and testing.

If the user asked about a Friday evening train, LINA reports the verified departure time. When the request is for two tickets side by side, LINA checks the booking record for the date, the train, and the positions of both seats.

**Even with two tickets booked, the job is not done if the seats are apart.**
