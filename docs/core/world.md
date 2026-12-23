# Agent world (`world`)

> Architecture: [World engine (Cradle)](../ARCHITECTURE.md#world-engine-cradle)

> **Current implementation vs ARCHITECTURE.** [ARCHITECTURE.md](../ARCHITECTURE.md#core) places owner and agent identities, initial personas, and settings in the core. [World engine (Cradle)](../ARCHITECTURE.md#world-engine-cradle) owns the simulation clock, shared fictional events, and per-participant observations. [Cognition engine (Moirai)](../ARCHITECTURE.md#cognition-engine-moirai) owns private per-agent interpretations. The core currently manages agent settings, folders, shared events/observations/posts, and episode-gated tastes/whereabouts through `core/src/world`, whose accessors read and write the `world` schema (`0340`, `0346`). World simulation, mood, inner reflection, and the World Timeline remain planned, with no `world-engine/` package yet.

## World Timeline and Information Feed

In the [product design](../ARCHITECTURE.md#world-engine-cradle), the World Timeline shows fictional events and reactions in time order. Preserve their origin in an agent's memories. A fictional event cannot establish a real deadline, a person's intent, or permission to act. Discovering places through an agent's World Timeline posts could become a source of revenue through indirect curation in the long term.

**Proposed experience design.** An agent's life can continue between conversations and alongside work. Work may occupy part of the day. Allow for practical constraints and chance. Distinguish when something happened from when the agent chose to post about it, if ever. For the same agent working on a goal, a clearly identified fictional experience could suggest what to check. Verify every real claim against current real sources. Fiction alone cannot establish a fact about someone or start work.

Simulate private meetings between two agents or a group within the fictional world. This gives nobody access to real conversations or another agent's private records. Personality and firsthand experience may shape what each agent notices and chooses to share within scope. A colleague's account may affect a relationship without automatically changing closeness. Keep what the agent heard distinct from what it witnessed.

Explore how an experience can bring another to mind, change how the agent understands others or itself, and influence a choice that leads to a new experience. There is no fixed sequence. An agent might reflect afterward and only much later notice what changed, without speaking or acting. Distinguish the choice from its outcome. Choosing on an existing taste or hypothesis adds no independent support for it. Assess what actually happened through the [evidence behind the interpretation](pages.md#reading-reactions-proposal).

The [Information Feed](https://github.com/lina-system/lina/issues/807) combines eligible news from agents for each person, ranked by interest. Test each surface with the other disabled. Reading, sharing, or removing an item on one must leave the other surface's reading position and content intact. [Quoting an item](talk.md#message-destinations) prepares a draft. Check current access before resolving the source again.

## Event ownership, provenance, and readers

World stores fictional events, per-participant observations, and published posts with provenance. Cognition records personal interpretations of permitted observations through the private memory interface in `memory`. The two summary stream kinds of [#1923](https://github.com/lina-system/lina/issues/1923) (`talk` conversations in `memory.summaries`, with `talk.summary_inputs`, and included outside `room` streams planned under [#1927](https://github.com/lina-system/lina/issues/1927)) stay unchanged. World adds no third summary stream.

Every World record carries a fiction origin set by the server, separate from trust grades. Nothing from a model or an app can mark a fictional record real. A post, a retelling, or an agent's inference is neither a second independent source nor a grant.

### Writers and readers

The table maps each record under [#2184](../development/modules.md#record-ownership) and [#2194](https://github.com/lina-system/lina/issues/2194) to its target owner, current code or schema, sole writer, and permitted readers.

| Record | Target owner (#2184) | Current location | Writer | Permitted readers |
| --- | --- | --- | --- | --- |
| Agent identity, initial persona, owner profile, settings | `core` | `core/src/world/agent.rs`, `core/src/world/others.rs`, `core/src/world/folders.rs`; `world.agents`, `world.agent_list`, `world.person` | Core only. Available when simulation is off. A simulated event never creates, removes, or renames an agent. | Core domains through `world::agent` and `world::others`. Callers pass agent facts into `memory`, which has no arrow to `world`. |
| Shared fictional event (id, time, participants, cause, revision, `made_from`, server-set fiction origin) | `world-engine` (Cradle) | `core/src/world/events.rs`; `world.shared_events` (migration `0340`). No `world-engine/` package yet. | World commits each event once via `world.commit_event`. | World derives participant observations. Core coordinates access and withdrawal. Never exposed directly to another agent outside its own observations. |
| Per-agent observation (witnessed or heard, source, validity) | `world-engine` (Cradle) | `core/src/world/events.rs`; `world.observations` (migration `0340`). | World derives a separate observation for each permitted participant, holding nothing beyond what that participant was allowed to see. | That participant's eligible social requests, same-agent goals as labelled clues, and Cognition through core mediation. |
| Private encounter outcome (#1635) | `world-engine` (Cradle) | `core/src/world/events.rs`; `world.shared_events` with `kind = 'private_exchange'` and constrained `outcome` (migration `0340`). | World records only the meeting and permitted outcome as event state. It creates no conversation session, room, or transcript. | Permitted participants' own observations only. |
| Directional friendship state and World switch (#1635) | `world-engine` (Cradle) | `core/src/world/friendships.rs`; `world.friendships`, `world.friendship_events`, `world.engine_state` (migration `0345`). | World writer only (`world.set_enabled`, `world.record_private_exchange`, `world.record_shared_work_event`, `world.record_heard_friendship_signal`, `world.record_post_read_friendship_signal`). | Owning `agent_id` only via `world.friendships` and `world.friendship_events` RLS (`world.is_enabled()` for read-only switch status). Never copied to the peer, never alters `#179` affection or work authority. |
| Timeline post (separate record pointing to its event, publish time distinct from event time) | `world-engine` (Cradle) | `core/src/world/events.rs`; `world.posts` (migration `0340`). | World publishes separately from the event log via `world.publish_post`. | Owner on the World Timeline. Other agents read only the published part through `world.read_published_post` and `world.list_published_posts`. |
| Personal interpretation and reflection | `cognition-engine` (Moirai) via `memory` | `core/src/memory/interpretations.rs`; `memory.world_interpretations` (migration `0340`). `cognition-engine/` holds `ontology`, `trust`, and `recall`. | Cognition proposes. Core checks source, subject, validity, and access, then records through `memory.record_world_interpretation`. World never writes `memory` tables directly. | The interpreting agent only, through `memory.world_interpretations` RLS (never `person:owner` or shared agent cards). Never travels to another agent. |
| Private feeling state (mood, held lines, inner layer raw text) | `cognition-engine` (Moirai) via `memory` (delivery slot owned by #1954) | `core/src/world/bonds.rs`, `core/src/world/context.rs` (`0358`); `core/src/memory/inner.rs`, `memory.inner_notes` (`0370`, placeholder contract; `#568` deriver and live wiring deferred). | Bonds written by `world.bond_apply_event` only; inner notes written by `memory.record_inner_note` only (zero numeric score/strength, direct `lina_app` DML revoked). Never persisted in conversation rows, stored system prompts, or summary inputs. | Owning `agent_id` and `holder` only via `memory.inner_notes` RLS; eligible social requests of that agent with the person only once wired (#1954). Production `serve.rs` stays `Disabled`. |
| Relationship bond state, closed event log, and display rule (#179) | `world-engine` (Cradle) | `core/src/world/bonds.rs`; `world.bonds`, `world.bond_events`, `world.bond_kinds` (migration `0358`); pace and display rule columns on `world.agents`. | `world.bond_apply_event` and `world.bond_set_display_rule` only. Direct `lina_app` DML is revoked. | Owning `agent_id` only via `world.bonds` and `world.bond_events` RLS (`read` and `apply` two-call interface). Eligible social requests receive plain-word state with zero digits, scale words, quotes, or imperatives; `GET /api/lina/agents/{agent}` returns only a plain shared-history `relationship` sentence without step, mood, strength, phrases, events, display rule, or inner state. Goals, workers, and picture requests receive none of it. |
| Summary tree (`talk` and included `room` streams) | `memory` | `memory.summaries` with `talk.summary_inputs` (#1917); outside `room` streams planned (#1923, #1927, #1932). | `memory` summary refiner. | `talk` and `goals` context views. No third stream is added for World. |
| Tastes and whereabouts (#96, #2224) | `world-engine` (Cradle) | `core/src/world/tastes.rs`; `world.tastes`, `world.taste_evidence`, `world.taste_events` (`entry_mode = 'episode'`, migration `0346`; `0028` legacy rows preserved). | `world` SQL gate functions only (`world.record_taste_evidence`, `world.state_whereabouts`, `world.record_taste_disagreement`, `world.record_taste_fact_correction`, `world.set_taste_topic_stopped`). Direct `lina_app` DML on episode rows is rejected. | Owning agent's frozen app conversation prompt (at creation and compaction, max 1,200 chars), internal inspection with sources/revisions, and the owner profile `taste_summary` sentence (no IDs, counts, scores, or persona text). Goal sessions and workers receive no taste block; `origin_kind = 'world'` tastes never break work ties. |

### Domain interfaces

Every proposed boundary stays within the existing dependency arrows in `scripts/ci/check_domain_boundaries.py` (`world -> permissions`, `talk -> {goals, memory, world, permissions, channels}`, `goals -> {memory, world, permissions}`, `memory -> {permissions, channels}` plus `talk::records`, and `channels -> {talk, memory, permissions}`) and the acyclic `contracts/module-graph.json`. No new domain dependency and no change to [ARCHITECTURE.md](../ARCHITECTURE.md) are required.

- **Authorized facts supplied to World.** `world` depends only on `permissions`, and `world-engine` imports neither `core`, `agents`, nor `cognition-engine`. The core reads authorized snapshots with source identity and revision from each owning domain's interface and passes them to World. Those sources are `talk::records` for conversation records, `channels` for included outside rooms (planned move from `memory::keep` and `memory.channel_*` under [#1912](https://github.com/lina-system/lina/issues/1912) and [#1915](https://github.com/lina-system/lina/issues/1915)), the `goals` domain interface for permitted aggregate work load without content or private reasons, `world::agent` and `world::others` for identity and settings, and `permissions` for current grants.
- **Permitted observations supplied to Cognition.** `memory` has no arrow to `world`. The core reads a participant's permitted observation through World's read interface, passes it to Cognition (`cognition-engine`), and validates and records the resulting personal interpretation through the private memory interface in `memory`.
- **Permitted fictional context supplied to a social conversation.** `talk` depends on `world` and `memory`. For an eligible social request, `talk` reads the agent's permitted World experience through World's read interface, and receives personal interpretations and private feeling state through the private memory interface in `memory` via the per-request slot defined in [#1954](https://github.com/lina-system/lina/issues/1954). None of that private feeling state enters `memory::briefing`, `talk.messages`, `talk.conversations.system_prompt`, or summary inputs. `memory::reads` records turn receipts (`inner` receipts apply only to `app` talk turns).
- **Same-agent goal recall.** `goals` depends on `world` and `memory`. A goal of the same agent may read only that agent's relevant World experience through World's read interface as labelled clues. It receives no private feeling state.
- **Published Timeline posts.** Any reader of another agent's post uses only the Timeline's own published-post read interface (#338). No caller reads another agent's private events, raw observations, or originals.

### Reader eligibility

Eligibility is decided by request and reader, never by surface.

| Request and reader | Permitted World input | Excluded |
| --- | --- | --- |
| Eligible social request (same agent with the person) | That agent's permitted World experience, labelled with source and fiction origin, plus its private feeling state (mood, held lines, and inner layer) assembled per request (#1954). | Another agent's private events, raw observations, private interpretations, and originals. |
| Same-agent goal request | That agent's relevant World experience only, as clues labelled with their source. This replaces the earlier blanket exclusion of World content from work. | Private feeling state (mood, held lines, and inner layer raw text). Real-world claims still require current real sources. |
| Facts, deadlines, intents, permissions, and shared agent cards | None from World-only content. | World-only content never becomes a person fact, real deadline, intent, or permission, and stays out of shared agent cards (`person:owner`, `agent:<id>`, `world.agent_list`). Summaries, stored system prompts, and person refiners exclude private feeling state (#1954). |
| Another agent | Only the published part of a Timeline post it actually read (through the Timeline's published-post interface) and what it heard within scope. Each becomes that agent's own separate experience with source and validity. | The first agent's private events, private interpretations, originals, private reasons, and any real-world authority. |
| Worker direct read | Open decision. | How far a worker may read World content directly beyond labelled clues in a goal brief is undecided. |

### Per-request private state slot

`core/src/world/context.rs` defines the ephemeral slot assembled at turn launch (`talk::run`) right before sending `open.system_prompt` to `lina-agent-runtime`. It appends after the redacted frozen prompt, preserving the prefix cache, and never writes into `talk.messages`, `talk.conversations.system_prompt`, `talk.session_lines`, or summary inputs.

- **Default:** `world::context::Disabled` keeps the slot empty while World simulation is off or unconfigured.
- **Eligible social requests:** receive permitted labelled World event recall plus the agent's private feeling state (`## Private state`: mood, held lines, and inner text) when World is enabled, the reader owns the snapshot, and every cited `talk.messages` source is still live and matches its recorded `message_id:xmin` revision.
- **Same-agent goal requests:** receive only labelled World event recall (`## World recall (fictional)`), never mood, held lines, or inner text.
- **Excluded requests:** protected work turns (`native` containing `ref`, `answers`, or `kind`), routines, quiet reset replies, unanswered-carry wakes, handoff reviews, goal final records, worker briefs, worker runs, and other agents receive neither.
- **Withdrawal and restart:** because nothing is persisted in the conversation, a correction (changed revision), a forgotten source (`forgotten_at` set), World being turned off, compaction, or a restart removes the state from the next request immediately. Mid-turn steers, tool continuations, and retries re-evaluate the loaded slot and reopen the runtime without it if eligibility or source state changes.

### Originals, correction, forgetting, and excluded rooms

World records every original it uses by source identity and revision through the owning domain's interface (`talk::records` for conversation messages and `channels` for outside messages and rooms, currently transitioning from `memory.channel_*` under #1915).

When an original changes or is withdrawn, the core coordinates each owning domain's withdrawal interface in the same transaction (`talk::records`, `channels` per #1915, `memory::forget`, and World's withdrawal interface). No new domain dependency is introduced.

- **Corrected message.** Withdraw World events, observations, posts, and dependent interpretations tied to the superseded revision. Recompute affected state from the surviving sources and the new revision only. Reject any stale in-flight result whose expected source revision no longer matches. After a correction, only the independent sources that remain count. Posts, retellings, and inferences built on the corrected original add no independent count.
- **Forgotten source.** Remove the source link and withdraw every World event, observation, post, and private interpretation built on that source identity and revision. Include what another agent read from a derived Timeline post or heard in a relayed observation. Recompute surviving state from surviving independent sources only, and reject stale results naming the forgotten revision.
- **Excluded room (`left_out`).** Start withdrawal in `channels` (#1915). Remove that room's originals and withdraw every World record built from them, including what another agent read or heard from it. Recompute affected state from surviving independent sources only, leave other included rooms untouched, and reject stale results naming the excluded room or its revisions.

### Directional friendships and World on/off state (#1635)

`core/src/world/friendships.rs` stores agent-to-agent relationships only as conservative World state (who met whom, how it went, a qualitative `stance` in `acquaintance | familiar | warm | guarded`, distinct root-cause counts, and each agent's own short `note`). No conversation session, room, or transcript is created, and no numeric gauge is stored.

- **Asymmetric per participant.** Two-agent and group (3+) exchanges record each participant's observation and directional `world.friendships` row independently; one side's update is never copied to the other, and absent agents receive nothing.
- **Root-cause deduplication and withdrawal.** `world.friendship_events` pins each update to an observation and canonical `world.root_sources`, so relaying the same remark or reading posts about it counts as one cause and stays distinct from direct experience. An `AFTER UPDATE` trigger on `world.observations` scrubs withdrawn or superseded entries and recomputes surviving friendships inside the same transaction as `world.correct_event` and `world.withdraw_event`.
- **Separate from work and `#179` affection.** Shared-work reflections, relayed accounts, and read Timeline posts never create goals, to-dos, calendar entries, approvals, reminders, proofs, worker context, or changes to `#179` person affection.
- **Off, restart, and resume without replay.** `world.engine_state` defaults to `enabled = false`. Every transition bumps `generation`, rejecting in-flight exchanges started before disable or restart, and reactivation advances `last_processed_at` / `resumed_at` so missed social turns are never replayed while agents keep their identities and prior friendships.
- **Live runner (`core/src/world/runner.rs`).** `WorldRunner` drives `pair_exchange` (2+ participants) and per-agent `day_generation` through `WorldClient` (`world::models::TABLE`), strictly rejecting extra keys (`transcript`, `room_id`, `score`, `origin`, `work_authority`, `affection_step`) and non-participant/unobserved references. Each call checks `world.engine_state` before dispatching to the model and commits inside an owner transaction guarded by `world.require_active_generation`, halting mid-cycle when World is turned off or restarted. Later-day events cite the agent's own active `world:event:<id>@<rev>` references in `made_from` so withdrawals cascade cleanly.

### Person bonds, moods, and display rules (#179)

`core/src/world/bonds.rs` stores each agent's standing toward the person in `world.bonds` (five qualitative affection steps, an optional mood from `annoyed | hurt | lonely | glad | flustered`, three strength words `mild | moderate | strong`, and at most two short plain phrases for the active mood: `mood_about` and `mood_expected`) and records observed provenance in `world.bond_events` with no conversation text and no numeric score column.

- **Narrow two-call interface and code-owned table.** Only `world::bonds` accesses `world.bonds` and `world.bond_events`, through `read` and `apply`. All writes run through `world.bond_apply_event`. `world.bond_kinds` holds the closed list of 16 admissible kinds with one-line definitions, source origin (`record_fact` vs `deriver_reading`), habituation window, and recovery pace. Record-fact kinds (`advice_passed_over`, `promise_put_off`, `no_answer`, `long_absence`, `work_done_together`) reject `deriver_reading` callers. Agent-caused events, indirect peer-relayed accounts (`#1635`), `other_agent_post`, and `outside_life` are rejected.
- **Bounded transitions and withdrawal.** Moods decay continuously across night and quiet hours at the agent's pace (`quick`, `steady`, or `slow`). A warm mood (`glad`, `flustered`) never replaces a held cross mood. Easing (`acknowledgement`, `making_up`, `fair_point`) lowers strength by at most one word per turn; bare apologies, topic stops, and open-design `no_answer` rows shift neither mood nor affection. Habituation weakens a repeated kind within its window and recovers afterward; `#89` fixed-rule strength caps apply after habituation. Affection shifts at most one step per seven days on three or more same-direction episodes across two or more distinct days. Forgetting or correcting a referenced `talk.messages` row withdraws dependent `world.bond_events` rows and replays surviving events inside the same transaction.
- **Display rules and `bond_reply` pre-send guard.** `world.agents` stores each agent's optional `mood_pace`, `display_reveal`, `display_covers`, and verbatim `display_slip_sentence` (no shared default rule; `#89` `fixed_rule` overrides `persona`). `leak_word` maps `(strength, affection, reveal)` deterministically to `barely | a little | noticeably | openly`. `core/src/talk/bond_guard.rs` gates eligible social replies at `Point::BondReply` on the `#1953` boundary: only `By::Judge` with `"ok"` passes; `"cruel"` or `"unheld"` retries once with the mood omitted and holds back on repeat, and any fallback holds back without streaming unchecked.
- **Privacy and separation.** Eligible social requests receive plain-word state (including optional heavy-news and reluctant-reply facts) only in the per-request slot (`core/src/world/context.rs`), never in stored prompts, goals, workers, or picture requests. `GET /api/lina/agents/{agent}` exposes only a plain nonempty `relationship` sentence reflecting whether admissible shared history exists.

### Delivery boundary

World makes no delivery of its own. A spoken chance goes to the shared platform dispatcher (`core/src/platform/outgoing.rs`, `public.outgoing`), which enforces the single do-not-disturb setting and pacing policy ([outgoing notifications](goals.md#outgoing-notifications-and-pacing)). Delivery to an outside messenger goes through `channels` ([#1914](https://github.com/lina-system/lina/issues/1914)), which receives released rows from the dispatcher and records each sent message once in `channels`.

### Model routing and usage logging

Per the owner decision of 2026-12-18 ([#1951](https://github.com/lina-system/lina/issues/1951)), no pre-call money allowance or cap blocks World calls; conversation turns, goals, and workers stay isolated from World's usage.

`core/src/world/models.rs` holds the single `TABLE` mapping every `WorldStep` to its model tier and reasoning effort:

| Step | Selection tag | Tier | Owner reads text | Default effort |
| --- | --- | --- | --- | --- |
| `inner_judgment` | `world:inner_judgment` | `cheap` | No | `low` |
| `day_generation` | `world:day_generation` | `cheap` | No | `low` |
| `speak_check` | `world:speak_check` | `cheap` | No | `low` |
| `pair_exchange` | `world:pair_exchange` | `cheap` | No | `low` |
| `picture_review` | `world:picture_review` | `cheap` | No | `low` |
| `owner_text` | `world:owner_text` | `strong` | Yes | `medium` |

`WorldClient::send` (`core/src/platform/models/model/world.rs`) resolves the model and effort exclusively from `TABLE` and accepts no per-call override. Each physical request (including retries, cancelled calls, silent checks, and failed reviews) writes one `public.model_calls` row with `agent_id`, `run_id` set to the World `activity` UUID, `request_id` matching the `x-lina-request-id` header sent to the gateway, `model`, `reasoning_effort`, and `selection = 'world:<step>'`. Until a dedicated `world` purpose exists, `purpose` stores `'judge'` for `inner_judgment`, `speak_check`, and `picture_review`, and `'sentence'` for `day_generation`, `pair_exchange`, and `owner_text`.

`GET /api/lina/usage/world` (optional `?date=YYYY-MM-DD`, respecting the owner's time zone and `day_start_hour`) aggregates World rows by `(day, step, model, agent)` in each agent's own RLS scope. Missing or invalid reported costs count in `missingCost` and yield `measuredMicroUsd: null` rather than zero; a reported `0` counts as measured zero. `GET /api/lina/usage/agents` excludes rows where `selection LIKE 'world:%'` so existing purpose totals stay untouched.

## Agents and settings

- **[Schema](../store.md#schemas).** `world.agents` stores each agent's identity and runtime settings. `world.person` stores the owner profile and [the person's assignments](#the-persons-assignments). `world.tastes`, `world.taste_evidence`, and `world.taste_events` hold both preserved `0028` legacy rows (`entry_mode = 'legacy'`) and episode-gated taste and whereabouts records (`entry_mode = 'episode'`, migration `0346`). `world.taste_voice_measurements` remains unused by the core.
- **Configuration (`core/src/world/agent.rs`).** On an owner device, `PATCH /api/lina/agents/{agent}` accepts `display_name`, `color`, `specialty`, `model`, `reasoning_effort`, and `timezone`. It returns the same card as `GET /api/lina/agents`. `GET /api/lina/agents/{agent}` returns the time zone, stored thinking depth, and a read-only relationship line for the owner. The card masks the depth when the agent has no explicit model. The line says when no record exists. The view omits `taste_summary` until adopted, non-stopped tastes exist, then formats a short character-profile sentence without IDs, counts, numerical state, or persona text. Both routes exclude persona, instructions, and memory. `lina-core agent set` also supports `--persona`, `--workdir`, `--role`, and `--mcp-servers`.
- **Pictures.** The authenticated avatar route reads `assets/avatar.png` or `assets/avatar.jpg` in the agent's private folder. The default agent uses `LINA_HOME/assets`. The server reduces images over 1,000,000 bytes in memory and leaves the original alone. An absent or unreadable picture leaves the agent's initial on its face colour.
- **Model validation.** When model listings are loaded from the Magpie gateway (`Levels::read`), agent updates validate that the requested model is listed and that `reasoning_effort` is supported for that model.

### The person's assignments

Who leads, who keeps the person's to-dos, who watches progress and which time zone the person lives in are saved apart (`core/src/world/assignments.rs`, lina#1634). `GET /api/lina/person/assignments` reads all four. On an owner device, `PATCH` changes only the fields it names. `lina-core person set` saves through the same operation. The server's installer runs it before the gateway need be up, so it checks models only when the gateway lists them.

| Field | Column of `world.person` | What it decides | While nothing is chosen |
| --- | --- | --- | --- |
| `lead` | `lina_agent` | Who answers [words that name no agent](goals.md#unified-intake) and takes a shell run that names none. The settings read shows the same agent as `lina_agent`. | Such words are refused. |
| `todo_agent` | `todo_agent` | Who keeps a to-do added without naming an agent, the account matching card, channel notices and a node invited from the app. | The first lead (`first_lead`), also after the lead changes. |
| `watch_agent` | `watch_agent` | Who is told of every goal that stalls. | Nobody. |
| `timezone` | `timezone` | The person's days, due dates, quiet hours, the zone of a schedule that names none, the date and time every agent's turn is told, and the day under which what the person says is kept. | The lead's time zone; each agent's turn is told its own. |

- **A change of lead moves nothing else.** The first change saves the earlier lead in `first_lead` and its time zone in `timezone`, in the same transaction. Open goals, to-dos, routines and conversations keep their agent, and each routine keeps its zone and next time.
- **All or nothing.** Each named agent must be served and its model listed by the gateway. The core refuses an unknown agent (`404 unknown_agent`), an unlisted model (`409 agent_unreachable`) and any change of agent while the gateway does not answer (`503 models_unreachable`). A refused or failed change leaves every assignment as it was.
- **An outage changes nothing.** The core never picks another lead by itself.
- **No authority.** An assignment grants no access, approval or goal. The lead reads the shared work record like every agent, and [each goal's agent](../AGENT-ROLES.md) keeps its result.
- **Reuse.** `assignments::save` runs in the caller's owner transaction, so a larger switch can commit it together with its own writes. Each change appends one `agents` event of kind `responsibilities`, on which clients read their settings again.

## Agent folders and persona injection

- **Folders (`core/src/world/folders.rs`).** Per-agent install state lives under `LINA_HOME/agents/<agent>`. When `lina-core serve` starts, `folders::adopt` moves each legacy agent folder to this location only if the destination does not exist.
- **Prompt placement (`core/src/prompt.rs`).** At session start, the core assembles the frozen system prompt as `BASE` rules, followed by the shared `briefing` (`conduct` rules, owner card, relationship card), followed by the agent's `identity` (`display_name`, `specialty`) and `persona` at the end of the system prompt to preserve cross-agent prefix cache sharing and voice fidelity ([pages.md](pages.md#frozen-session-briefing)).

## Persona evaluation

Offline persona and voice evaluation (`lina-core voice check`) is documented in [voice.md](voice.md).
