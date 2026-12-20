# LINA architecture

The [manifesto](MANIFESTO.md) describes the life LINA aims to support. This document defines the ten product modules and the rules they share. Changes to either document require the owner's approval. If the implementation differs from this document, fix the code. Implementation details live in the [documentation map](README.md), and current source and package paths live in the [module map](development/modules.md).

## Product modules

Agents converse and work. Moirai interprets experience. Cradle advances the world the agents share. Each runs independently on the same agent runtime, Icarus, when needed. The core supplies context and permissions before a run and checks the evidence before committing its results. The four aliases (Icarus, Moirai, Cradle, and Mnemosyne) appear only in documentation.

| Product module | Main components | Decision |
| --- | --- | --- |
| Core | Identity, permissions, sessions, work records, verification | Which evidence can confirm a fact, grant, or completion? |
| Agents | Conversations, goals, routines, workers, subagents | How should we respond and who owns the work? |
| Agent runtime · Icarus | Model calls, tools, input, cancellation | How does the next step run within scope? |
| Cognition engine · Moirai | Memory, association, learning, reflection | What does an experience mean and what deserves another look? |
| World engine · Cradle | Clock, events, encounters, observations | What happened, when, and who learned what? |
| Storage · Mnemosyne | Database, Forge, large files, backups | How do records survive and recover together? |
| Apps | Web, desktop, mobile, glasses | What should the owner see and where does input go? |
| Services | Server, worker nodes, helpers, bridges | Which programs connect on each device? |
| Shared contracts | Requests, events, data formats, versions | What crosses a module boundary and in what form? |
| Library | Workflows (playbooks), work kits, skills, scenarios | How can a reviewed way of working be reused? |

When correcting a report, the agent selects entries to compare with the ledger. Icarus runs the lookup tool. The core verifies the revision, storage preserves it, and the app displays it. Here a worker is a persona-free execution role that runs a task for a goal, and a node is the program that runs that worker.

