# LINA Architecture

The architecture baseline built on the [LINA Manifesto](MANIFESTO.md).

All code, comments, docs, issues, and the roadmap follow this baseline. When implementation differs from this document, the code is fixed. Detailed specs and implementation docs are indexed in [docs/README.md](README.md). Like the manifesto, this document changes only with the owner's approval.

## Design principles

### Structure and execution

1. **Agent execution in the engine, data and rules in the core**  
   The core (`lina-core`) stays running to manage memory, rules, and state. The engine (`lina-engine`) handles every agent run that uses tools or runs across multiple turns, except a worker run the goal session hands to a pinned external agent (Principle 2). The core may make one-shot model calls without tools to process data, such as embeddings, compression, and memory refinement. Whichever side calls a model, every call goes through the same gateway and lands in one usage ledger.
2. **One engine, per-session bundles, and pinned external agents**  
   Conversations, goals, subagents, and workers all run on the same `lina-engine`. Different session kinds never introduce a separate engine. Only the bundle changes, meaning the prompts, tools, and permissions the core hands over when opening a session. The one exception is a worker task the goal session hands to an external agent the owner adopted: it runs in a node's execution space under the same worker contract, and is never a default or a fallback.
3. **Evidence-based completion**  
   The core judges completion against the goal's completion conditions using evidence. A worker model saying "done" is never enough. The core directly runs mechanical checks such as tests, check scripts, and artifact verification. When content quality cannot be checked mechanically and requires model review, mechanical verification results and model judgments are recorded separately.

### Data and memory

4. **Device-independent state and versioned history**  
   The source of truth for conversations, memory, goals, and deliverables lives in core storage with versioned history. Only the core decides where data is placed in storage. Clients and work nodes are replaceable display and execution endpoints, and backup plus consistency checks keep work and memory continuous across device changes.
5. **Shared memory with scope isolation**  
   All agents share one memory system, the same engine and the same permission rules. Each agent has its own persona, relationships, private memories and interpretations of experience. Code and storage enforce these boundaries, isolate each person’s and group’s records and protect the owner’s secrets.
6. **Minimal external dependencies and model separation**  
   The only external service required to run LINA is the model gateway connecting multiple models. Models sit behind the gateway and can be swapped at any time while memory and state stay intact in core storage. External tool servers and plugins are optional, and LINA runs without them.

### Safety and boundaries

7. **Code-enforced permissions and the approval floor**  
   Whether to ask for approval or act immediately is decided in code in one place, the core's permission rules, never left to prompts or model judgment. Routine decisions outside the approval floor proceed without asking via proxy judgment grounded in the owner's recorded decisions and facts. The owner's approval is always required for three things only, called the **approval floor**. First, direct billed spending such as payments, purchases, and pay-per-use API calls. Second, actions delivered directly to other people or the public, such as email, messages, public posts, and orders. Third, actions that a backup cannot undo. Pay-per-use calls within a budget the owner approved after seeing its amount are answered by that approval; exceeding the budget, purchases, and subscriptions ask again right before execution. Routine reversible work such as using subscription model quota, pushing branches, or opening pull requests is not on the approval floor. Floor actions ask again right before execution even if allowed earlier, and neither learned memory nor proxy judgment can exempt them. Silence is not approval. An approval card accepts only an explicit response submitted on that card; ordinary chat messages never count as approval.
8. **Trust boundary between instructions and external data**  
   Only direct input from registered and authenticated owner clients counts as an instruction. External channel messages, forwarded text, web pages and search results, connector and plugin outputs, and attached or referenced external files are marked by the core as untrusted external data. Prompt-injection defense never relies on prompt wording alone. Even if a model is influenced by text inside external data or local tool output, core code blocks floor actions, rule or persona edits, and privilege escalation at the execution boundary.
9. **Core prompt assembly and write boundaries**  
   The core assembles every prompt and context sent to a model. Fixed leading context keeps the same content and order across calls, while per-turn dynamic data goes at the end to preserve prompt-cache hit rates. Prompt inputs are split into three write boundaries. System base rules change only through code releases. Behavioral rules and personas are updated only by the core from direct owner settings or explicit instructions and approval in conversation. Experience-driven state such as memory, relationships, and mood is updated autonomously by the `memory` and `world` domains, cannot override higher rules, and is injected only into slots designated by the core.

## Work, knowledge, and client contract

The agent responsible for a goal remains accountable until it verifies the outcome the person expected. The goal session plans the work, assigns tasks, and reviews results. Workers carry out their tasks and submit evidence. The core checks the conditions it can verify directly. Work saved in Desk and knowledge accumulated in Brain inform later goals.

People and teams should not have to repeat the same updates. The agent uses everyday conversations, work records, and work products it may access to understand progress and the context of decisions. It keeps commitments, unverified facts, follow-up dates, and dependencies current without waiting for a separate update.

The agent checks separately for evidence of delivery, awareness of the request, review of the specific version, and approval. Feedback may be due after the next person needs to set their schedule. The responsible agent first prepares the material and coordinates the order of work within its remit. It asks only when a person’s judgment is needed and provides the relevant context. The test is whether the team as a whole spends less time waiting or repeating work.

When a real opportunity matches a specific interest the user recently expressed, enjoyment, learning or a new experience can justify a goal even without a deadline, a risk of loss, a promise or someone waiting. LINA may prepare a result on its own. It reuses sufficient results, coordinates with anyone already working on it and opens a goal only for a distinct outcome that still needs verification.

If LINA only infers an interest, it may make a brief check within existing access and suggest a goal. The check opens no goal or worker task. An inference, a suggestion or silence alone cannot authorize further work or outside action. If the user accepts, record who proposed the goal and exactly what the user accepted. Acceptance does not turn the agent’s assumptions into facts about the user.

