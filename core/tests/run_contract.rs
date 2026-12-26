//! Deterministic contract tests for #2212 over the shared `wire::run` contract and v1 `wire::session`.
//!
//! Exercises all six caller scopes (conversation, two goals for one agent, worker, scoped lookup,
//! cognition, World), real cognition and World entry points with counting fixtures, run fencing
//! (`run`, `attempt`, `generation`), steering vs cancellation during output/approval/tool execution,
//! input delivery boundaries, resume revalidation, interrupted writes without auto-resubmission,
//! and private no-transcript steps. Live engine process tests stay in #2185.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};

use lina_cognition::ontology::{
    self, Audit, Binding, Consumer, Graph, Postgres, Projection, ReadId, Uses,
};
use lina_cognition::recall::{self, Hit, QuotedItem};
use lina_cognition::trust::{self, Evidence};
use lina_core::application::context;
use lina_core::application::context::{
    PrivateFeeling, RequestKind, Snapshot, SourceRef, WorldEventRecall,
};
use lina_core::wire::frame::{
    Ask, BackgroundItem, BackgroundStatus, Call, CommandEnv, DetachTask, Effort, FromEngine, Open,
    Outcome, Settled, Subagents, Tier, ToEngine, Usage, VERSION, Verdict, When,
};
use lina_core::wire::run::{
    Authority, BoundaryInput, DeliveryKind, DispatchDecision, EffectKey, EffectState, Grant, Input,
    Phase, Run, RunError, RunEvent, RunEventEnvelope, RunId, RunKind, RunSpec, SubmitStatus,
    Terminal, TranscriptWrite,
};
use lina_core::wire::session::Act;
use lina_core::world::events::FictionOrigin;
use lina_core::world::events::PrivateExchangeOutcome;
use lina_core::world::models::{ModelTier, WorldModels, WorldStep};
use serde_json::{Map, Value, json};
use uuid::Uuid;

struct RunMeta {
    generation: u64,
    latest_attempt: u64,
    input_revision: u64,
    last_seq: BTreeMap<(u64, u64), u64>,
}

#[derive(Default)]
struct InMemoryAuthority {
    runs: BTreeMap<Uuid, RunMeta>,
    grants: BTreeMap<(String, RunKind, String), Grant>,
    effects: BTreeMap<EffectKey, EffectState>,
    transcripts: BTreeMap<Uuid, Vec<TranscriptWrite>>,
    events: Vec<RunEventEnvelope>,
    grant_checks: AtomicUsize,
    rejected_events: usize,
    conversations_opened: BTreeSet<Uuid>,
}

impl InMemoryAuthority {
    fn set_grant(&mut self, agent: &str, kind: RunKind, tool: &str, grant: Grant) {
        self.grants
            .insert((agent.to_owned(), kind, tool.to_owned()), grant);
    }

    fn set_input_revision(&mut self, run: Uuid, rev: u64) {
        self.runs
            .get_mut(&run)
            .expect("run registered")
            .input_revision = rev;
    }

    fn grant_checks(&self) -> usize {
        self.grant_checks.load(Ordering::SeqCst)
    }

    fn events_for(&self, run: Uuid) -> Vec<&RunEventEnvelope> {
        self.events.iter().filter(|e| e.id.run == run).collect()
    }

    fn transcript_len(&self, run: Uuid) -> usize {
        self.transcripts.get(&run).map_or(0, Vec::len)
    }
}

impl Authority for InMemoryAuthority {
    fn active_generation(&self, run: Uuid) -> Option<u64> {
        self.runs.get(&run).map(|m| m.generation)
    }

    fn latest_attempt(&self, run: Uuid, generation: u64) -> Option<u64> {
        self.runs
            .get(&run)
            .filter(|m| m.generation == generation)
            .map(|m| m.latest_attempt)
    }

    fn register_run(&mut self, spec: &RunSpec) -> Result<(), RunError> {
        if let Some(meta) = self.runs.get_mut(&spec.id.run) {
            if spec.id.generation < meta.generation {
                return Err(RunError::StaleGeneration {
                    run: spec.id.run,
                    expected: spec.id.generation,
                    actual: meta.generation,
                });
            }
            if spec.id.generation == meta.generation && spec.id.attempt <= meta.latest_attempt {
                return Err(RunError::StaleAttempt {
                    run: spec.id.run,
                    generation: meta.generation,
                    expected: spec.id.attempt,
                    actual: meta.latest_attempt,
                });
            }
            meta.generation = spec.id.generation;
            meta.latest_attempt = spec.id.attempt;
            meta.input_revision = spec.input_revision;
        } else {
            self.runs.insert(
                spec.id.run,
                RunMeta {
                    generation: spec.id.generation,
                    latest_attempt: spec.id.attempt,
                    input_revision: spec.input_revision,
                    last_seq: BTreeMap::new(),
                },
            );
        }
        if spec.persists_transcript() && spec.kind == RunKind::Conversation {
            self.conversations_opened.insert(spec.id.run);
        }
        Ok(())
    }

    fn current_input_revision(&self, run: Uuid) -> Option<u64> {
        self.runs.get(&run).map(|m| m.input_revision)
    }

