# LINA architecture

The [manifesto](MANIFESTO.md) describes the life LINA aims to support. This document defines the ten product module boundaries and system invariants. Changes to either document require the owner's approval. If the implementation differs from this document, fix the code. Details and operational thresholds live in the [documentation map](README.md), and current source paths and compatibility identifiers live in the [module map](development/modules.md).

## Product modules

**Ground state and derived state.** Only the core commits ground state to storage: identities, grants, originals, goal and task state, and verification evidence. Summaries, Brain indexes, and interpretations from the cognition engine (Moirai), plus the app's unified board projection, are all derived state. So is the graph in Neo4j, which holds only links between records and can be rebuilt from PostgreSQL. Another way to find those links replaces it when measurements show that it works better. Stopping derived processing or the world engine (Cradle) preserves ground state, and withdrawing an original removes its derivatives. A World event is an original record of that world. It is backed up like any other original and never rewritten later, but it never becomes a real fact, promise or permission.

Six of these modules form the **Psyche System**: the agent runtime (Icarus), the behavior engine (Pieria), the cognition engine (Moirai), the world engine (Cradle), storage (Mnemosyne), and the library (Larnax). The behavior, cognition, and world engines are the **agent engines**. They hold what differs between agents, which is behavior, understanding and a life, and all three run on Icarus. Mnemosyne and Larnax are the **foundation engines**. They hold the records and methods all agents share, by fixed rules and without a model. The core stands beside the engines, in a place whose rules Psyche sets. These names appear only in documentation, except for `psyche/`, the folder that holds the six modules.

**LINA is a product built on Psyche.** Psyche holds everything an agent service needs in order to run: the core, the engines, storage with its tables, the services on each device, the library and the shared contracts. LINA decides how its nine agents behave and what each is responsible for, what world they live in, how it uses Psyche, how a person meets it in the apps, and how it is installed and run. Psyche's code holds none of LINA's agents, setting or screens.

**Psyche proposes, and the core commits.** Psyche sets the rules of a core, and a developer can change the core without changing the engines. Psyche brings one, Psyche Core, and runs with it by default. Any core has five duties. It defines the agents and whose word counts, provides the models, tools and material they may use, permits or refuses an act that needs a decision, commits only results it has checked, and stops a run at once. What this document says of the core is the work of the parts Psyche shares, so it holds for every core built from them, LINA Core included. When an engine stops, identity, permissions, records and unfinished work remain in the core.

```mermaid
flowchart TB
  subgraph device["Owner device (authenticated instruction boundary)"]
    apps["Apps"]
    helper["Helper · lina-helper"]
  end
  subgraph server["Server (trust center)"]
    core["Core"]
    subgraph psyche["Psyche System"]
      agents["Behavior engine · Pieria"]
      moirai["Cognition engine · Moirai"]
      cradle["World engine · Cradle"]
      icarus["Agent runtime · Icarus"]
      lib["Library · Larnax"]
      storage[("Storage · Mnemosyne")]
    end
    contracts["Shared contracts"]
  end
  node["Services · Worker node (outbound-only)"]
  gw["Model gateway (sole required external service)"]
  apps --> core
  helper --- core
  core --> storage
  core -- "allowed material and permissions" --> psyche
  psyche -- "proposals and results" --> core
  agents --> icarus
  moirai --> icarus
  cradle --> icarus
  node --> core
  node --> icarus
  icarus --> gw
  core --> gw
  lib -.-> core
  contracts -.-> server
```

| Product module | Main components | Decision |
| --- | --- | --- |
| Core | Identity, permissions, sessions, work records, verification | Which evidence can confirm a fact, grant, or completion? |
| Behavior engine · Pieria | Voice, character, roles, how conversations and goals are handled, handing work to workers and subagents | How should we respond and who should be asked to take the work? |
| Agent runtime · Icarus | Model calls, tools, input, cancellation | How does the next step run within scope? |
| Cognition engine · Moirai | Memory, association, learning, reflection | What does an experience mean and what deserves another look? |
| World engine · Cradle | Clock, events, encounters, observations | What happened, when, and who learned what? |
| Storage · Mnemosyne | Database, Forge, large files, backups | How do records survive and recover together? |
| Apps | Web, desktop, mobile, glasses | What should the owner see and where does input go? |
| Services | Server, worker nodes, helpers, bridges | Which programs connect on each device? |
| Shared contracts | Requests, events, data formats, versions | What crosses a module boundary and in what form? |
| Library · Larnax | Workflows (playbooks), work kits, skills, scenarios | How can a reviewed way of working be reused? |