In both cases, use only permitted sources and a small share of quota. Give direct requests and commitments priority. Stop researching once the user has enough to choose. Offer at most once while the opportunity is open. Silence prompts no reminder. Withdrawal cancels pending offers and stops work undertaken solely for that interest. Treat an answer, a personal to-do and approval for each external action such as enrollment or payment separately.

- **A goal** specifies the intended outcome and the criteria for verifying that the outcome has been achieved.
- **A task** is a unit of work within a goal whose result can be verified independently.
- **A to-do** is an action the user wants to take personally or takes over because it requires their involvement. It is separate from the steps of a task and can exist without a goal. The agent adds it automatically when the user's responsibility is clear. When in doubt, the agent suggests the action or asks only if necessary.

A request for an answer or a decision stays a question. Link a to-do to it only when the user needs to take a separate action. Record the action once and show it in the same list. Completing a to-do, answering a question, and granting approval each settle only that item. To-dos, questions, approval cards, and identity cards live in one list that `goals` owns, the owner's list, told apart by kind and linked to a goal only when one exists. Any domain opens a card through `goals`.

Every to-do has an agent that prepares the materials and reminds the user when needed. If part of a goal passes to the user, the agent responsible for the goal still owns the outcome and resumes the work when it can proceed.

```mermaid
flowchart LR
  talk["Talk · talk"] -- "open goal and to-do" --> goals["Goals, tasks, and to-dos · goals"]
  goals -- "artifacts · reports · code" --> desk["Desk<br/>active work space"]
  desk -- "refine knowledge" --> brain["Brain<br/>shared knowledge layer of memory"]
  talk -- "conversation records · refinement" --> brain
  channels["Channels · channels"] -- "outside messages · refinement" --> brain
  brain -- "briefing · search" --> talk
  brain -- "context · grounds" --> goals
  desk -. "Git versions · PRs · checks" .-> forge[("Forge<br/>internal Git server")]
  brain -. "markdown Git versions" .-> forge
```

- **Goals, tasks, and to-dos (`goals`).** This domain tracks each goal’s completion criteria and the progress of its tasks. Completed goals deliver versioned completion reports and Desk deliverables as evidence, and owner corrections or feedback after review flow back into future proxy judgments and the Brain.
- **Desk (active workspace layer).** The workspace layer on top of the Forge holding drafts, reports, code, per-area project repositories (`areas`), and unsorted intake (`inbox`). Desk is a workspace file layer connected to `goals` and `talk`, not a separate core domain. Every file supports history, diff, and restore, and files above the size threshold commit as content-hash pointers into the large-file store.
- **Brain (shared knowledge layer of `memory`).** Brain is the shared knowledge layer of `memory`, not all of it. `memory` keeps only refined data: Brain, agent-private memories, the refined summary tree, and the briefings, search, and embeddings built on them. Raw sources stay with their owners, conversations between the owner and LINA in `talk` and messages exchanged with outside messengers in `channels`, and `memory` reads them through those domains. Shared knowledge and compiled truths that the owner reads, edits, and approves live in the Brain layer synced between Forge Git markdown and database indexes. Knowledge changes take effect in Brain once their sources and scope are verified and the protection rules are satisfied. Forge history allows them to be reverted. Agents never overwrite text the owner wrote or `owner`-grade facts, and the accumulated knowledge feeds back into future conversations and goals as briefings, search results, and proxy-judgment grounds.
- **Forge (internal Git server).** A self-hosted internal Git server backing Desk code and deliverables alongside Brain markdown documents. It provides branches, pull requests and reviews, and check hooks, with external GitHub connected optionally when needed. The owner's direct edits and restores on Desk and Brain are accepted only from an authenticated owner client.
- **Automations, external channel ingestion, and proactive notices.** Owners can attach scheduled and recurring routines to agents with pause, resume, immediate run, and fire-history controls. Read-only ingestion from channels, the outside messengers such as email and Telegram that `channels` handles, captures loose ends and context so LINA can proactively send completion reports, anomaly notices, and useful suggestions via push notifications.
- **Feed and Timeline.** The Feed tab brings together news from all agents for each person, ranked by interest. It works with World off. The separate Timeline tab shows World posts and interactions, newest first. Use "Information Feed" and "World Timeline" when both need clarification. Each keeps its own reading position. Neither automatically shares content with the other.
- **Agent world.** Conversation and experience shape each agent’s relationships, closeness, mood and tastes. These can influence what the agent notices, how it interprets an event and what it chooses to do next, including whether to post on the World Timeline. Reflection need not lead to a post or an offer. Relationships, closeness, mood and tastes never alter permissions or completion rules. The agent meets deadlines, gives required warnings and requested recommendations, and completes and verifies accepted work and registered checks.