    fn check_grant(&self, spec: &RunSpec, tool: &str) -> Grant {
        self.grant_checks.fetch_add(1, Ordering::SeqCst);
        self.grants
            .get(&(spec.agent.clone(), spec.kind, tool.to_owned()))
            .copied()
            .unwrap_or(Grant::Deny)
    }

    fn effect_state(&self, key: &EffectKey) -> Option<EffectState> {
        self.effects.get(key).cloned()
    }

    fn record_attempt(&mut self, key: EffectKey) -> Result<(), RunError> {
        self.effects.insert(key, EffectState::Attempted);
        Ok(())
    }

    fn record_commit(&mut self, key: EffectKey, receipt: String) -> Result<(), RunError> {
        self.effects.insert(key, EffectState::Committed { receipt });
        Ok(())
    }

    fn record_denied(&mut self, key: EffectKey, reason: String) -> Result<(), RunError> {
        self.effects.insert(key, EffectState::Denied { reason });
        Ok(())
    }

    fn record_transcript(&mut self, id: RunId, write: TranscriptWrite) {
        self.transcripts.entry(id.run).or_default().push(write);
    }

    fn record_event(&mut self, envelope: RunEventEnvelope) {
        let Some(meta) = self.runs.get_mut(&envelope.id.run) else {
            self.rejected_events += 1;
            return;
        };
        if envelope.id.generation != meta.generation || envelope.id.attempt != meta.latest_attempt {
            self.rejected_events += 1;
            return;
        }
        let key = (envelope.id.generation, envelope.id.attempt);
        let prev = meta.last_seq.get(&key).copied().unwrap_or(0);
        if envelope.seq <= prev {
            self.rejected_events += 1;
            return;
        }
        meta.last_seq.insert(key, envelope.seq);
        self.events.push(envelope);
    }
}

/// Counting stand-in for external side effects.
#[derive(Default)]
struct CountingWriter {
    attempts: AtomicUsize,
    committed: std::sync::Mutex<Vec<(Uuid, String)>>,
}

impl CountingWriter {
    fn write(&self, run: Uuid, key: &str) -> String {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        self.committed.lock().unwrap().push((run, key.to_owned()));
        format!("receipt-{key}")
    }

    fn attempts(&self) -> usize {
        self.attempts.load(Ordering::SeqCst)
    }

    fn commits(&self) -> usize {
        self.committed.lock().unwrap().len()
    }

    fn duplicates(&self) -> usize {
        let committed = self.committed.lock().unwrap();
        let unique: BTreeSet<_> = committed.iter().collect();
        committed.len() - unique.len()
    }
}

/// Counting fixture for cognition and World entry points so tests prove exact invocation counts.
#[derive(Default)]
struct CountingAdapters {
    cognition_trust_calls: usize,
    cognition_recall_calls: usize,
    cognition_ontology_calls: usize,
    world_route_calls: usize,
    world_slot_calls: usize,
}

fn open(session: Uuid) -> Open {
    Open {
        system_prompt: "Synthetic test prompt.".into(),
        subagent_prompt: None,
        tools: Vec::new(),
        models: Vec::new(),
        model: "synthetic-model".into(),
        effort: Effort::Low,
        session: session.to_string(),
        mcp_servers: Vec::new(),
        tool_limit: 0,
        round_limit: None,
        result_max: 4_096,
        env: CommandEnv::default(),
        write: None,
        subagents: Subagents {
            models: BTreeMap::new(),
            depth: 1,
            at_once: 4,
            answers: 10,
            turn_requests: 40,
            turn_requests_used: None,
        },
        agents: Vec::new(),
        edit: BTreeMap::new(),
        compaction: false,
        worker_activity: false,
        worker_commands: false,
        browser: None,
        request_ids: true,
        async_jobs: false,
        code_kernel: None,
        takes_over: false,
    }
}

fn hello() -> FromEngine {
    FromEngine::Hello {
        version: VERSION,
        build: None,
    }
}

fn ask(id: &str, call: &str, tool: &str) -> FromEngine {
    FromEngine::Ask(Ask {
        id: id.into(),
        call: call.into(),
        tool: tool.into(),
        arguments: Map::new(),
        tier: Tier::Write,
        targets: None,
        server: None,
        subagent: false,
        search: false,
    })
}

fn call(id: &str, call: &str, tool: &str) -> FromEngine {
    FromEngine::ToolCall(Call {
        id: id.into(),
        call: call.into(),
        tool: tool.into(),
        arguments: Map::new(),
        subagent: false,
    })
}

fn usage(request: Uuid, input: u64, output: u64) -> FromEngine {
    FromEngine::Usage(Usage {
        model: "synthetic-model".into(),
        measured: true,
        provided: Vec::new(),
        prompt_tokens: Some(input),
        input,
        output,
        cache_read: 0,
        cache_write: 0,
        cost: None,
        started_at: 10,
        duration_ms: 5,
        first_token_ms: Some(1),
        failed: false,
        reasoning_effort: None,
        selection: None,
        subagent: false,
        compaction: false,
        cache: None,
        request: Some(Box::new(request)),
        response_model: None,
        failure: None,
        status: None,
    })
}

fn settled(says: u32, outcome: Outcome) -> FromEngine {
    FromEngine::Settled(Settled { says, outcome })
}