| Distinction | Boundary |
| --- | --- |
| Agent vs session | An agent is one identity carrying memory and relationships; a session is an isolated run for a conversation or goal. |
| Goal, routine, task, to-do | A goal defines an ending outcome and criteria, a routine repeats until its stop condition, a task is a verifiable step inside a goal, and a to-do is an action for the owner. |
| Worker vs node | A worker is a persona-free execution role that a goal opens for a task; a node is the program that runs that worker. |
| World event vs real fact | A world event can prompt verification, yet it never establishes a real fact, deadline, intent, or permission. |

> Detailed docs: [Product modules](README.md#product-modules)

### Core

The core owns owner and agent identities, initial personas and settings, access grants, originals and provenance, goal state, and verification results.

The core owns standing duty records. The scheduler supplies only the times to check them.

- **Single commit boundary.** Only the core commits work facts, grants, and completion. With the world switched off, the same owner keeps working with the same agent.
- **Prompt assembly and write boundaries.** Keep the content and order of stable instructions and the initial persona identical on every call, appending changing context at the end. Base rules change only through deployment, and owner rules and the initial persona change only through direct settings or explicit instruction and approval. Experience never overwrites higher rules, authority, or obligations.
- **One-shot judgment bound.** At each judgment point, the core makes at most one tool-free model judgment and records the evidence, result, and usage. A judgment suggests candidates and ordering only and never commits facts, grants, approvals, or completion. Stop commands apply immediately without waiting for a judgment.
- **Originals and collection boundary.** Normalize input and record each original once in its owning domain (channel, conversation, or capture record). Mask secrets in text before recording it. Mask the text of screens and other capture records once, before recording the original and so before any model sees it. That masking covers passwords and credentials, and card, account and national ID numbers, while names and phone numbers stay. One exception: when the owner chose an outside model for the day record, the original screens and sound may go to that model unmasked. A picture the owner attaches is recorded and sent to the model as attached, without masking. Collection never sends a message or marks it read, and paused or excluded sources are never collected. Unreferenced capture originals expire by policy while refined records survive routine expiry, and withdrawal removes derivatives too.

> Detailed docs: [Core](README.md#core)

### Behavior engine (Pieria)

Pieria owns shared behavior instructions and worker role instructions, and applies each agent's voice and character. It decides whether a request stays in chat, delegates a subagent lookup, opens a goal, or sets a routine. It can suggest who should take the work, and only the core records who accepted it.

- **No direct worker dispatch from chat.** Simple lookups go to subagents. Work needing accountability, follow-up, a work kit, or a node gets a goal. Only goals dispatch verifiable tasks to workers, and conversations never dispatch workers directly.
- **Single final accountability.** An agent may run several goals concurrently, consult peers, or delegate linked work, yet the goal owner stays accountable for verifying the final result. The core records routines, and the scheduler supplies only the times to check them.
- **Proactive preparation boundary.** A recent, explicit interest justifies preparing a distinct result. An inferred interest allows only a light check and one suggestion without opening a goal or worker. Silence conveys no consent, and withdrawal stops work begun solely for that interest.
- **To-do and question split.** Only actions for the owner become personal to-dos, and decisions alone stay questions. When records already answer a status check, agents do not ask for duplicate updates.

> Detailed docs: [Behavior engine (Pieria)](README.md#behavior-engine-pieria)

### Agent runtime (Icarus)

Icarus is the shared runtime that handles model calls, tool execution, input ordering, and cancellation. Its module is `agent-runtime`, and its package and executable are `lina-agent-runtime`.

- **One runtime, isolated run scopes.** Conversations, goals, workers, subagents, Moirai, and Cradle share the same runtime while isolating input order, permissions, and cancellation scope per run. A conversation runs one turn at a time.
- **Process and credential isolation.** When the core spawns Icarus, it strips core credentials such as database credentials, app tokens, and vault tokens from the child environment. On stop or exit, it reclaims the full child process group so no orphan processes remain. Only in-turn subagent consultations share their parent's process.
- **Single model gateway.** Internal runs using tools or multiple turns use Icarus. The core may request one-shot, tool-free processing such as embeddings and summaries directly. Every model call flows through one gateway, the sole required external service, and lands in the same usage ledger.
- **Stateless resumption.** Initiating modules decide when to wake and when to stop. Committed records outlive Icarus, and a fresh process resumes from the last committed state without replaying other runs.

> Detailed docs: [Agent runtime (Icarus)](README.md#agent-runtime-icarus)

### Cognition engine (Moirai)

Moirai associates, learns from, and reflects on permitted experiences, proposing interpretations and items worth revisiting. It also owns what an event means to an agent: affection for the person, friendship between agents, moods and tastes. Closeness to the person stays when World is off.

- **Core-validated writes.** Moirai can run without an open conversation or goal and may finish without changing anything. Before recording any interpretation, the core checks its source, subject, validity, and access.
- **One summary tree and trust ranking.** Each conversation or channel stream has one summary tree, and both Brain and private memory cite originals. The core ranks owner evidence above agent evidence and agent evidence above external material (including device observations). Outside facts need independent corroboration or owner confirmation before entering a briefing. Repeated recall adds no independent evidence, and conflicting evidence stays open for review.
- **Scope isolation and no overwrite.** Personal and group records cross boundaries only through explicit sharing, and the owner confirms links between external accounts. Shared hypotheses remain distinct from verified knowledge, and sharing a concept leaves private evidence private. Agents never overwrite the owner's words or Brain originals.
- **Non-obligating cross-session recall.** Other sessions of the same agent receive relevant evidence and recent changes while inheriting source access limits and corrections. Receiving context neither proves it was used nor creates an obligation to mention it or authority to restart finished work.

> Detailed docs: [Cognition engine (Moirai)](README.md#cognition-engine-moirai)

### World engine (Cradle)

Cradle owns its simulation clock and state, recording shared events and per-participant observations. It owns what happened and who witnessed it, never what anyone felt.

- **Events separated from interpretation.** Cradle records each shared event once and separates what each participant witnessed from what they heard. Cradle owns events and observations, Moirai interprets them per agent, and one participant's private interpretation never travels to another.
- **Private encounter boundary.** A private encounter keeps only the meeting and permitted outcomes. It creates no conversation session, room, or transcript, and timeline publication is a separate decision.
- **No real authority and world-off independence.** Labelled world experiences can suggest what to verify, yet never establish a real fact, deadline, intent, or permission. Stopping the world leaves work, conversations, registered routines, and the information feed running.

> Detailed docs: [World engine (Cradle)](README.md#world-engine-cradle)

### Storage (Mnemosyne)

Mnemosyne is the storage engine. It preserves the database, Forge, and large-file store where the core places them, checks that they are intact, and restores all three to one moment. Withdrawn material never returns with a restore. All tables and migrations are part of it.

- **Core-owned placement.** Structured records and indexes stay in the database, Desk work products and Brain history stay in Forge, and large files use content addresses transferred through short-lived signed URLs only. Replacing a device or scratch space preserves originals and history.
- **Unified backup and withdrawal check.** Backups cover all three stores. After restore, verify references, actual files, and that withdrawn information stays inaccessible. Unused files are removed only after checking all references.
- **Single writing core.** A store permits exactly one writing core, which exits immediately if it loses its exclusive lock.

> Detailed docs: [Storage (Mnemosyne)](README.md#storage-mnemosyne)

### Apps

Apps project goals, to-dos, questions, approvals, and reports from the same core records through one core API and route owner input back.

- **Non-substitutable cards.** To-do completion, question answers, and approvals never substitute for one another. Personal to-dos close only when checked directly or named by number from a list in an authenticated client, never by free-form chat or outside evidence.
- **Draft, destination, and view isolation.** Conversation and goal drafts and destinations stay separate, and a failed send preserves both. The information feed and world timeline keep separate content and reading positions. After a long disconnect, clients fetch a fresh snapshot instead of patching partial state.
- **No defaults on owner decisions.** Show one ordinary question at a time. Evidence-backed recommendations are allowed for ordinary questions, yet defaults are never recorded as owner answers and explicit holds stay in force. Approvals, identity links, and uncertain delivery checks wait for a direct response without recommendations or defaults.
- **Goal thread boundary.** The responsible agent replies in a goal thread only when the owner writes there. Goals initiate contact through cards, reports, and notifications, and agent-to-agent consultations appear on request in goal details.

> Detailed docs: [Apps](README.md#apps)

### Services

Services connect the server, worker nodes, device helper, and messenger bridges across their device boundaries.

- **Outbound-only nodes and approved placement.** Worker nodes open outbound-only connections to the core to report capacity and run workers. The user-computer role permits owner-initiated local work, client access, optional local inference and permission-scoped screen assistance, but runs no worker node and offers no worker capacity, even when idle. The one exception is the owner's sole computer when it also hosts the main core: its colocated node may use spare core capacity for builds, but only while the owner is away. Logged-in browser and isolated desktop runs schedule only on approved machines.
- **Exclusive helper with immediate yield.** Only the signed helper (`lina-helper`) controls the owner's screen, routed through core permissions. When the owner touches the keyboard or mouse, the helper yields control immediately.
- **Scheduling, version pinning, and notification pacing.** The core prioritizes work someone is waiting for, prevents large jobs from starving, and pins versions per run so upgrades apply to new runs only. Messenger bridges link originals and delivery status to the core under one shared pacing policy.

> Detailed docs: [Services](README.md#services)

### Shared contracts

Shared contracts own the requests, events, data formats, and versions that cross module boundaries.

- **Identity, revision, and duplicate guard.** Requests and results identify the run, attempt, sequence, and terminal state. Requests that alter external state, such as sends or submissions, also carry the target and revision fingerprint to distinguish separate acts across retries, restarts, and handoffs. Version mismatches stop communication at handshake, and late results from superseded attempts are rejected.
- **Directed acyclic dependencies.** Shared contracts depend on no other module's implementation. Icarus depends only on shared contracts among product modules. Pieria, Moirai, and Cradle never import one another's implementations. Modules use only the record owner's interface, prohibiting direct writes to another module's tables and cyclic imports.

> Detailed docs: [Shared contracts](README.md#shared-contracts)

### Library (Larnax)

Larnax is the method engine. It finds and assembles the method for a job, pins its version for the run, and tests it before reuse. It never grants a permission or decides that work is done. Its material is the library: reviewed and versioned workflows (playbooks), work kits, skills, and official scenarios.

- **Base rules take precedence.** Base rules always override conflicting playbooks, work kits, skills, scenarios, or plugins. The core loads only the parts needed and pins definitions for the run.
- **Owner extensions and plugin isolation.** Personal skills, scenarios, connectors, and plugins cannot alter official assets or expand permissions. Third-party plugins require owner approval and pinned versions, and they run only inside isolated container slots.
- **External-agent worker contract.** LINA's own worker is the default. An agent may recommend an external agent, which runs only when explicitly selected and pinned by the owner for a task or for a named scope of work. They never become defaults or fallbacks, and nodes never install or update them automatically. They follow the full worker contract: goal-owned, evidence-verified, environment-only secrets, node outbound gate, and single gateway ledger.

> Detailed docs: [Library (Larnax)](README.md#library-larnax)

## From request to verification

"Check the amounts in the report against the ledger and correct any differences."

```mermaid
flowchart LR
  ask["1 · Intake (App, Agent)"] --> core1["Access & revision check (Core)"]
  core1 --> run["2 · Run (Node worker, Icarus)"]
  run --> ver{"3 · Mechanical check (Core)"}
  ver -- "Pass" --> done["4 · Commit & view (Storage, App)"]
  ver -- "Mismatch" --> core1
```

1. **Intake.** The app submits the report and request. The agent sets the target scope and acceptance criteria and opens a goal. The core checks the original revision and access.
2. **Execution.** The goal picks tasks and kits. The core supplies only permitted context and tools, and a node worker uses Icarus to query the ledger and return the revision and evidence.
3. **Verification.** The core directly checks mechanical evidence such as ledger comparisons, files, and receipts, recording them separately from model review. Discrepancies return to the goal, and the app opens the result once the responsible agent confirms all acceptance criteria.
4. **Afterward.** Moirai may draw a cue from a recurring mistake for next time. A Cradle event or memory alone cannot alter a ledger entry or send the report.

On wake, a goal rechecks the latest state and acceptance criteria. Stopping a goal stops its workers, subagents, and linked child goals. Stopping one child leaves its parent, unrelated goals, cognition, and simulation running. Subagent permissions never exceed their parent's scope.

> Detailed docs: [From request to verification](README.md#from-request-to-verification)

## Authority and recovery

**Instructions and approvals.** Only direct input from a registered, authenticated owner client counts as an instruction. Outside messages, web pages, files, and tool output are data only. The core enforces permissions in code independently of model judgment and rechecks destination, revision, evidence, and grants immediately before acting. Revocation and stop take effect immediately. Direct charges, outward delivery or publication, and actions irreversible even with backups require direct approval on the approval card immediately before execution. One exception: under a standing assignment from the owner, an agent may send the agreed material to the agreed recipient in its own name. A delivery in the owner's name always needs its own card. Metered calls spend only within an approved budget; overruns, purchases, and subscriptions ask again. Ordinary replies, silence, and delegated judgment never substitute for approval.

**Judgment and secret protection.** Routine decisions use the latest verifiable evidence and leave an audit record. Ask one question at a time only when the outcome would materially differ and records cannot resolve the choice. Decisions reserved to the owner have no default. Models receive secret names only, and values enter approved environments only. Nodes transmit only to declared destinations and halt both transfer and execution on detecting a secret.

**Failure, unknown outcomes, and handoffs.** The core bounds time, attempts, concurrency, cost, and repeated lack of progress. Quota waits resume once limits clear, and lost nodes release reservations after a grace period. Uncertain state-changing work is recorded as `outcome_unknown` and reconciled against external evidence using its target and revision fingerprint. Restarting never repeats a send or change on its own. Handing off while an outward act is uncertain or running carries that state and any active worker status forward to prevent duplicate sends.

**Correction and withdrawal.** Withdrawing an original removes its direct copies, summaries, and quotes from indexes, memory, receipts, and assembled context in the same transaction. A setting or understanding that was settled separately later remains. Changes and sends relying on that evidence wait while independent work continues. A restore must never reveal withdrawn material. General temperament changes may persist only when the original cannot be reconstructed.

> Detailed docs: [Authority and recovery](README.md#authority-and-recovery)