> Detailed docs: [docs/README.md#work-knowledge-and-client-contract](README.md#work-knowledge-and-client-contract)

### Client-core UX contract

Screen layouts, components, and visual styling live in separate app UI design docs under `docs/`. Eight UX contracts that couple directly to backend data models are fixed at the architecture level.

- **Unified to-do and goal board projection.** Backend ownership stays split between `goals` (goals, tasks, and the owner's list of to-dos, questions, approval and identity cards) and `permissions` (approval judgments, decision records, audits), while the core projects owner to-dos, pending question and approval cards, and per-agent active goals into a single read view for clients. Every app client (web, desktop, mobile) renders this shared board model; lightweight clients and messengers (such as glasses and Telegram) render the subset of conversation, card, and notice views their medium supports from the same core API.
- **Direct links across talk, goals, and Desk.** Conversation threads render goals, questions, approvals, and reports inline as live status cards. Opening a card jumps straight to task details, reports, and linked Desk files so the owner never copies context between screens. Selecting a goal in an agent chat directs only the next message to that goal. A successful send or cancellation of the selection returns the composer to ordinary chat. In a goal thread, subsequent messages stay with that goal. The client keeps separate drafts for ordinary chat and each goal. Filtering the list or opening a linked result leaves the draft’s destination unchanged. If delivery to that destination is unavailable, the client keeps the draft and does not send it elsewhere.
- **How each card is settled.** Owners complete their own to-dos by checking them off or by sending a numbered reply from an authenticated owner client that identifies an item in a list sent to them. Free text or outside evidence alone cannot close a to-do. A clarification question (`clarify`) accepts an option on the card, a reply to that card, or a message matching an option label or number in full on just one open card. Approval-floor cards require explicit approval or refusal on that card.
- **Recommendations on ordinary questions.** Only ordinary questions carry recommendations, and each recommendation needs evidence. A decision that requires the owner’s own judgment has no recommendation or default. Work that depends on it waits for a direct answer. Approvals, identity linking, handoffs, and checks on uncertain sends carry none. A chat waits until the owner’s next message or a short timeout, whichever comes first. If an ordinary question goes unanswered, work proceeds on the recommendation. Goals and workers proceed immediately and leave the question open. A default records neither an owner answer nor approval. An explicit hold on the work survives the end of the card’s wait. A different answer later corrects the default. Approval-floor and identity-linking cards wait for a direct response. A chat shows one question card at a time.
- **Kind labels on commitments.** A kind label is the short action phrase produced by combining the two routing axes classified in `talk`: what is being worked on (work target or type such as code, draft, doc, or operations) and how it is carried out (method such as write, work on, investigate, tidy, or verify). The core attaches it to the reply or card only when the agent starts work, opens a goal, shows an approval-floor card, or reads an ambiguous request one way. Plain answers, explanations, and discussions carry no label. Every client, and every messenger through `channels`, renders it for display only.
- **Verified progress and live sync.** Goal progress displays only the real ratio of tasks verified by the core, never model estimates. App clients subscribe to the core's live event stream so state stays synchronized across devices, while lightweight clients and messengers receive live updates within the surfaces they support.
- **Multimodal and cross-device input normalization.** Text, images, file attachments, URL or file references, and screen captures arriving from web, desktop, mobile, smart glasses, and Telegram are normalized by the core into one common input shape with secrets masked before entering conversations or goals.
- **The owner talks to agents; work between them stays in the background.** The owner talks with agents and rarely needs to talk to a goal session directly. The responsible agent replies in a goal thread only in response to a message the owner sent there. A goal session never initiates a chat. It reaches the owner proactively only through cards on the owner's list, reports and notices. Consultations, handoffs, and questions between goals and between agents run in the background and never appear as messages in the owner's chat. The owner sees their outcome, and the exchanges can be opened on request in the goal's details.

> Detailed docs: [docs/README.md#client-core-ux-contract](README.md#client-core-ux-contract)

## Runtime layout

```mermaid
flowchart TB
  owner(["Owner"])
  subgraph devices["Owner devices"]
    direction LR
    clients["Clients · lina-app, etc.<br/>web · desktop · mobile<br/>glasses · Telegram"]
    helper["Helper · lina-helper<br/>OS screen permissions"]
  end
  owner --> clients

  subgraph server["Server · lina-server"]
    core["Core · lina-core<br/>data · rules · permissions<br/>versions · placement"]
    library[("Library<br/>certified assets")]
    engine["Engine · lina-engine<br/>one process per session"]
    subgraph storage["Storage · local default · external optional"]
      direction TB
      db[("Database<br/>tables · vector index")]
      forge[("Forge<br/>internal Git server (code · docs)")]
      large[("Large-file store<br/>local default · external scale")]
    end
  end

  nodes["Node · lina-node<br/>runs on each work machine<br/>launches workers"]
  gateway["Model gateway<br/>only required external service"]

  clients -- "single core API" --> core
  helper -- "screen control through<br/>permissions domain" --- core
  library -.-> core
  core --> storage
  core <-- "bundles · results" --> engine
  core <-- "work dispatch · results" --> nodes
  engine --> gateway
  nodes --> gateway
  core -. "embeddings · one-shot calls" .-> gateway
```

| Component | Kind | Role |
|---|---|---|
| Clients (`lina-app`, `lina-telegram`, etc.) | Client apps and bridges | Web, desktop, mobile, glasses, and messaging bridges for owner input and display. Every client communicates only through the single core API; messenger bridges such as `lina-telegram` pass the owner's messages and LINA's deliveries through `channels` |
| Server (`lina-server`) | Deployment bundle | Server deployment unit combining `lina-core`, `lina-engine`, the library, storage, and the web app. The server machine may also run `lina-node` |
| Core (`lina-core`) | Always-on process | Central server managing memory, rules, permissions, and work dispatch |
| Engine (`lina-engine`) | Ephemeral process | Agent runtime that calls models and runs tools. Starts as one process per session with no persistent state of its own, exchanging bundles and session records with the core |
| Node (`lina-node`) | Always-on process | Daemon running one per work machine to report free capacity to the core and manage worker runs |
| Helper (`lina-helper`) | Always-on process | Separately signed companion app dedicated to OS screen reading and input control, connected directly to the core |
| Worker | Execution role *(no separate binary)* | Ephemeral run inside a node's execution space, opening and closing per task: `lina-engine` loaded with a worker bundle, or a pinned external agent the goal session chose for the task |
| Library | Static assets | Reviewed and verified certified assets (base rules, playbooks, work kits, official scenarios). Immutable at runtime; the core resolves definitions and packages only the needed subset into each session bundle |
| Storage | Persistent stores | Consists of the database, forge (internal Git server), and large-file store. Only the core decides placement |
| Model gateway | Required external service | Single egress path for engine agent calls and core embedding or one-shot calls. The only external service LINA requires to run |

> Detailed docs: [docs/README.md#runtime-layout](README.md#runtime-layout)

### Storage layout

| Store | What it holds | Persistence model | Placement and backend |
|---|---|---|---|
| Database | Conversations, memory, goals, run state, permission and audit records, vector index | Structured tables with row-level security (RLS) | Server local (default) or external DB |
| Forge | Code repositories, Desk workspace files and deliverables, Brain markdown knowledge docs | Internal Git server (branches, PRs and reviews, check hooks, version history) | Self-hosted internal Git server (default), optional external GitHub sync |
| Large-file store | Binaries, media, and large deliverables above the size threshold | Content-hash addressed object storage | Server local (default) or external object storage (S3, etc.) |

- **Placement belongs to the core alone.** Only the core decides which store holds each piece of data. Local disks used for caches, staging, and scratch work are temporary and never serve as source-of-truth storage.
- **Large files always use pointers and temporary signed URLs regardless of backend.** File payloads above the size threshold live in the large-file store by content hash, while the database and forge store only pointers. Workers and clients transfer large files only through temporary signed URLs issued by the core, either directly with external object storage or streamed through core-issued signed endpoints when using the built-in local store.
- **The core handles backups, consistency checks, and cleanup.** The core backs up the database, forge, and built-in local large-file store, and after restore verifies that references and payloads match across all three stores. Unreferenced objects and unverified staging files are garbage-collected periodically, failing closed whenever reference enumeration is incomplete. Each server has its own settings for the backup destination, schedule, and retention period.

> Detailed docs: [docs/README.md#storage-layout](README.md#storage-layout)

### Device and execution boundaries

- **Clients are input and display interfaces.** All clients talk only through the single core API. State and rules live in the core while clients render views and accept input. Any conversation started on one client continues unchanged on any other. Devices store only display caches and never let clients control the OS directly.
- **Instructions and approvals come only from authenticated owner clients.** The core accepts instructions and approval-card responses only from clients registered and authenticated by the owner. Node authentication keys and messages from external people or third-party channels never receive owner authority.
- **Clients, helpers, and nodes separate cleanly by device role.** Daily owner devices run clients and, when needed, the companion `lina-helper`, never `lina-node`. All worker jobs run on always-on dedicated work machines or a `lina-node` colocated on the `lina-server` host, returning finished outputs via Desk and clients. A signed-in browser or isolated desktop run goes only to a host approved for that workload, and spare build capacity alone never qualifies a host. When the owner's only computer is also the `lina-server` host, its colocated `lina-node` takes worker jobs only from what the core's services leave and only while the owner is away. Work machines manage their own runtime environment and OS permissions inside `lina-node`.
- **Owner-device screen control belongs exclusively to the helper.** Screen reading and input control permissions on owner devices live only in `lina-helper`. Any agent screen request routes through the core's `permissions` domain to that device's helper. The moment the owner touches the keyboard or mouse, the helper yields control immediately.

> Detailed docs: [docs/README.md#device-and-execution-boundaries](README.md#device-and-execution-boundaries)

### Concurrency and failure recovery

- **Single-core exclusive lock.** Only one `lina-core` instance attaches to a store at a time under an exclusive session lock. If the lock drops, the core exits immediately to prevent split-brain writes.
- **Crash recovery without mutating replays.** On restart after an unexpected exit, the core marks interrupted turns cleanly and records unfinished mutating tool calls as `outcome_unknown` so they are never re-executed automatically.
- **Turn serialization and steering.** Only one turn runs at a time per conversation session. New owner input arriving mid-turn either steers the active run immediately or queues for the next turn.
- **Event sequence resync and optimistic locking.** The core assigns a monotonically increasing sequence (`seq`) to every committed state change, resyncing long-disconnected clients from a full snapshot rather than partial patches. Concurrent edits across devices enforce version checks (`ETag` and `If-Match`) to block silent overwrites, and key settings retain revision history with rollback.

> Detailed docs: [docs/README.md#concurrency-and-failure-recovery](README.md#concurrency-and-failure-recovery)

## Core domains

```mermaid
flowchart LR
  talk["Talk · talk"]
  goals["Goals · goals"]
  memory["Memory · memory"]
  world["World · world"]
  perms["Permissions · permissions"]
  channels["Channels · channels"]

  talk -- "delegate long work" --> goals
  talk -- "briefing · records" --> memory
  goals -- "briefing · records" --> memory
  talk -- "persona · relationship" --> world
  goals -- "agent metadata" --> world
  talk -. "permissions · secrets" .-> perms
  goals -. "permissions · secrets" .-> perms
  memory -. "masking" .-> perms
  world -. "permissions" .-> perms
  channels -. "permissions · secrets" .-> perms
  goals -. "goal-session turns · owner chat · reports" .-> talk
  memory -. "conversation records" .-> talk
  memory -. "outside sources" .-> channels
  talk -- "replies · notices out" --> channels
  channels -. "owner messages · forgetting" .-> talk
  channels -. "forgetting" .-> memory
  memory -. "identity cards" .-> goals
  perms -. "question and approval cards" .-> goals
```

| Domain | Code and schema | Owned data and responsibilities | Connection to engine and model calls |
|---|---|---|---|
| Talk | `talk` | Conversations between the owner and LINA's agents: the turns of every session, conversation session lifecycle, two-axis request classification and routing, steering (stop and redirect), deciding when to compact and placing `memory`'s summary | Opens conversation sessions on `lina-engine` and runs goal turns in an explicit goal mode (no history replay, no compression, starting from the digest `goals` hands it). Relays user input, turn records, and streaming replies. Answers directly under base rules or selects a method (`how`) and a target (`what`) when one is known. Composes the matching playbook parts for the turn or hands work to a goal. Decides when a long conversation compacts and places `memory`'s summaries in its context; `talk` has no summarizer of its own |
| Goals | `goals` | Goals, task breakdown, run tracking, completion verification, reports, goal sessions, the owner's list (to-dos, questions, approval and identity cards), the worker contract | Wakes goal sessions for planning and review and has `talk` run their turns on `lina-engine`, and dispatches tasks to node workers (`lina-engine`). Preserves verified deliverables, code, and docs in Desk on the Forge and runs mechanical verification directly in the core |
| Memory | `memory` | Refined data only: Brain, the shared knowledge layer (Forge markdown knowledge index, compiled truths, source-linked lines), agent-private memories, the refined summary tree, briefings, semantic search, embeddings, preference and rule learning. Reads raw sources through `talk` and `channels` | Injects the fixed briefing (behavioral rules, person and relationship cards) at session start and provides search, open, and remember tools to the engine. Runs Forge Brain indexing, embeddings, and background refinement directly in the core |
| World | `world` | Agent identity and personas, relationships and closeness, mood, tastes, inner reflection, World Timeline | Injects the agent's persona and relationship or mood state into the session bundle. Runs inner reflection, state updates, and World Timeline activity as background one-shot calls or jobs |
| Permissions | `permissions` | Approval floor decisions and their records, proxy judgment, policies and rules, secret management, audit logs | Gates every engine tool and risky call beforehand (allow, block, or approval card), masks secrets before model I/O and persistence, and injects secrets only into approved execution environments |
| Channels | `channels` | Outside messengers (Telegram, KakaoTalk, LINE, iMessage, mail, Slack): accounts, rooms, room rules (included or left out, retention, where forgetting starts), every raw message received or sent, and delivery to outside messengers | Hands an owner's messenger message to `talk` as a turn that names the raw message, delivers to outside messengers what the platform's single dispatcher releases (do-not-disturb and pacing stay with the dispatcher), and starts forgetting outside sources. Connecting a channel includes every room of it by default; the owner leaves rooms out one at a time, and every included room enters `memory`'s summary tree as external, within a daily allowance. Makes no model calls of its own |

Domains are logical module boundaries inside `lina-core`, not separate processes. Each domain owns its database schema and rules, delegating only tool-using or multi-turn work to `lina-engine` sessions while allowing tool-free one-shot data processing directly in the core. Every risky call from any domain must pass through the `permissions` domain first. Code directories, database schemas, APIs, and docs all use the six names `talk`, `goals`, `memory`, `world`, `permissions`, and `channels` verbatim. Each HTTP route and engine tool belongs to the domain it serves and lives in that domain's code.

> Detailed docs: [docs/README.md#core-domains](README.md#core-domains)

### Core domain rules

- **Shared core platform separate from domains.** Cross-cutting infrastructure shared across domains, such as event streams, the model usage ledger, install settings, the single notification dispatcher (one do-not-disturb state and pacing for every delivery), push notifications to the app, the scheduler, the node registry, and the engine protocol (`wire`), lives in the shared core platform rather than being folded into a business domain. Platform code calls a domain's code and never names its tables. HTTP routes (`serve`) and engine tools (`tools`) are not platform: each belongs to the domain whose API (`docs/api/<domain>.yaml`) or tool it serves, and no domain's code names another domain's tables. Storage maintenance (backup, consistency check, removal) and startup recovery may read every schema, as Storage layout requires.
- **Scope of model judgments.** Each domain specifies the evidence it can currently access, the question, the permitted answers, and how each answer may be used. The core makes at most one call without tools and records the judgment and usage. A judgment can suggest candidates and the order in which to review them. Establishing a fact, granting permission, approving an action, and completing work each require their own rules and evidence. A stop takes effect without waiting for a judgment. If the answer is unavailable or its basis has changed, the domain applies the default procedure for that point to the latest state.
- **Proxy judgment and ownership boundary in `permissions`.** Decisions outside the approval floor proceed immediately via proxy judgment grounded in the owner's recorded decisions and facts rather than model guesswork. The core checks existing records before asking and skips questions when records already answer them. Each decision is logged to the audit trail for traceability and reversal without interrupting the owner per step; owner corrections and refusals after reviewing results become records for future judgments. Approval judgments, their records (`permissions.decisions`), proxy policies, and audit records belong to `permissions` rather than being coupled to goal plans. The cards that ask the owner live in the owner's list of `goals`: `permissions` opens them through `goals`, and `talk` shows them and relays the answers.
- **Memory layers, trust grades, and source lineage cascade.** `memory` keeps refined data and links every Brain fact, rule, and summary back to its raw source, which it reads through the source's owner: `talk` for conversations between the owner and LINA, `channels` for outside messages, both stored with secrets masked. Memory facts carry trust grades (`owner` > `agent` > `external`). External facts cannot enter briefings until corroborated across independent sources or confirmed by the owner; `owner`-grade facts and `brain` source documents cannot be overwritten by unilateral agent inference, and contradicting facts stay preserved as `contested` rather than silently deleted. Forgetting a source or leaving a channel room out (`leave-out`) starts in the source's owner, `channels` for outside messages, and in the same transaction `talk` and `memory` remove, rebuild, or withdraw what they derived from it, Brain facts and judgment grounds included. For each fact and rule, `memory` preserves its subject, scope, effective period, and supporting evidence. When evidence is corrected or withdrawn, the core rechecks decisions and ongoing work that relied on it. Until the fact is settled, the core holds changes and outgoing messages that depend on it and lets independent work continue.
- **Person-and-group isolation and boundary with `world`.** Memories stay isolated per person or group (`holder`) by default without cross-holder access unless explicitly promoted, and linking external accounts into one identity (`roster`) requires owner confirmation. Source-backed facts, events, rules, and shared knowledge belong to `memory`, while subjective agent state and expression such as identity, persona, mood, closeness, tastes, and the World Timeline belong to `world`. Identify who interpreted an event, what supported that view then and what changed it. Distinguish that history from what holds now. Recalling the same event across sessions adds no independent evidence. An agent may use its own permitted, clearly labelled World experience as a clue to what to verify. Fictional events and secondhand accounts cannot by themselves establish real facts, deadlines, intent or permission. They grant no access to another agent’s private records.
- **Minimal clarification questions.** Outside the approval floor, agents ask a clarification question only when an instruction has two readings that lead to substantially different outcomes and records cannot decide between them, or when the owner asks to be asked. Otherwise they proceed with the most reasonable interpretation and record their assumptions. Reuse the owner’s latest direct answer to the same question only while the current agent has access and the answer still applies. A previous answer cannot replace a fresh approval.
- **Secret isolation and defense in depth.** Secrets such as API keys and tokens are managed solely by `permissions`. Models and task definitions reference secrets only by name; the core resolves actual values and injects only the minimal required subset into approved execution environments. Prompts, tool outputs, and stored records mask secret values, while recognizing that transformed or encoded values can evade string masking; the node outbound gate and pre-egress secret scanning provide the hard boundary.
- **Conversation records and raw sources.** `talk` stores the conversations between the owner and LINA's agents (conversations, turns, messages, session lines, tool calls, notices, the placed summary of each conversation) and is the only domain that writes them. `channels` stores every message exchanged with outside messengers, received or sent, and is the only domain that writes them. An owner message sent to LINA through a messenger enters `channels` first and becomes a `talk` turn that names the raw message. `memory` reads both only through their owners' code.
- **Goal sessions run on talk's turns.** `goals` owns each goal session: when it wakes, what its digest holds, when it ends, and the owner input sent from a goal's screen. `talk` runs and records its turns in an explicit goal mode: no history replay, no compression, each turn starting from the digest `goals` hands it. `goals` reaches `talk` only through one named interface: running a goal-conversation turn, reading the owner's recent conversation for the digest, and posting reports, notices, and pointing messages to the owner's chat. `goals` saves the reports themselves.
- **One context-and-memory model.** Originals live in the domain that receives them: `talk` keeps the owner's conversations with LINA's agents, and `channels` keeps outside messages. Each original is forgotten where it lives. `memory` keeps one summary tree over those originals per stream (a conversation or an included room), with an index of the exact inputs each summary was built from. It also keeps the refined layer, which cites originals and never summaries: Brain, agent-private memories, and briefing cards (person and relationship cards). Every model context is a view over these rows. There is one set of summaries: `memory` builds every conversation's summary tree, and `talk` decides when a conversation compacts and places the tree's summaries in its context, keeping the recent turns as they were said. A goal wake starts from the digest `goals` builds, which may carry summary references. `open` expands any summary back to its originals within a budget and says when the result is partial. Forgetting an original withdraws it from every summary, line, vector, receipt, and assembled context in the same transaction. Worker runs keep the engine's own compaction, because a run is one long turn.
- **Continuity across sessions.** Without an explicit search, conversations and goals receive relevant history from the same agent’s other sessions and important recent changes even when unrelated to the current topic. Both respect current access, corrections and withdrawals. Count overlapping evidence once. Receiving context does not mean the agent used it, must mention it or may reopen finished work. Recalled material and summaries retain the source’s access restrictions through handoffs and in outputs.

**Glossary**

- **Channel.** An outside messenger that LINA reads or writes through `channels`, such as Telegram, KakaoTalk, LINE, iMessage, mail, or Slack. The word names nothing else: an app client, an app push notification, or a bridge program is not a channel.
- **Brain.** The shared knowledge layer of `memory`: Forge markdown and its index. It is not all of memory; agent-private memories, summaries, and search indexes are also `memory`'s, and raw sources belong to `talk` and `channels`.
- **Owner's list.** The one list `goals` owns of to-dos, questions, approval cards, and identity cards, told apart by kind. A card links to a goal only when one exists.
- **Platform.** Shared core code outside the six domains, listed under the shared core platform rule above. It calls domain code and names no domain table.

> Detailed docs: [docs/README.md#core-domain-rules](README.md#core-domain-rules)

## Sessions and execution flow

When the core opens a `lina-engine` session, it passes a bundle. The bundle determines the session kind and its permission scope.

| Aspect | Conversation | Goal | Worker |
|---|---|---|---|
| Role | Talks with the owner and delegates long work to goals | Plans tasks, dispatches workers, tracks progress, reviews outcomes | Executes long-running work such as coding, research, and creation |
| Runs on | Server (core) | Server (core) | Node (container slot or whole-device environment) |
| Tools and permissions | Short lookup and response tools (including `lina-helper` owner-device screen control via `permissions`) | Read tools and goal-management tools (plan, dispatch, verify, report). Direct task execution is disallowed | Work-kit tools (skills, scripts, checks) inside the node's execution space (including native screen control on whole-device nodes) |
| Records | Core stores session history sequentially | Core stores session history sequentially | Submits execution logs, deliverables, and completion report to core |
| Identity and memory | The agent’s persona and permitted memories | The same persona and permitted memories as the responsible agent | No persona. Pass only what the task needs and the worker may read. A brief cannot expand read or disclosure rights |

- **Conversation sessions never perform long work directly.** Long tasks are handed to a goal so the owner can keep talking immediately.
- **Goal sessions wake statelessly on a fresh status digest.** The core wakes a goal session on events or schedules without replaying prior conversation history; each wake decides the next move from a fresh summary of goal state.
- **Checks on resumption.** The goal session checks the inherited target, method, and completion criteria against the latest goal state. Immediately before a change or delivery, the core rechecks the target and revision of the action, the evidence still in force, and current permissions. If the scope has changed since a judgment or approval, the affected part is evaluated again.
- **Workers always belong to a goal.** Any task needing a node or a work kit opens a goal, even for a single task, so cancellation, verification, and execution records stay in one place.
- **Goals and workers enforce execution limits and delegation rules.** When a run hits attempt caps, wall-time limits, concurrency caps, stuck-loop limits, or optional pay-per-use spend limits, the core stops execution. Runs hitting subscription quota or rate limits return to the queue until reset time and resume automatically rather than failing permanently. Tasks belonging to another agent route by role and specialty into a linked goal owned by that agent with only a minimal handoff summary, and stopping the parent goal stops linked goals with it. When needed, an overseeing agent tracks progress across multiple agents.
- **Subagents run only on a strict subset of the parent bundle.** A subagent uses the same `lina-engine` as its parent with permissions and tools that can only narrow, never widen. Recursion depth, count, and execution limits are enforced by the core, and subagents also route risky calls through `permissions` first.
- **Engine process isolation and wire protocol contract.** When spawning `lina-engine`, the core clears core credentials (database DSNs, app tokens, vault tokens) from the child environment (`env_clear`) and reaps the entire child process group on stop or exit so no orphan processes survive. Core-to-engine communication begins with an explicit protocol version handshake and fails fast on mismatch.
- **Background and scheduled jobs follow the same rules.** Jobs triggered by the scheduler run as one-shot core calls when they only transform data without tools (such as memory refinement or brief reflection), and open engine sessions when they need tools or multiple turns (such as scheduled routines). Both paths enforce the same permission rules and execution limits.

One request flows to a verified result as follows.

```mermaid
flowchart LR
  ask(["Owner<br/>'Fix the typo in README'"])
  talk["1 · Conversation<br/>answers immediately<br/>and opens a goal"]
  goal["2 · Goal<br/>task · fix the typo<br/>done when · tests pass"]
  work["3 · Worker<br/>runs in node space and<br/>submits artifacts and report"]
  check{"4 · lina-core<br/>conditions met?"}
  done(["Owner<br/>result with evidence"])
  perm[["Permissions domain<br/>gates every risky call first<br/>allow · block · ask owner"]]

  ask --> talk --> goal --> work --> check
  check -- "yes" --> done
  check -- "no" --> goal
  talk -.-> perm
  goal -.-> perm
  work -.-> perm
```

> Detailed docs: [docs/README.md#sessions-and-execution-flow](README.md#sessions-and-execution-flow)

## Nodes and workers

```mermaid
flowchart LR
  subgraph own["Owner device · not a node"]
    direction TB
    app["Clients · lina-app, etc."]
    h3["Helper · lina-helper"]
  end

  core["Core · lina-core<br/>matches node and allocates slot<br/>pins versions per run"]

  subgraph slot["Container-slot node · on-demand isolated containers"]
    direction LR
    r1["lina-node"] -- "on demand" --> s1["slot sized per run"] & g1["slot with one whole GPU"]
  end
  subgraph host["Whole-device node · native host environment (Mac · Linux)"]
    direction LR
    r2["lina-node"] --> q2["load-based queue<br/>native · OS-specific work"]
  end

  app -- "core API" --> core
  h3 -- "screen control<br/>via permissions domain" --- core
  core <-- "live capacity · dispatch" --> r1
  core <-- "available capacity · dispatch" --> r2
```

- **Nodes connect outbound from work machines to the core.** One `lina-node` runs per work machine to report its live capacity (free memory, CPUs, GPUs, and a pressure level) on every poll and pull work. The node always initiates the connection to the core; the core never connects into a node. When a new machine joins, the node measures hardware resources and proposes an allocation mode and fixed limits (host reserve, an optional extra reserve, and an optional cap on concurrent runs), which apply once the owner confirms them. No slot count or slot size is part of the proposal.
- **Nodes come in two allocation modes independent of OS.** Allocation mode is chosen by workload rather than hardcoded to OS (macOS uses whole-device mode for its native environment, while Linux machines may run in either mode).
  - **Container-slot node.** Runs each task in an isolated container workspace called a slot without pre-partitioning the machine into fixed slots. Each slot is sized for its run from measured finished runs of the same class, the same on every node, with the work kit's declared needs until enough runs exist. A GPU run holds one whole physical GPU. The node reserves host OS headroom and higher roles first, reports only what is left, and never exceeds the limits the owner approved for it. When work arrives, the core launches the slot from that live capacity and reclaims it when the run ends. Each slot enforces hard resource caps so an overrun terminates only that run. Under pressure the node stops taking work and returns its newest run to the queue, which is a requeue, not a failure.
  - **Whole-device node.** Uses the host OS environment directly without container isolation. Intended for workloads requiring native builds, GUI apps, or dedicated hardware; heavy and screen-control runs claim the machine exclusively, while light tasks run sequentially or at bounded concurrency within load limits.
- **The core owns placement and failure recovery.** The core computes each task's required profile (node mode, measured size, OS, GPU, permissions) and filters eligible nodes whose live capacity covers it within owner-approved limits and whose pressure level admits work. Among eligible container-slot nodes, it spares GPU-capable nodes when the task needs no GPU and picks the smallest fitting GPU when it does. It then prefers a node that already holds the task's work tree or build cache, waiting briefly for it when it is busy, and otherwise spreads work so each node's free memory and CPUs stay balanced. Work a person waits on goes before batch work, and queued larger tasks do not wait indefinitely behind newer smaller ones. The core reserves the slot's resources at dispatch and releases them on completion, cancellation, or loss; whole-device work goes to a matching whole-device node queue. Active nodes renew leases periodically; if a node stays silent past its hold grace period, the core marks the run lost, reclaims its reservation, and reassigns it to another eligible node while rejecting late uploads from the stale claim.
- **Worker outbound traffic passes through a single node gate with pre-egress secret scanning.** Inbound reads such as search, web pages, code repositories, packages, and input materials are open by default. Outbound writes open only to the core, the model gateway, and destinations declared in advance in that task's work kit. Attempts to send data to undeclared destinations are blocked by the gate and routed to `permissions` for judgment. Before commits, logs, completion reports, or artifacts leave a node, pre-egress scanning checks for leaked secrets and aborts the run as unverified if any match is found.
- **The core enforces version pinning and zero-interruption upgrades.** Nodes prefetch engines and base tools, while work kits travel as data in the session bundle. The core records exact engine, work-kit, external-agent, and node versions per run, and any started run finishes on those pinned versions. On server upgrade, nodes prefetch the new release and only upgraded nodes accept new work; busy nodes finish active runs cleanly before switching over.

> Detailed docs: [docs/README.md#nodes-and-workers](README.md#nodes-and-workers)

## Library and extensions

LINA separates its repository-reviewed **built-in library** (how LINA works) from **optional extensions** (what LINA connects to and adds) chosen by the owner.

### Built-in library

The built-in library stores only **certified assets** admitted through repository review and checks, and nothing in it is created or modified at runtime. Personal owner settings such as accounts, personas, and thresholds live outside the library as storage data.

| Layer | Contents | When loaded | Boundaries and constraints |
|---|---|---|---|
| Base rules | Shared behavior, response, and safety guidelines for all agents | Start of every session (leading fixed prompt) | Changed only via code release. Always overrides conflicting scenarios, playbooks, work kits, personal scenarios, or custom skills |
| Playbooks | Composable two-axis parts: per-target criteria, deliverables, and constraints (`what`) paired with reasoning steps, in-chat scope, and goal-handoff criteria (`how`) instead of fixed per-combination files | The conversation session attaches the matching target and method parts to the turn when needed. The goal session reads the planning and verification criteria it needs from the same parts. If the target is unspecified, only the method applies. The fixed prompt stays intact. | Shared across all agents. Holds target criteria, reasoning, and procedure only, never execution scripts or secrets. Yields to Base rules |
| Work kits | Skill docs, execution scripts, mechanical verification checks, small tools, plus declarations for allowed outbound targets, pay-per-use calls, and secret names | Only for worker sessions using that work kit | Runs only inside node execution space. Undeclared outbound transfers and billed calls are blocked. Yields to Base rules |
| Scenarios | Official scenario definitions looked up by stable ID: name, input constraints, required connections, playbook parts and work kits referenced by supported actions, and expected results with verification evidence | When the user selects a scenario or a conversation request matches one | Changed only via code release. Holds no procedure, scripts, or secrets of its own and only references playbooks and work kits below it. Yields to Base rules and permission checks; cannot widen referenced kit limits or override lower layers |

- **Official scenarios form the fourth library layer and reference the layers below.** Looked up by stable ID in the deployed release, each official scenario shows in advance which steps LINA handles, what connections are needed, and where the person takes over, resolving referenced playbook parts and work kits without per-combination procedure files. The app describes the work in the person's language while keeping internal routing keys hidden. Scenarios run through the same core routing as ordinary requests (short lookups in conversation, node or kit work through a goal); ordinary conversation needs no scenario selection, and reading or quoting a Feed item never starts a scenario or answers an approval card.
- **Scenario definitions are pinned per run and follow core verification and permission rules.** Official definitions change only through repository review and release, and personal scenarios, custom skills, or plugins cannot alter them. The core rechecks inputs at submission, pins the selected definition alongside library, engine, kit, and node versions across the run, and enforces per-step service access, the approval floor (Principle 7), and evidence-based reporting (Principle 3).
- **Checks on metered calls and outbound transfers.** The work kit declares the metered calls and outbound destinations its worker uses. For a metered judgment requested directly by the core, the core checks the budget approved for that purpose. Both paths go through `permissions` to apply the approval floor in Principle 7 and execution limits before acting.
- **Mechanical work-kit checks run in the core.** Under Principle 3, the core executes verification checks directly to judge completion, recording mechanical verification results separately from model reviews.

> Detailed docs: [docs/README.md#built-in-library](README.md#built-in-library)

### Optional extensions (connectors, plugins, and custom skills)

Under Principle 6, owners attach optional extensions as needed, and LINA runs normally without them.

- **Connectors (external services and MCP servers).** Integration bridges to external services such as mail, calendars, external GitHub, document or note tools, and local MCP servers. Once the owner approves connection via OAuth or tokens, `permissions` stores credentials out of model sight and restricts visibility per agent allowlist. Outbound writes or external mutations pass through `permissions` first, and every response enters strictly as untrusted external data under Principle 8.
- **Third-party plugins.** External work-kit packages installed with owner approval and pinned versions, restricted strictly to isolated container-slot nodes rather than whole-device nodes.
- **External agents.** Well-built agent runtimes from outside LINA, such as omo, Claude Code, or Codex, that the owner adopts as pinned dependencies; LINA calls them and never absorbs their code. A goal session chooses one per task for work it suits, such as long orchestration. Ordinary tasks stay on `lina-engine`, and no external agent is ever a default or a fallback. A run on an external agent keeps the worker contract: it belongs to a goal, ends with `RESULT.md` and its evidence, receives secrets only as environment variables, sends outbound traffic through the node gate, and makes every model call through the same gateway into the same ledger. The core pins each agent's version and records it per run. A node offers an agent only at the pinned version and only where its owner enabled it, and never installs, updates, or starts one on its own. The goal session supervises the run as it does any worker: it reads the run's reports, can message, pause, or stop it, and accepts completion only on evidence (Principle 3).
- **Owner custom skills and personal scenarios.** Custom procedures and personal scenario definitions registered and approved directly by the owner for personal workflows. They live in owner storage separate from the code-released built-in library, cannot be created or edited autonomously by models, and always yield to Base rules on conflict. Personal scenarios use one declarative definition across natural language, the app, and the SDK, combine only reviewed capabilities, and cannot add code or broaden permissions.

> Detailed docs: [docs/README.md#optional-extensions-connectors-plugins-and-custom-skills](README.md#optional-extensions-connectors-plugins-and-custom-skills)