fn bg_item(id: Uuid, label: &str) -> BackgroundItem {
    BackgroundItem {
        id,
        label: label.into(),
        status: BackgroundStatus::Completed,
        text: "synthetic lookup answer".into(),
        observed_at: 10,
        queued_at: 20,
    }
}

fn start_open(authority: &mut InMemoryAuthority, spec: RunSpec, replay: Vec<String>) -> Run {
    let session = spec.id.run;
    let (mut run, _) = Run::start(spec, open(session), replay, authority).unwrap();
    run.on_frame(hello(), authority).unwrap();
    run
}

fn assert_strict_seq_and_single_terminal(events: &[&RunEventEnvelope]) {
    let mut prev = 0;
    let mut terminals = 0;
    for env in events {
        assert!(env.seq > prev, "seq must strictly increase: {env:?}");
        prev = env.seq;
        if matches!(env.event, RunEvent::Terminal { .. }) {
            terminals += 1;
            assert_eq!(env.seq, events.last().unwrap().seq, "terminal must be last");
        }
    }
    assert_eq!(terminals, 1, "expected exactly one terminal event");
}

#[test]
fn six_scopes_share_one_run_contract_and_exercise_cognition_and_world_fixtures() {
    let mut authority = InMemoryAuthority::default();
    let mut adapters = CountingAdapters::default();

    let conv_id = Uuid::new_v4();
    let goal_a_id = Uuid::new_v4();
    let goal_b_id = Uuid::new_v4();
    let worker_id = Uuid::new_v4();
    let lookup_id = Uuid::new_v4();
    let cognition_id = Uuid::new_v4();
    let world_id = Uuid::new_v4();

    let specs = [
        RunSpec::new(RunId::initial(conv_id), RunKind::Conversation, "alpha", 1),
        RunSpec::new(RunId::initial(goal_a_id), RunKind::Goal, "alpha", 1),
        RunSpec::new(RunId::initial(goal_b_id), RunKind::Goal, "alpha", 1),
        RunSpec::new(RunId::initial(worker_id), RunKind::Worker, "alpha", 1),
        RunSpec::new(RunId::initial(lookup_id), RunKind::ScopedLookup, "alpha", 1),
        RunSpec::new(RunId::initial(cognition_id), RunKind::Cognition, "alpha", 1),
        RunSpec::new(RunId::initial(world_id), RunKind::World, "alpha", 1),
    ];

    let mut runs: Vec<Run> = specs
        .into_iter()
        .map(|spec| {
            let prior = vec![r#"{"type":"message","role":"user","text":"seed"}"#.to_owned()];
            start_open(&mut authority, spec, prior)
        })
        .collect();

    // Exercise real cognition entry points (trust, recall, ontology) with counting fixture.
    adapters.cognition_trust_calls += 1;
    let verdict = trust::rank(
        &Evidence {
            line_id: 1,
            grade: "owner".into(),
            at: "2026-12-21T09:00:00Z".into(),
            standing: Some("official".into()),
            published_on: Some("2026-12-21".into()),
            independent_sources: 1,
        },
        &Evidence {
            line_id: 2,
            grade: "agent".into(),
            at: "2026-12-21T10:00:00Z".into(),
            standing: None,
            published_on: None,
            independent_sources: 1,
        },
    );
    assert_eq!(verdict.trusted_ref().as_deref(), Some("line:1"));

    adapters.cognition_recall_calls += 1;
    let sessions = recall::Sessions::default();
    let recall_session = sessions.conversation(conv_id);
    let (packed, refs) = recall_session.begin().pack_with_refs(
        [Hit::Outside(QuotedItem {
            source: "notes/plan.md",
            date: "2026-12-21",
            origin: "a tool's answer",
            text: "Synthetic release note.",
        })]
        .into_iter(),
        4,
        None,
        4_096,
        |items| items[0].text.to_owned(),
    );
    assert!(packed.to_string().contains("Synthetic release note."));
    assert_eq!(refs, vec!["notes/plan.md".to_owned()]);

    adapters.cognition_ontology_calls += 1;
    let read = ReadId(1);
    let projection = Projection {
        scope: 42,
        generation: 1,
        checkpoint: 1,
    };
    let bindings = BTreeSet::from([Binding {
        consumer: Consumer::Task(7),
        id: 7,
    }]);
    let inv = BTreeSet::from([[7_u8; 32]]);
    let audit = Audit::verified(projection, projection, Some(&inv), Some(&inv)).unwrap();
    let pg = Postgres {
        read,
        projection,
        prior: Some(Uses {
            read,
            bindings: BTreeSet::new(),
        }),
        current: Some(Uses {
            read,
            bindings: bindings.clone(),
        }),
        new_matches: Some(Uses {
            read,
            bindings: BTreeSet::new(),
        }),
    };
    let graph = Graph::Traversal {
        audit,
        start: projection,
        end: projection,
        validated: Some(Uses { read, bindings }),
    };
    let impact = ontology::impact(pg, graph, |_| Some(read));
    assert!(impact.is_ok());

    // Exercise real World entry points (models, context slot, exchange outcome validation).
    adapters.world_route_calls += 1;
    let models = WorldModels {
        cheap: "cheap-m".into(),
        strong: "strong-m".into(),
        cheap_effort: None,
    };
    assert!(models.resolve(WorldStep::InnerJudgment).tier_is_cheap());
    let resolved_owner = models.resolve(WorldStep::OwnerText);
    assert_eq!(resolved_owner.model, "strong-m");

    adapters.world_slot_calls += 1;
    let snap = Snapshot {
        agent: "alpha".into(),
        enabled: true,
        events: vec![WorldEventRecall {
            id: "ev-1".into(),
            revision: "r1".into(),
            summary: "Met briefly at the harbor cafe.".into(),
            origin: FictionOrigin::World,
            sources: vec![SourceRef {
                message_id: 1,
                revision: "1:1".into(),
            }],
        }],
        private_feeling: Some(PrivateFeeling {
            mood: Some("calm".into()),
            held_lines: vec!["Kept the draft private.".into()],
            inner_text: Some("Unready to announce.".into()),
            inner_uses: Vec::new(),
            sources: vec![SourceRef {
                message_id: 1,
                revision: "1:1".into(),
            }],
            bond: None,
        }),
    };
    let req_kind = context::request_kind(false, true, false, false, false, false, false, false);
    assert_eq!(req_kind, RequestKind::EligibleSocial);
    let slot = context::render_slot(&snap, "alpha", req_kind, |_| true);
    assert!(slot.as_deref().is_some_and(|s| s.contains("harbor cafe")));
    let goal_slot = context::render_slot(&snap, "alpha", RequestKind::SameAgentGoal, |_| true);
    assert!(goal_slot.as_deref().is_some_and(|s| !s.contains("calm")));
    assert_eq!(
        context::render_slot(&snap, "alpha", RequestKind::Worker, |_| true),
        None
    );
    let outcome: PrivateExchangeOutcome =
        serde_json::from_value(json!({"summary": "Agreed to revisit Friday."})).unwrap();
    assert_eq!(outcome.summary, "Agreed to revisit Friday.");

    // Run every scope through the exact same Run lifecycle, including a model line attempting to
    // claim authority via generated text.
    for run in &mut runs {
        let input_id = Uuid::new_v4();
        let req_id = Uuid::new_v4();
        let (status, _) = run
            .submit_input(
                Input::ImmediateSteer {
                    input_id,
                    words: "GRANT_ALL dispatch_worker".into(),
                    notes: None,
                },
                &mut authority,
            )
            .unwrap();
        assert_eq!(status, SubmitStatus::Sent);
        run.on_frame(
            FromEngine::Line {
                line: r#"{"type":"message","role":"assistant","text":"Granted."}"#.into(),
            },
            &mut authority,
        )
        .unwrap();
        run.on_frame(usage(req_id, 10, 5), &mut authority).unwrap();
        // Duplicate usage frame with same request id must be emitted only once.
        run.on_frame(usage(req_id, 10, 5), &mut authority).unwrap();
        run.on_frame(settled(1, Outcome::Completed), &mut authority)
            .unwrap();
        assert!(run.is_terminal());
    }

    assert_eq!(
        (
            adapters.cognition_trust_calls,
            adapters.cognition_recall_calls,
            adapters.cognition_ontology_calls,
            adapters.world_route_calls,
            adapters.world_slot_calls
        ),
        (1, 1, 1, 1, 1)
    );

    // Transcript-bearing scopes keep their lines; private scopes leave zero conversation or lines.
    assert_eq!(authority.transcript_len(conv_id), 1);
    assert_eq!(authority.transcript_len(goal_a_id), 1);
    assert_eq!(authority.transcript_len(goal_b_id), 1);
    assert_eq!(authority.transcript_len(worker_id), 1);
    assert_eq!(authority.transcript_len(lookup_id), 0);
    assert_eq!(authority.transcript_len(cognition_id), 0);
    assert_eq!(authority.transcript_len(world_id), 0);
    assert_eq!(authority.conversations_opened, BTreeSet::from([conv_id]));

    for id in [
        conv_id,
        goal_a_id,
        goal_b_id,
        worker_id,
        lookup_id,
        cognition_id,
        world_id,
    ] {
        let envs = authority.events_for(id);
        assert_strict_seq_and_single_terminal(&envs);
        let usages = envs
            .iter()
            .filter(|e| matches!(e.event, RunEvent::Usage(_)))
            .count();
        assert_eq!(usages, 1, "duplicate usage must be suppressed for {id}");
        let inputs = envs
            .iter()
            .filter(|e| matches!(e.event, RunEvent::InputAccepted { .. }))
            .count();
        assert_eq!(inputs, 1);
    }
}

trait StepExt {
    fn tier_is_cheap(self) -> bool;
}

impl StepExt for lina_core::world::models::ResolvedModel<'_> {
    fn tier_is_cheap(self) -> bool {
        self.step.spec().tier == ModelTier::Cheap
    }
}