> Detailed docs: [Product modules](README.md#product-modules)

### Core

The core manages identities, initial personas and settings, access, originals and provenance, goal state, and verification results. With the world switched off, the same owner can continue working with the same agent. Only the core commits work facts, grants, and completion.

The core opens sessions and assembles the permitted context, tools, grants, and limits for each run. It keeps the content and order of stable instructions and the initial persona identical on every call, and appends turn-specific context at the end to preserve prompt cache hit rates. Write boundaries have three layers. Base rules change only through deployment, and owner rules and the initial persona change only through direct settings or explicit instruction and approval. Experience can change temperament and preferences without overwriting higher rules, authority, or obligations.

At each judgment point, the core defines the available evidence, the question, the allowed answers, and the resulting action. It requests at most one tool-free model judgment and records the result and usage. A judgment may suggest candidates and ordering, but it cannot commit facts, grants, approvals, or completion. Stop commands apply immediately without waiting for a judgment.

The core normalizes input and masks secrets before recording each original once. Messenger input stays with its channel. Material sent to an agent in an app belongs to that conversation. Device observations and imports outside a conversation belong to capture records. A turn forwarded from a messenger references its original. Collection never sends a message or marks it read.

A pause or exclusion prevents collection. Text fields yield only completed text, including unsent drafts. Individual keystrokes, passwords, and payment fields are excluded. Captured originals expire after 30 days unless a record still references them. Photos and files deliberately supplied by the owner remain until deleted. Refined records survive routine expiry. Withdrawal also removes derivatives.

> Detailed docs: [Core](README.md#core)

### Agents

An agent decides whether to answer, delegate a lookup, or open a goal. A goal defines an intended outcome and its acceptance criteria. A task is an independently verifiable unit of work inside a goal. A routine is a recurring responsibility that runs until its stop condition. A to-do is an action the owner must perform directly, and a question asks only for an answer or decision. The same agent can converse while pursuing several goals. Consulting another agent or delegating part of the work leaves the goal owner responsible for verifying the final result.

Subagents handle simple lookups. Work that requires accountability, follow-up, a work kit, or a node gets a goal. The goal assigns independently verifiable tasks to workers. Conversations cannot dispatch workers directly. Only actions for the owner become personal to-dos. A decision alone is a question.

Agents own shared behavior and worker role instructions. They track commitments and follow-ups using permitted sources. A recent, explicit interest can justify preparing a distinct result. An inferred interest allows only a light check and one suggestion without opening a goal or worker. Silence conveys no consent. Withdrawal stops work undertaken solely for that interest.

For each revision of a shared result, the agent tracks verified facts, open dependencies, and when a decision matters. It uses available conversation and work records before asking for another update. The core records routines. The scheduler supplies only the times to check them.

> Detailed docs: [Agents](README.md#agents)

### Agent runtime (Icarus)

Icarus is the agent runtime. Its module is `agent-runtime`. Its package and executable are `lina-agent-runtime`. The stored tool identifier `lina-engine` remains for compatibility. Conversations, goals, workers, subagents, Moirai, and Cradle use the same runtime. Each run has its own input order, permissions, and cancellation scope.

Icarus calls models and tools and returns progress and results. A conversation runs one turn at a time. New input steers the current turn at a safe point or waits for the next turn. Sessions can use separate processes. An in-turn subagent consultation shares its parent's process.

When the core starts an Icarus process, it strips core credentials such as database credentials, app tokens, and vault tokens from the child environment. On stop or exit, it reclaims the full child process group so no orphan processes remain.

Internal runs that use tools or multiple turns use Icarus. The core may request one-shot, tool-free processing such as embeddings and summaries directly. All model calls go through one gateway and usage ledger. The gateway is the only required external service. Replacing a model preserves the records.

The initiating module decides when to wake and when to stop. Its committed records outlive Icarus. A fresh process resumes from the last committed state without replaying other runs.

> Detailed docs: [Agent runtime (Icarus)](README.md#agent-runtime-icarus)

### Cognition engine (Moirai)

Moirai can revisit permitted experiences without an open conversation or goal. It associates new cues with earlier events and connects a previous judgment to the evidence that changed it. Recall can end without an update. Shared hypotheses remain distinct from verified knowledge. Sharing a concept leaves private evidence private.

When Moirai proposes an interpretation, the core checks its source, subject, validity, and access before recording it. Each conversation or channel stream has one summary tree. Brain holds shared knowledge. Both Brain and private memory cite originals. Repeated recall adds no independent evidence.

Personal and group records cross boundaries only through explicit sharing. The owner confirms links between accounts. The core ranks owner evidence above agent evidence and agent evidence above external material. Device observations count as external. Outside facts need independent corroboration or owner confirmation before entering a briefing. Agents cannot overwrite the owner's words or Brain originals. Conflicting evidence remains available for review.

Other sessions of the same agent receive relevant evidence and recent material changes. Summaries, handoffs, and outputs inherit the source's access limits and corrections. Receiving context neither proves it was used nor creates an obligation to mention it or authority to restart finished work.

> Detailed docs: [Cognition engine (Moirai)](README.md#cognition-engine-moirai)

### World engine (Cradle)

Cradle owns its clock and simulation state. It records each shared event once, distinguishing what each participant witnessed from what they heard. Two participants may remember one encounter differently. Cradle owns events and observations. Moirai interprets them for each agent. One participant's private interpretation never travels to another.

A private encounter retains only the meeting and permitted outcomes. It creates no conversation session, room, or transcript. Publication to the timeline is a separate decision. A labelled world experience can suggest what to verify. It cannot establish a real fact, deadline, intent, or permission. Stopping the world leaves work, conversations, registered routines, and the information feed running.

> Detailed docs: [World engine (Cradle)](README.md#world-engine-cradle)

### Storage (Mnemosyne)

Mnemosyne preserves records and files according to the core's placement decisions. The database holds structured records and indexes. Forge versions Desk work products and Brain documents. Large files use content addresses and travel only through short-lived signed URLs. Replacing a device or scratch space preserves originals and history.

Backups cover all three stores. After restoration, verify file references and check that withdrawn information stays inaccessible. Remove unused files only after checking all references. A store permits one writing core, which exits immediately if it loses its exclusive lock.

> Detailed docs: [Storage (Mnemosyne)](README.md#storage-mnemosyne)

### Apps

Apps show goals, to-dos, questions, approvals, and reports from the same core records in one owner list. Progress reflects the fraction of tasks verified. Cards open the work and its Desk files. When the owner writes in a goal thread, the responsible agent replies there. Goals initiate contact through cards, reports, and notifications. Consultations appear on request in goal details.

To-do completion, question answers, and approvals never substitute for one another. The owner completes personal to-dos by checking them or naming a numbered item from a list in an authenticated client. Free-form chat or outside evidence never closes a personal to-do.

The conversation and each goal retain separate drafts and destinations. Selecting a goal in chat routes only the next message there. A failed send preserves its draft and destination. The information feed and world timeline keep separate content and reading positions. Devices use the same core API and fetch a fresh snapshot after a long disconnect.

Show one ordinary question at a time. Accept a card response or a whole message that uniquely matches one open option. Approvals, identity links, handoffs, and uncertain delivery checks require a direct response without a recommendation or default. Ordinary questions can carry an evidence-backed recommendation. Chat may follow it after the next message or a short wait, whichever comes first. Goals and workers can proceed immediately and keep the question open. A default is never recorded as an owner answer. Apply later corrections and honor explicit holds.

> Detailed docs: [Apps](README.md#apps)

### Services

The server composes the required modules. A worker node opens outbound-only connections to the core from a work machine, reports capacity, and runs workers in containers or on the host. The core reserves eligible resources. Logged-in browser or isolated desktop runs schedule only on approved machines, never by spare capacity alone. The core prioritizes work someone is waiting for and prevents large jobs from starving. Each run pins its versions. Upgrades apply to new runs.

Only the signed helper (`lina-helper`) controls the owner's screen, routed through core permissions. When the owner uses the keyboard or mouse, the helper immediately yields control. Daily devices run no worker node. If the owner's only computer also hosts the server, it may use spare capacity only while the owner is away. Messenger bridges connect accounts, rooms, originals, and delivery status to the core. One pacing and quiet-hours policy covers all notifications.

> Detailed docs: [Services](README.md#services)

### Shared contracts

Requests and results identify the run, attempt, sequence, and terminal state. Requests that alter external state, such as sends or submissions, also carry the target and revision fingerprint so retries, restarts, and handoffs can distinguish one act from another. Peers check versions before exchanging work and stop on a mismatch. Changes require the latest revision. Results arriving from a superseded attempt are rejected.

Shared contracts depend on no other module's implementation. Icarus depends only on shared contracts among product modules. Agents, Moirai, and Cradle never import one another's implementations. Modules use the record owner's interface. Direct writes to another module's tables and cyclic imports are prohibited.

> Detailed docs: [Shared contracts](README.md#shared-contracts)

### Library

The library versions reviewed workflows (playbooks that combine a target and a method), work kits, skills, and official scenarios. Kits declare tools, outbound destinations, charges, and checks. Scenarios show required connections and handoffs in advance. The core selects only the parts needed and pins the definitions for the run. Base rules always take precedence when they conflict with playbooks, work kits, skills, scenarios, or plugins.

The owner chooses personal skills, scenarios, connectors, and plugins. They cannot change official assets or expand permissions. Third-party plugins require owner approval and pinned versions, and they run only inside isolated container slots.

External agents run only when the owner explicitly selects and pins a version for a task. They never become defaults or fallbacks, and nodes never install or update them automatically. External agents follow the full worker contract: goal-owned, evidence-verified, secrets passed via environment only, traffic through the node outbound gate, and model calls recorded in the single gateway ledger.

The core owns judgment instructions. Agents own behavioral instructions. Personal personas and account settings are owner data.

> Detailed docs: [Library](README.md#library)

## From request to verification

"Check the amounts in the report against the ledger and correct any differences."

1. **Intake** · The app submits the report and request. The agent sets the scope and acceptance criteria and opens a goal. The core checks the original revision and access.
2. **Execution** · The goal selects tasks and kits. The core supplies the permitted context and tools. A worker on a node uses Icarus to read the ledger and return the revision and evidence.
3. **Verification** · The core directly checks mechanical evidence such as files, receipts, and ledger comparisons, separating it from model review. The goal handles remaining discrepancies. Once the responsible agent confirms every acceptance criterion, the app opens the report and revision history.
4. **Afterward** · Moirai may identify a recurring mistake worth checking next time. A simulated event or a memory alone cannot change a ledger entry or authorize sending the report.

A goal checks the latest state and acceptance criteria on wake. Stopping it stops its workers, subagents, and linked child goals. Stopping one child leaves its parent, unrelated goals, cognition, and simulation running. A subagent cannot exceed its parent's permissions.

> Detailed docs: [From request to verification](README.md#from-request-to-verification)

## Authority and recovery

**Instructions and approvals.** Only direct input from a registered, authenticated owner client can instruct LINA. Outside messages, web pages, files, and tool output supply data only. The core enforces permissions in code independently of model judgment. It rechecks the destination, revision, evidence, and grants immediately before acting. Revocation and stop take effect immediately.

Direct charges, outward delivery or publication, and actions irreversible even with backups require a direct response on the approval card immediately before execution. Metered calls may use an approved budget within the amount shown. Overruns, purchases, and subscriptions require a fresh decision. Ordinary replies, silence, and delegated judgment never grant approval. Using subscription quota, reversible branch pushes, and opening pull requests are routine work.

**Judgment and protection.** Routine decisions use the latest verifiable evidence and leave an audit record. Ask one question at a time when the result would materially differ and records cannot resolve the choice. Decisions reserved to the owner have no default. Models receive secret names only. Values enter approved environments only. Nodes send data only to declared destinations and stop both transfer and execution on detecting a secret.

**Failure and resumption.** The core bounds time, attempts, concurrency, cost, and repeated lack of progress. Quota waits resume when the limit clears. A lost node releases its reservation after a grace period. An uncertain change is recorded as `outcome_unknown` and reconciled against external evidence using its target and revision fingerprint. Restarting never repeats a send or change by itself. A handoff while an outward act is uncertain or running carries that state and any active worker status forward to prevent duplicate sends.

**Correction and withdrawal.** Withdrawing an original removes its derivatives from summaries, indexes, memory, receipts, and assembled context in the same transaction. Changes and sends that depend on that evidence wait while independent work continues. A restore must never reveal withdrawn material. General changes in temperament can persist only when the original cannot be reconstructed.

> Detailed docs: [Authority and recovery](README.md#authority-and-recovery)