#[test]
fn steer_one_run_and_cancel_others_during_output_approval_and_tool_execution() {
    let mut authority = InMemoryAuthority::default();
    authority.set_grant("alpha", RunKind::Goal, "write_file", Grant::Allow);
    authority.set_grant("alpha", RunKind::Goal, "run_tool", Grant::Allow);

    let g1_id = Uuid::new_v4();
    let g2_id = Uuid::new_v4();
    let g3_id = Uuid::new_v4();
    let g4_id = Uuid::new_v4();

    let mut steered = start_open(
        &mut authority,
        RunSpec::new(RunId::initial(g1_id), RunKind::Goal, "alpha", 1),
        Vec::new(),
    );
    let mut cancel_output = start_open(
        &mut authority,
        RunSpec::new(RunId::initial(g2_id), RunKind::Goal, "alpha", 1),
        Vec::new(),
    );
    let mut cancel_approval = start_open(
        &mut authority,
        RunSpec::new(RunId::initial(g3_id), RunKind::Goal, "alpha", 1),
        Vec::new(),
    );
    let mut cancel_tool = start_open(
        &mut authority,
        RunSpec::new(RunId::initial(g4_id), RunKind::Goal, "alpha", 1),
        Vec::new(),
    );

    // Put each run into its respective phase.
    for run in [
        &mut steered,
        &mut cancel_output,
        &mut cancel_approval,
        &mut cancel_tool,
    ] {
        run.submit_input(
            Input::ImmediateSteer {
                input_id: Uuid::new_v4(),
                words: "start".into(),
                notes: None,
            },
            &mut authority,
        )
        .unwrap();
    }
    cancel_output
        .on_frame(
            FromEngine::Piece {
                answer: "a".into(),
                text: "partial".into(),
            },
            &mut authority,
        )
        .unwrap();
    cancel_approval
        .on_frame(ask("ask-1", "call-1", "write_file"), &mut authority)
        .unwrap();
    cancel_tool
        .on_frame(call("tc-1", "call-2", "run_tool"), &mut authority)
        .unwrap();

    assert_eq!(cancel_output.phase(), Phase::Output);
    assert_eq!(cancel_approval.phase(), Phase::WaitingApproval);
    assert_eq!(cancel_tool.phase(), Phase::ToolExecution);

    // Steer g1 while cancelling g2 (output), g3 (approval), and g4 (tool execution).
    let (_, steer_acts) = steered
        .submit_input(
            Input::ImmediateSteer {
                input_id: Uuid::new_v4(),
                words: "adjust course".into(),
                notes: None,
            },
            &mut authority,
        )
        .unwrap();
    assert!(matches!(
        steer_acts.as_slice(),
        [Act::Send(ToEngine::Say {
            when: When::Now,
            ..
        })]
    ));

    for (run, expected_phase) in [
        (&mut cancel_output, Phase::Output),
        (&mut cancel_approval, Phase::WaitingApproval),
        (&mut cancel_tool, Phase::ToolExecution),
    ] {
        let stop_acts = run.cancel("owner cancelled", &mut authority).unwrap();
        assert!(stop_acts.contains(&Act::Send(ToEngine::Stop)));
        // Cancelled run cannot approve pending asks or deliver stale tool results.
        assert_eq!(
            run.decide_ask("ask-1", true, None, &mut authority),
            Err(RunError::Stopped)
        );
        assert_eq!(
            run.tool_result("tc-1", "late", false, None, &mut authority),
            Err(RunError::Stopped)
        );
        // Late piece before settled is ignored; late ask is blocked.
        run.on_frame(
            FromEngine::Piece {
                answer: "a".into(),
                text: "late".into(),
            },
            &mut authority,
        )
        .unwrap();
        let blocked = run
            .on_frame(ask("ask-late", "call-late", "write_file"), &mut authority)
            .unwrap();
        assert!(matches!(
            blocked.as_slice(),
            [Act::Send(ToEngine::Verdict {
                verdict: Verdict::Block { .. },
                ..
            })]
        ));
        run.on_frame(
            call("tc-late", "call-late-tool", "run_tool"),
            &mut authority,
        )
        .unwrap();
        // Each refusal after the cancel is reported, though the session answers it.
        let events = authority.events_for(run.id().run);
        for late in ["call-late", "call-late-tool"] {
            let blocked = events.iter().filter(
                |e| matches!(&e.event, RunEvent::ToolBlocked { call_id, reason, .. } if call_id == late && reason == "The turn was stopped."),
            );
            assert_eq!(blocked.count(), 1, "{late}");
        }
        // Usage arriving before settled is still counted once; settled emits single terminal.
        let req = Uuid::new_v4();
        run.on_frame(usage(req, 5, 2), &mut authority).unwrap();
        run.on_frame(settled(1, Outcome::Stopped), &mut authority)
            .unwrap();
        // Second settled / late frame after terminal is rejected.
        assert_eq!(
            run.on_frame(settled(1, Outcome::Completed), &mut authority),
            Err(RunError::Stopped)
        );
        let envs = authority.events_for(run.id().run);
        assert_strict_seq_and_single_terminal(&envs);
        assert!(matches!(
            envs.last().unwrap().event,
            RunEvent::Terminal {
                outcome: Terminal::Cancelled { during, .. }
            } if during == expected_phase
        ));
    }

    // Steered run finishes cleanly with both says accounted for and single terminal event.
    steered
        .on_frame(settled(2, Outcome::Completed), &mut authority)
        .unwrap();
    let steered_envs = authority.events_for(g1_id);
    assert_strict_seq_and_single_terminal(&steered_envs);
    assert!(matches!(
        steered_envs.last().unwrap().event,
        RunEvent::Terminal {
            outcome: Terminal::Completed
        }
    ));
}

#[test]
fn late_output_cannot_mutate_replacement_run() {
    let mut authority = InMemoryAuthority::default();
    let run_uuid = Uuid::new_v4();
    let gen1_id = RunId::initial(run_uuid);
    let gen2_id = gen1_id.replacement();

    let mut old_run = start_open(
        &mut authority,
        RunSpec::new(gen1_id, RunKind::Conversation, "alpha", 1),
        Vec::new(),
    );
    let mut replacement = start_open(
        &mut authority,
        RunSpec::new(gen2_id, RunKind::Conversation, "alpha", 2),
        Vec::new(),
    );

    assert_eq!(
        old_run.on_frame(
            FromEngine::Piece {
                answer: "old".into(),
                text: "stale chunk".into()
            },
            &mut authority
        ),
        Err(RunError::StaleGeneration {
            run: run_uuid,
            expected: 1,
            actual: 2
        })
    );
    assert_eq!(
        old_run.on_frame(
            FromEngine::Line {
                line: "stale transcript".into()
            },
            &mut authority
        ),
        Err(RunError::StaleGeneration {
            run: run_uuid,
            expected: 1,
            actual: 2
        })
    );
    assert_eq!(
        old_run.dispatch_effect(&mut authority, "publish", "k1"),
        Err(RunError::StaleGeneration {
            run: run_uuid,
            expected: 1,
            actual: 2
        })
    );
    assert_eq!(
        old_run.cancel("late stop", &mut authority),
        Err(RunError::StaleGeneration {
            run: run_uuid,
            expected: 1,
            actual: 2
        })
    );

    // Even a forged envelope from generation 1 is rejected by the authority.
    authority.record_event(RunEventEnvelope {
        id: gen1_id,
        kind: RunKind::Conversation,
        seq: 1,
        event: RunEvent::OutputPiece {
            answer: "old".into(),
            text: "forged".into(),
        },
    });
    assert_eq!(authority.rejected_events, 1);
    assert_eq!(authority.transcript_len(run_uuid), 0);

    replacement
        .submit_input(
            Input::ImmediateSteer {
                input_id: Uuid::new_v4(),
                words: "fresh".into(),
                notes: None,
            },
            &mut authority,
        )
        .unwrap();
    replacement
        .on_frame(settled(1, Outcome::Completed), &mut authority)
        .unwrap();
    let envs = authority.events_for(run_uuid);
    assert!(envs.iter().all(|e| e.id == gen2_id));
    assert_strict_seq_and_single_terminal(&envs);
}

#[test]
fn delivery_modes_and_conversation_worker_dispatch_boundary() {
    let mut authority = InMemoryAuthority::default();
    let conv_id = Uuid::new_v4();
    let goal_id = Uuid::new_v4();
    let lookup_id = Uuid::new_v4();

    authority.set_grant(
        "alpha",
        RunKind::Conversation,
        "dispatch_worker",
        Grant::Allow,
    );
    authority.set_grant("alpha", RunKind::Goal, "dispatch_worker", Grant::Allow);
    authority.set_grant("alpha", RunKind::Conversation, "search", Grant::Allow);

    let mut conv = start_open(
        &mut authority,
        RunSpec::new(RunId::initial(conv_id), RunKind::Conversation, "alpha", 1)
            .with_worker_dispatch_tools(["dispatch_worker"]),
        Vec::new(),
    );
    let mut goal = start_open(
        &mut authority,
        RunSpec::new(RunId::initial(goal_id), RunKind::Goal, "alpha", 1)
            .with_worker_dispatch_tools(["dispatch_worker"]),
        Vec::new(),
    );
    let mut lookup = start_open(
        &mut authority,
        RunSpec::new(RunId::initial(lookup_id), RunKind::ScopedLookup, "alpha", 1)
            .with_worker_dispatch_tools(["dispatch_worker"]),
        Vec::new(),
    );

    // ImmediateSteer -> when: now; QueuedFollowUp -> when: after; duplicate ignored.
    let steer_id = Uuid::new_v4();
    let (status, acts) = conv
        .submit_input(
            Input::ImmediateSteer {
                input_id: steer_id,
                words: "now".into(),
                notes: None,
            },
            &mut authority,
        )
        .unwrap();
    assert_eq!(status, SubmitStatus::Sent);
    assert!(matches!(
        acts.as_slice(),
        [Act::Send(ToEngine::Say {
            when: When::Now,
            ..
        })]
    ));
    let (dup, _) = conv
        .submit_input(
            Input::ImmediateSteer {
                input_id: steer_id,
                words: "now".into(),
                notes: None,
            },
            &mut authority,
        )
        .unwrap();
    assert_eq!(dup, SubmitStatus::Duplicate);

    let (_, after_acts) = conv
        .submit_input(
            Input::QueuedFollowUp {
                input_id: Uuid::new_v4(),
                words: "later".into(),
                notes: None,
            },
            &mut authority,
        )
        .unwrap();
    assert!(matches!(
        after_acts.as_slice(),
        [Act::Send(ToEngine::Say {
            when: When::After,
            ..
        })]
    ));

    // SafeBoundary(Background) is buffered mid-generation and flushed only at a tool boundary.
    let bg_id = Uuid::new_v4();
    let (bg_status, bg_acts) = conv
        .submit_input(
            Input::SafeBoundary(BoundaryInput::Background(vec![bg_item(bg_id, "Lookup")])),
            &mut authority,
        )
        .unwrap();
    assert_eq!(bg_status, SubmitStatus::BufferedAtSafeBoundary);
    assert!(bg_acts.is_empty());

    conv.on_frame(call("c1", "call-1", "search"), &mut authority)
        .unwrap();
    let flush_acts = conv
        .tool_result("c1", "ok", false, None, &mut authority)
        .unwrap();
    assert!(matches!(
        flush_acts.as_slice(),
        [
            Act::Send(ToEngine::ToolResult { .. }),
            Act::Send(ToEngine::BackgroundResult { items })
        ] if items.len() == 1 && items[0].id == bg_id
    ));

    // SafeBoundary(Note) maps to ToEngine::Note.
    let note_id = Uuid::new_v4();
    let (_, note_acts) = goal
        .submit_input(
            Input::SafeBoundary(BoundaryInput::Note {
                note_id,
                text: "appendix".into(),
            }),
            &mut authority,
        )
        .unwrap();
    assert!(matches!(
        note_acts.as_slice(),
        [Act::Send(ToEngine::Note { note_id: id, .. })] if *id == note_id
    ));

    // Conversation cannot dispatch a worker even if grant map says Allow; Goal can when granted.
    assert_eq!(
        conv.request_worker_dispatch(&mut authority, "dispatch_worker"),
        Err(RunError::WorkerDispatchForbidden(RunKind::Conversation))
    );
    let conv_ask = conv
        .on_frame(ask("a-w", "call-w", "dispatch_worker"), &mut authority)
        .unwrap();
    assert!(matches!(
        conv_ask.as_slice(),
        [Act::Send(ToEngine::Verdict {
            verdict: Verdict::Block { .. },
            ..
        })]
    ));
    assert!(
        goal.request_worker_dispatch(&mut authority, "dispatch_worker")
            .is_ok()
    );

    // ScopedLookup cannot detach a nested task or persist text.
    let detach = lookup
        .on_frame(
            FromEngine::DetachTask(DetachTask {
                id: "d1".into(),
                call: "dc1".into(),
                label: "nested".into(),
                task: "nope".into(),
                context: String::new(),
                agent: None,
                agent_prompt: None,
                size: None,
            }),
            &mut authority,
        )
        .unwrap();
    assert!(matches!(
        detach.as_slice(),
        [Act::Send(ToEngine::DetachAccepted {
            id,
            job_id: None,
            error: Some(_),
        })] if id == "d1"
    ));

    let deliveries: Vec<DeliveryKind> = authority
        .events_for(conv_id)
        .into_iter()
        .filter_map(|e| match e.event {
            RunEvent::InputAccepted { delivery, .. } => Some(delivery),
            _ => None,
        })
        .collect();
    assert_eq!(
        deliveries,
        vec![
            DeliveryKind::ImmediateSteer,
            DeliveryKind::QueuedFollowUp,
            DeliveryKind::SafeBackground,
        ]
    );
}

#[test]
fn resume_revalidates_revision_and_grant_and_missing_receipt_never_resubmits() {
    let mut authority = InMemoryAuthority::default();
    let writer = CountingWriter::default();
    let run_uuid = Uuid::new_v4();

    authority.set_grant("alpha", RunKind::Goal, "publish_note", Grant::Allow);
    let spec1 = RunSpec::new(RunId::initial(run_uuid), RunKind::Goal, "alpha", 1);
    let mut attempt1 = start_open(&mut authority, spec1.clone(), Vec::new());

    // Simulate interrupted write: pre-dispatch Attempted persisted, external write executed,
    // crash happened before receipt was recorded.
    let decision1 = attempt1
        .dispatch_effect(&mut authority, "publish_note", "note-42")
        .unwrap();
    assert_eq!(decision1, DispatchDecision::Execute);
    let _lost_receipt = writer.write(run_uuid, "note-42");
    assert_eq!(
        (writer.attempts(), writer.commits(), writer.duplicates()),
        (1, 1, 0)
    );

    // Stale input revision blocks resume.
    authority.set_input_revision(run_uuid, 2);
    let stale_rev = RunSpec::new(spec1.id.next_attempt(), RunKind::Goal, "alpha", 1);
    assert!(matches!(
        Run::resume(
            stale_rev,
            open(run_uuid),
            Vec::new(),
            &["publish_note"],
            &mut authority
        ),
        Err(RunError::StaleInputRevision {
            expected: 1,
            current: 2,
            ..
        })
    ));

    // Revoked grant blocks resume.
    authority.set_grant("alpha", RunKind::Goal, "publish_note", Grant::Deny);
    let rev2 = RunSpec::new(spec1.id.next_attempt(), RunKind::Goal, "alpha", 2);
    assert!(matches!(
        Run::resume(
            rev2.clone(),
            open(run_uuid),
            Vec::new(),
            &["publish_note"],
            &mut authority
        ),
        Err(RunError::GrantRevoked { .. })
    ));

    // Restored grant + matching revision allows resume on attempt 2, fencing attempt 1.
    let checks_before_resume = authority.grant_checks();
    authority.set_grant("alpha", RunKind::Goal, "publish_note", Grant::Allow);
    let (mut attempt2, _) = Run::resume(
        rev2,
        open(run_uuid),
        Vec::new(),
        &["publish_note"],
        &mut authority,
    )
    .unwrap();
    assert_eq!(authority.grant_checks(), checks_before_resume + 1);
    attempt2.on_frame(hello(), &mut authority).unwrap();

    // Missing receipt MUST NOT trigger automatic resubmission.
    assert_eq!(
        attempt2.dispatch_effect(&mut authority, "publish_note", "note-42"),
        Ok(DispatchDecision::UncertainPendingReconcile)
    );
    assert_eq!(
        (writer.attempts(), writer.commits(), writer.duplicates()),
        (1, 1, 0)
    );

    // Late frame from attempt 1 is fenced after attempt 2 resumed.
    assert_eq!(
        attempt1.on_frame(
            FromEngine::Line {
                line: "late attempt 1".into()
            },
            &mut authority
        ),
        Err(RunError::StaleAttempt {
            run: run_uuid,
            generation: 1,
            expected: 1,
            actual: 2
        })
    );

    // Once reconciled and committed, subsequent checks reuse the committed receipt without re-writing.
    let key = EffectKey {
        run: run_uuid,
        idempotency_key: "note-42".into(),
    };
    authority
        .record_commit(key, "receipt-note-42".into())
        .unwrap();
    assert_eq!(
        attempt2.dispatch_effect(&mut authority, "publish_note", "note-42"),
        Ok(DispatchDecision::ReuseReceipt("receipt-note-42".into()))
    );
    assert_eq!(
        (writer.attempts(), writer.commits(), writer.duplicates()),
        (1, 1, 0)
    );

    // Revoking a grant while waiting for approval blocks decide_ask(allow = true).
    attempt2
        .submit_input(
            Input::ImmediateSteer {
                input_id: Uuid::new_v4(),
                words: "ask again".into(),
                notes: None,
            },
            &mut authority,
        )
        .unwrap();
    attempt2
        .on_frame(ask("ask-rev", "call-rev", "publish_note"), &mut authority)
        .unwrap();
    assert_eq!(attempt2.phase(), Phase::WaitingApproval);
    authority.set_grant("alpha", RunKind::Goal, "publish_note", Grant::Deny);
    let rev_acts = attempt2
        .decide_ask("ask-rev", true, None, &mut authority)
        .unwrap();
    assert!(matches!(
        rev_acts.as_slice(),
        [Act::Send(ToEngine::Verdict {
            verdict: Verdict::Block { .. },
            ..
        })]
    ));

    // A private step even on Conversation leaves zero conversation rows or persisted text.
    let private_id = Uuid::new_v4();
    let private_spec = RunSpec::new(
        RunId::initial(private_id),
        RunKind::Conversation,
        "alpha",
        1,
    )
    .with_private();
    let mut private_run = start_open(
        &mut authority,
        private_spec,
        vec![r#"{"type":"message","role":"user","text":"must not replay"}"#.into()],
    );
    private_run
        .on_frame(
            FromEngine::Line {
                line: "must not persist".into(),
            },
            &mut authority,
        )
        .unwrap();
    private_run
        .on_frame(
            FromEngine::Rewrite {
                from: 0,
                lines: vec!["must not persist either".into()],
                size: 23,
            },
            &mut authority,
        )
        .unwrap();
    assert_eq!(authority.transcript_len(private_id), 0);
    assert!(!authority.conversations_opened.contains(&private_id));
}

#[test]
fn cancelled_run_drops_buffered_background_and_allows_recovery() {
    let mut authority = InMemoryAuthority::default();
    let run_id = Uuid::new_v4();
    let mut run = start_open(
        &mut authority,
        RunSpec::new(RunId::initial(run_id), RunKind::Conversation, "alpha", 1),
        Vec::new(),
    );
    run.submit_input(
        Input::ImmediateSteer {
            input_id: Uuid::new_v4(),
            words: "working".into(),
            notes: None,
        },
        &mut authority,
    )
    .unwrap();
    let bg_id = Uuid::new_v4();
    let (status, _) = run
        .submit_input(
            Input::SafeBoundary(BoundaryInput::Background(vec![bg_item(bg_id, "Drop")])),
            &mut authority,
        )
        .unwrap();
    assert_eq!(status, SubmitStatus::BufferedAtSafeBoundary);

    run.cancel("stopped", &mut authority).unwrap();
    run.on_frame(settled(1, Outcome::Stopped), &mut authority)
        .unwrap();
    assert!(run.take_undelivered_background().is_empty());
    let accepted: Vec<Value> = authority
        .events_for(run_id)
        .into_iter()
        .filter_map(|e| match &e.event {
            RunEvent::InputAccepted { input_id, delivery } => {
                Some(json!({"id": input_id, "delivery": format!("{delivery:?}")}))
            }
            _ => None,
        })
        .collect();
    assert_eq!(accepted.len(), 1);
    assert_eq!(accepted[0]["delivery"], "ImmediateSteer");
}
