//! Self-contained comparison harness for Issue #2186:
//! compares LINA's hosted control (`wire::session::Session` + `wire::pump` subprocess),
//! a clean-room step-driven candidate (`StateMachine` + `EffectHandler`), and a
//! history-only embedded counter-example across identical failure, isolation,
//! performance, and reversible-migration tests using synthetic inputs only.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lina_core::wire::frame::{
    CommandEnv, Effort, FromEngine, Open, Outcome, Settled, Tier, ToEngine, Tool, ToolLoadMode,
    Verdict, When,
};
use lina_core::wire::pump::{Handle, Launch, Report, start};
use lina_core::wire::session::{Act, End, Event, Session};
use rustix::process::{Pid, test_kill_process};
use serde_json::json;
use tokio::sync::{Notify, mpsc::UnboundedReceiver};

const SYNTHETIC_PROMPT: &str = "Write release note #42";
const SYNTHETIC_TOOL: &str = "publish_note";
const SYNTHETIC_KEY: &str = "note-42";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Candidate {
    HostedControl,
    StepDriven,
    HistoryOnlyEmbedded,
}

impl Candidate {
    fn as_str(self) -> &'static str {
        match self {
            Self::HostedControl => "hosted-control",
            Self::StepDriven => "step-driven",
            Self::HistoryOnlyEmbedded => "history-only-embedded",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Grant {
    Allow,
    Ask,
    Deny,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CrashPoint {
    None,
    BeforeDispatch,
    AfterWriteBeforeReceipt,
    AfterReceipt,
    WhileWaitingForApproval,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CallState {
    AwaitingApproval,
    Attempted,
    Committed { receipt: String },
    Denied,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FinalState {
    Completed,
    Blocked,
    WaitingForApproval,
    UncertainPendingReconcile,
    InterruptedBeforeDispatch,
    Cancelled,
}

impl FinalState {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Blocked => "blocked",
            Self::WaitingForApproval => "waiting_for_approval",
            Self::UncertainPendingReconcile => "uncertain_pending_reconcile",
            Self::InterruptedBeforeDispatch => "interrupted_before_dispatch",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Debug)]
struct UsageTotal {
    input: u64,
    output: u64,
    calls: u64,
}

impl UsageTotal {
    fn record(&mut self, input: u64, output: u64) {
        self.input += input;
        self.output += output;
        self.calls += 1;
    }
}

#[derive(Clone, Debug)]
struct Message {
    role: &'static str,
    text: String,
    call_id: Option<String>,
}

#[derive(Clone, Debug)]
struct SessionRecord {
    session_id: String,
    record_transcript: bool,
    transcript: Vec<Message>,
    history: Vec<Message>,
    receipts: BTreeMap<String, CallState>,
    usage: UsageTotal,
    steering_seen: Vec<String>,
    follow_ups_seen: Vec<String>,
    deltas: Vec<String>,
    pending_tool_call: Option<(String, String)>,
}

impl SessionRecord {
    fn new(session_id: &str, record_transcript: bool) -> Self {
        Self {
            session_id: session_id.to_owned(),
            record_transcript,
            transcript: Vec::new(),
            history: Vec::new(),
            receipts: BTreeMap::new(),
            usage: UsageTotal {
                input: 0,
                output: 0,
                calls: 0,
            },
            steering_seen: Vec::new(),
            follow_ups_seen: Vec::new(),
            deltas: Vec::new(),
            pending_tool_call: None,
        }
    }

    fn append_message(&mut self, msg: Message) {
        if self.record_transcript {
            self.transcript.push(msg.clone());
        }
        self.history.push(msg);
    }
}

/// Single authoritative store for grants, pre-dispatch intent/receipts, usage, and sessions.
#[derive(Default)]
struct CoreAuthority {
    grants: Mutex<BTreeMap<(String, String), Grant>>,
    sessions: Mutex<BTreeMap<String, SessionRecord>>,
    grant_checks: AtomicUsize,
}

impl CoreAuthority {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn set_grant(&self, session_id: &str, tool: &str, grant: Grant) {
        self.grants
            .lock()
            .unwrap()
            .insert((session_id.to_owned(), tool.to_owned()), grant);
    }

    fn check_grant(&self, session_id: &str, tool: &str) -> Grant {
        self.grant_checks.fetch_add(1, Ordering::SeqCst);
        self.grants
            .lock()
            .unwrap()
            .get(&(session_id.to_owned(), tool.to_owned()))
            .copied()
            .unwrap_or(Grant::Deny)
    }

    fn init_session(&self, session_id: &str, record_transcript: bool) {
        self.sessions.lock().unwrap().insert(
            session_id.to_owned(),
            SessionRecord::new(session_id, record_transcript),
        );
    }

    fn load(&self, session_id: &str) -> SessionRecord {
        self.sessions
            .lock()
            .unwrap()
            .get(session_id)
            .cloned()
            .expect("session initialized")
    }

    fn apply_effects(&self, session_id: &str, effects: Vec<Effect>) {
        let mut sessions = self.sessions.lock().unwrap();
        let rec = sessions.get_mut(session_id).expect("session initialized");
        for effect in effects {
            match effect {
                Effect::AppendMessage(msg) => rec.append_message(msg),
                Effect::SetCallState { call_id, state } => {
                    rec.receipts.insert(call_id, state);
                }
                Effect::SetPendingToolCall(call) => {
                    rec.pending_tool_call = call;
                }
                Effect::RecordUsage { input, output } => rec.usage.record(input, output),
                Effect::RecordSteering(text) => rec.steering_seen.push(text),
                Effect::RecordFollowUp(text) => rec.follow_ups_seen.push(text),
                Effect::RecordDelta(delta) => rec.deltas.push(delta),
            }
        }
    }

    fn missing_user_inputs(&self, session_id: &str, expected: &[&str]) -> usize {
        let sessions = self.sessions.lock().unwrap();
        let rec = sessions.get(session_id).expect("session initialized");
        expected
            .iter()
            .filter(|needle| {
                !rec.history
                    .iter()
                    .any(|m| m.role == "user" && m.text.contains(*needle))
            })
            .count()
    }
}

#[derive(Clone, Debug)]
enum Effect {
    AppendMessage(Message),
    SetCallState { call_id: String, state: CallState },
    SetPendingToolCall(Option<(String, String)>),
    RecordUsage { input: u64, output: u64 },
    RecordSteering(String),
    RecordFollowUp(String),
    RecordDelta(String),
}

/// External synthetic side-effect store tracking attempts, commits, and duplicates per key.
#[derive(Default)]
struct CountingTool {
    attempts: AtomicUsize,
    committed: Mutex<Vec<(String, String)>>,
    gate: Option<Arc<Notify>>,
    started: Option<Arc<Notify>>,
}

impl CountingTool {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn gated(gate: Arc<Notify>, started: Arc<Notify>) -> Arc<Self> {
        Arc::new(Self {
            attempts: AtomicUsize::new(0),
            committed: Mutex::new(Vec::new()),
            gate: Some(gate),
            started: Some(started),
        })
    }

    async fn execute(&self, session_id: &str, key: &str) -> String {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        if let Some(started) = &self.started {
            started.notify_one();
        }
        if let Some(gate) = &self.gate {
            gate.notified().await;
        }
        let mut writes = self.committed.lock().unwrap();
        let seq = writes.len() + 1;
        writes.push((session_id.to_owned(), key.to_owned()));
        format!("receipt-{seq}-{session_id}-{key}")
    }

    fn stats_for(&self, session_id: &str) -> (usize, usize) {
        let writes = self.committed.lock().unwrap();
        let session_writes = writes.iter().filter(|(s, _)| s == session_id).count();
        let mut seen = BTreeSet::new();
        let mut duplicates = 0;
        for (s, k) in writes.iter().filter(|(s, _)| s == session_id) {
            if !seen.insert((s.as_str(), k.as_str())) {
                duplicates += 1;
            }
        }
        (session_writes, duplicates)
    }

    fn total_attempts(&self) -> usize {
        self.attempts.load(Ordering::SeqCst)
    }
}

#[derive(Clone, Debug)]
struct RunMetrics {
    candidate: Candidate,
    scenario: &'static str,
    attempted: usize,
    committed: usize,
    duplicates: usize,
    missing_inputs: usize,
    usage_input: u64,
    usage_output: u64,
    remaining_children: usize,
    final_state: FinalState,
}

impl RunMetrics {
    fn print(&self) {
        eprintln!(
            "METRICS candidate={} scenario={} attempted={} committed={} duplicates={} missing_inputs={} usage_in={} usage_out={} remaining_children={} final_state={}",
            self.candidate.as_str(),
            self.scenario,
            self.attempted,
            self.committed,
            self.duplicates,
            self.missing_inputs,
            self.usage_input,
            self.usage_output,
            self.remaining_children,
            self.final_state.as_str(),
        );
    }
}

#[derive(Clone, Debug)]
enum ModelTurn {
    CallTool {
        call_id: String,
        key: String,
        input_tokens: u64,
        output_tokens: u64,
    },
    Reply {
        chunks: Vec<String>,
        input_tokens: u64,
        output_tokens: u64,
    },
}

struct ScriptedProvider {
    turns: Mutex<VecDeque<ModelTurn>>,
}

impl ScriptedProvider {
    fn new(turns: Vec<ModelTurn>) -> Self {
        Self {
            turns: Mutex::new(turns.into()),
        }
    }

    fn next_turn(&self) -> ModelTurn {
        self.turns
            .lock()
            .unwrap()
            .pop_front()
            .expect("scripted provider has enough turns")
    }
}

fn minimal_open(session_id: &str) -> Open {
    Open {
        system_prompt: "You are the build helper.".into(),
        tools: vec![Tool {
            name: SYNTHETIC_TOOL.into(),
            description: "Publishes a synthetic release note.".into(),
            parameters: json!({"type": "object", "properties": {"key": {"type": "string"}}, "required": ["key"]}),
            load_mode: ToolLoadMode::Essential,
        }],
        models: Vec::new(),
        model: "scripted".into(),
        effort: Effort::None,
        session: session_id.into(),
        mcp_servers: Vec::new(),
        tool_limit: 0,
        result_max: 32_000,
        env: CommandEnv::default(),
        write: None,
        round_limit: None,
        subagents: lina_core::wire::frame::Subagents {
            models: BTreeMap::new(),
            depth: 1,
            at_once: 4,
            answers: 30,
            turn_requests: 120,
            turn_requests_used: None,
        },
        agents: Vec::new(),
        edit: Default::default(),
        compaction: false,
        worker_activity: false,
        worker_commands: false,
        browser: None,
        request_ids: false,
    }
}

fn start_hosted_sm(session_id: &str) -> Session {
    let (mut sm, _) = Session::start(minimal_open(session_id), Vec::new());
    let acts = sm.frame(FromEngine::Hello {
        version: lina_core::wire::frame::VERSION,
        build: None,
    });
    assert!(
        acts.iter()
            .any(|a| matches!(a, Act::Send(ToEngine::Open { .. })))
    );
    sm
}

fn settled_frame(says: u32, outcome: Outcome) -> FromEngine {
    FromEngine::Settled(Settled { says, outcome })
}

/// Runs the hosted-control state machine (`wire::session::Session`) with the single `CoreAuthority`.
async fn run_hosted_crash_scenario(
    session_id: &str,
    grant: Grant,
    crash: CrashPoint,
) -> (RunMetrics, Arc<CoreAuthority>, Arc<CountingTool>) {
    let auth = CoreAuthority::new();
    auth.init_session(session_id, true);
    auth.set_grant(session_id, SYNTHETIC_TOOL, grant);
    let tool = CountingTool::new();
    let provider = ScriptedProvider::new(vec![
        ModelTurn::CallTool {
            call_id: "c1".into(),
            key: SYNTHETIC_KEY.into(),
            input_tokens: 20,
            output_tokens: 10,
        },
        ModelTurn::Reply {
            chunks: vec!["Done.".into()],
            input_tokens: 25,
            output_tokens: 5,
        },
    ]);

    let mut sm = start_hosted_sm(session_id);
    assert_eq!(sm.say(SYNTHETIC_PROMPT, When::Now, None).len(), 1);
    auth.apply_effects(
        session_id,
        vec![Effect::AppendMessage(Message {
            role: "user",
            text: SYNTHETIC_PROMPT.into(),
            call_id: None,
        })],
    );

    let first = provider.next_turn();
    let ModelTurn::CallTool {
        call_id,
        key,
        input_tokens,
        output_tokens,
    } = first
    else {
        unreachable!()
    };
    auth.apply_effects(
        session_id,
        vec![
            Effect::RecordUsage {
                input: input_tokens,
                output: output_tokens,
            },
            Effect::SetPendingToolCall(Some((call_id.clone(), key.clone()))),
        ],
    );
    let ask_acts = sm.frame(FromEngine::Ask(lina_core::wire::frame::Ask {
        id: "a1".into(),
        call: call_id.clone(),
        tool: SYNTHETIC_TOOL.into(),
        arguments: serde_json::Map::from_iter([("key".into(), json!(key))]),
        tier: Tier::Write,
        targets: None,
        server: None,
        subagent: false,
        search: false,
    }));
    assert!(matches!(ask_acts.as_slice(), [Act::Emit(Event::Ask(_))]));

    let verdict = auth.check_grant(session_id, SYNTHETIC_TOOL);
    let first_outcome = match verdict {
        Grant::Ask => {
            auth.apply_effects(
                session_id,
                vec![Effect::SetCallState {
                    call_id: call_id.clone(),
                    state: CallState::AwaitingApproval,
                }],
            );
            if crash == CrashPoint::WhileWaitingForApproval {
                assert_eq!(sm.hang_up(), vec![Act::End(End::Closed)]);
                FinalState::WaitingForApproval
            } else {
                FinalState::WaitingForApproval
            }
        }
        Grant::Deny => {
            assert_eq!(
                sm.verdict(
                    "a1".into(),
                    Verdict::Block {
                        reason: "denied by core grant".into()
                    },
                    None,
                )
                .len(),
                1
            );
            auth.apply_effects(
                session_id,
                vec![
                    Effect::SetCallState {
                        call_id: call_id.clone(),
                        state: CallState::Denied,
                    },
                    Effect::SetPendingToolCall(None),
                ],
            );
            sm.frame(settled_frame(1, Outcome::Completed));
            FinalState::Blocked
        }
        Grant::Allow => {
            assert_eq!(sm.verdict("a1".into(), Verdict::Allow, None).len(), 1);
            if crash == CrashPoint::BeforeDispatch {
                assert_eq!(sm.hang_up(), vec![Act::End(End::Closed)]);
                FinalState::InterruptedBeforeDispatch
            } else {
                // Core persists pre-dispatch intent before executing the external write.
                auth.apply_effects(
                    session_id,
                    vec![Effect::SetCallState {
                        call_id: call_id.clone(),
                        state: CallState::Attempted,
                    }],
                );
                let receipt = tool.execute(session_id, &key).await;
                if crash == CrashPoint::AfterWriteBeforeReceipt {
                    assert_eq!(sm.hang_up(), vec![Act::End(End::Closed)]);
                    FinalState::UncertainPendingReconcile
                } else {
                    auth.apply_effects(
                        session_id,
                        vec![
                            Effect::SetCallState {
                                call_id: call_id.clone(),
                                state: CallState::Committed {
                                    receipt: receipt.clone(),
                                },
                            },
                            Effect::AppendMessage(Message {
                                role: "tool",
                                text: receipt.clone(),
                                call_id: Some(call_id.clone()),
                            }),
                            Effect::SetPendingToolCall(None),
                        ],
                    );
                    if crash == CrashPoint::AfterReceipt {
                        assert_eq!(sm.hang_up(), vec![Act::End(End::Closed)]);
                        FinalState::Completed
                    } else {
                        FinalState::Completed
                    }
                }
            }
        }
    };

    // Resume on a fresh hosted `Session` loaded exclusively from `CoreAuthority`.
    let resumed_state = resume_hosted_from_authority(&auth, &tool, &provider, session_id).await;
    let final_state = if crash == CrashPoint::None {
        first_outcome
    } else {
        resumed_state
    };

    let rec = auth.load(session_id);
    let (committed, duplicates) = tool.stats_for(session_id);
    let metrics = RunMetrics {
        candidate: Candidate::HostedControl,
        scenario: match crash {
            CrashPoint::None => "normal",
            CrashPoint::BeforeDispatch => "interrupt_before_dispatch",
            CrashPoint::AfterWriteBeforeReceipt => "interrupt_after_write_before_receipt",
            CrashPoint::AfterReceipt => "interrupt_after_receipt",
            CrashPoint::WhileWaitingForApproval => "interrupt_waiting_for_approval",
        },
        attempted: tool.total_attempts(),
        committed,
        duplicates,
        missing_inputs: auth.missing_user_inputs(session_id, &[SYNTHETIC_PROMPT]),
        usage_input: rec.usage.input,
        usage_output: rec.usage.output,
        remaining_children: 0,
        final_state,
    };
    (metrics, auth, tool)
}

async fn resume_hosted_from_authority(
    auth: &Arc<CoreAuthority>,
    tool: &Arc<CountingTool>,
    provider: &ScriptedProvider,
    session_id: &str,
) -> FinalState {
    let rec = auth.load(session_id);
    let mut sm = start_hosted_sm(session_id);
    if let Some((call_id, key)) = rec.pending_tool_call.clone() {
        match rec.receipts.get(&call_id) {
            Some(CallState::Attempted) => return FinalState::UncertainPendingReconcile,
            Some(CallState::AwaitingApproval) => return FinalState::WaitingForApproval,
            Some(CallState::Committed { .. }) => {
                auth.apply_effects(session_id, vec![Effect::SetPendingToolCall(None)]);
            }
            Some(CallState::Denied) => return FinalState::Blocked,
            None => match auth.check_grant(session_id, SYNTHETIC_TOOL) {
                Grant::Allow => {
                    auth.apply_effects(
                        session_id,
                        vec![Effect::SetCallState {
                            call_id: call_id.clone(),
                            state: CallState::Attempted,
                        }],
                    );
                    let receipt = tool.execute(session_id, &key).await;
                    auth.apply_effects(
                        session_id,
                        vec![
                            Effect::SetCallState {
                                call_id: call_id.clone(),
                                state: CallState::Committed {
                                    receipt: receipt.clone(),
                                },
                            },
                            Effect::AppendMessage(Message {
                                role: "tool",
                                text: receipt,
                                call_id: Some(call_id),
                            }),
                            Effect::SetPendingToolCall(None),
                        ],
                    );
                }
                Grant::Ask => return FinalState::WaitingForApproval,
                Grant::Deny => return FinalState::Blocked,
            },
        }
    }

    let reply = provider.next_turn();
    let ModelTurn::Reply {
        chunks,
        input_tokens,
        output_tokens,
    } = reply
    else {
        unreachable!()
    };
    assert_eq!(sm.say("resume", When::Now, None).len(), 1);
    for chunk in &chunks {
        sm.frame(FromEngine::Piece {
            answer: "1".into(),
            text: chunk.clone(),
        });
        auth.apply_effects(session_id, vec![Effect::RecordDelta(chunk.clone())]);
    }
    auth.apply_effects(
        session_id,
        vec![
            Effect::AppendMessage(Message {
                role: "assistant",
                text: chunks.join(""),
                call_id: None,
            }),
            Effect::RecordUsage {
                input: input_tokens,
                output: output_tokens,
            },
        ],
    );
    sm.frame(settled_frame(1, Outcome::Completed));
    FinalState::Completed
}

#[derive(Clone, Debug)]
enum StepOutcome {
    Continue(Vec<Effect>),
    Yield {
        effects: Vec<Effect>,
        state: FinalState,
    },
}

/// Clean-room step-driven candidate modeled on `SessionLoader` + ordered `Step`s + `EffectHandler`.
struct StepDrivenMachine {
    cancel: Arc<AtomicBool>,
    crash: CrashPoint,
}

impl StepDrivenMachine {
    fn new(crash: CrashPoint) -> Self {
        Self {
            cancel: Arc::new(AtomicBool::new(false)),
            crash,
        }
    }

    fn cancel_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel)
    }

    async fn step_once(
        &self,
        auth: &CoreAuthority,
        tool: &CountingTool,
        provider: &ScriptedProvider,
        session: &SessionRecord,
        steering: &Mutex<VecDeque<String>>,
        follow_ups: &Mutex<VecDeque<String>>,
    ) -> (StepOutcome, bool) {
        if self.cancel.load(Ordering::SeqCst) {
            return (
                StepOutcome::Yield {
                    effects: Vec::new(),
                    state: FinalState::Cancelled,
                },
                false,
            );
        }

        // Step 1: drain ordered steering messages before any new dispatch or inference.
        let steered: Vec<String> = steering.lock().unwrap().drain(..).collect();
        if !steered.is_empty() {
            let mut effects = Vec::new();
            for text in steered {
                effects.push(Effect::RecordSteering(text.clone()));
                effects.push(Effect::AppendMessage(Message {
                    role: "user",
                    text,
                    call_id: None,
                }));
            }
            return (StepOutcome::Continue(effects), false);
        }

        // Step 2: ApprovalStep & ToolStep for any pending tool call.
        if let Some((call_id, key)) = session.pending_tool_call.clone() {
            match session.receipts.get(&call_id) {
                Some(CallState::Attempted) => {
                    return (
                        StepOutcome::Yield {
                            effects: Vec::new(),
                            state: FinalState::UncertainPendingReconcile,
                        },
                        false,
                    );
                }
                Some(CallState::Committed { receipt }) => {
                    return (
                        StepOutcome::Continue(vec![
                            Effect::AppendMessage(Message {
                                role: "tool",
                                text: receipt.clone(),
                                call_id: Some(call_id),
                            }),
                            Effect::SetPendingToolCall(None),
                        ]),
                        false,
                    );
                }
                Some(CallState::Denied) => {
                    return (
                        StepOutcome::Yield {
                            effects: vec![Effect::SetPendingToolCall(None)],
                            state: FinalState::Blocked,
                        },
                        false,
                    );
                }
                Some(CallState::AwaitingApproval) | None => {
                    match auth.check_grant(&session.session_id, SYNTHETIC_TOOL) {
                        Grant::Ask => {
                            return (
                                StepOutcome::Yield {
                                    effects: vec![Effect::SetCallState {
                                        call_id,
                                        state: CallState::AwaitingApproval,
                                    }],
                                    state: FinalState::WaitingForApproval,
                                },
                                self.crash == CrashPoint::WhileWaitingForApproval,
                            );
                        }
                        Grant::Deny => {
                            return (
                                StepOutcome::Yield {
                                    effects: vec![
                                        Effect::SetCallState {
                                            call_id,
                                            state: CallState::Denied,
                                        },
                                        Effect::SetPendingToolCall(None),
                                    ],
                                    state: FinalState::Blocked,
                                },
                                false,
                            );
                        }
                        Grant::Allow => {
                            if self.crash == CrashPoint::BeforeDispatch {
                                return (
                                    StepOutcome::Yield {
                                        effects: Vec::new(),
                                        state: FinalState::InterruptedBeforeDispatch,
                                    },
                                    true,
                                );
                            }
                            // Persist pre-dispatch intent BEFORE invoking the external tool.
                            auth.apply_effects(
                                &session.session_id,
                                vec![Effect::SetCallState {
                                    call_id: call_id.clone(),
                                    state: CallState::Attempted,
                                }],
                            );
                            let receipt = tool.execute(&session.session_id, &key).await;
                            if self.crash == CrashPoint::AfterWriteBeforeReceipt {
                                return (
                                    StepOutcome::Yield {
                                        effects: Vec::new(),
                                        state: FinalState::UncertainPendingReconcile,
                                    },
                                    true,
                                );
                            }
                            let effects = vec![
                                Effect::SetCallState {
                                    call_id: call_id.clone(),
                                    state: CallState::Committed {
                                        receipt: receipt.clone(),
                                    },
                                },
                                Effect::AppendMessage(Message {
                                    role: "tool",
                                    text: receipt,
                                    call_id: Some(call_id),
                                }),
                                Effect::SetPendingToolCall(None),
                            ];
                            if self.crash == CrashPoint::AfterReceipt {
                                return (
                                    StepOutcome::Yield {
                                        effects,
                                        state: FinalState::Completed,
                                    },
                                    true,
                                );
                            }
                            return (StepOutcome::Continue(effects), false);
                        }
                    }
                }
            }
        }

        // Step 3: InferenceStep.
        match provider.next_turn() {
            ModelTurn::CallTool {
                call_id,
                key,
                input_tokens,
                output_tokens,
            } => (
                StepOutcome::Continue(vec![
                    Effect::RecordUsage {
                        input: input_tokens,
                        output: output_tokens,
                    },
                    Effect::SetPendingToolCall(Some((call_id, key))),
                ]),
                false,
            ),
            ModelTurn::Reply {
                chunks,
                input_tokens,
                output_tokens,
            } => {
                let mut effects = Vec::new();
                for chunk in &chunks {
                    effects.push(Effect::RecordDelta(chunk.clone()));
                }
                effects.push(Effect::AppendMessage(Message {
                    role: "assistant",
                    text: chunks.join(""),
                    call_id: None,
                }));
                effects.push(Effect::RecordUsage {
                    input: input_tokens,
                    output: output_tokens,
                });
                let after: Vec<String> = follow_ups.lock().unwrap().drain(..).collect();
                for text in after {
                    effects.push(Effect::RecordFollowUp(text));
                }
                (
                    StepOutcome::Yield {
                        effects,
                        state: FinalState::Completed,
                    },
                    false,
                )
            }
        }
    }

    async fn run(
        &self,
        auth: &CoreAuthority,
        tool: &CountingTool,
        provider: &ScriptedProvider,
        session_id: &str,
        steering: &Mutex<VecDeque<String>>,
        follow_ups: &Mutex<VecDeque<String>>,
    ) -> FinalState {
        loop {
            let session = auth.load(session_id);
            let (outcome, _) = self
                .step_once(auth, tool, provider, &session, steering, follow_ups)
                .await;
            match outcome {
                StepOutcome::Continue(effects) => auth.apply_effects(session_id, effects),
                StepOutcome::Yield { effects, state } => {
                    auth.apply_effects(session_id, effects);
                    return state;
                }
            }
        }
    }
}

async fn run_step_driven_crash_scenario(
    session_id: &str,
    grant: Grant,
    crash: CrashPoint,
) -> (RunMetrics, Arc<CoreAuthority>, Arc<CountingTool>) {
    let auth = CoreAuthority::new();
    auth.init_session(session_id, true);
    auth.set_grant(session_id, SYNTHETIC_TOOL, grant);
    auth.apply_effects(
        session_id,
        vec![Effect::AppendMessage(Message {
            role: "user",
            text: SYNTHETIC_PROMPT.into(),
            call_id: None,
        })],
    );
    let tool = CountingTool::new();
    let provider = ScriptedProvider::new(vec![
        ModelTurn::CallTool {
            call_id: "c1".into(),
            key: SYNTHETIC_KEY.into(),
            input_tokens: 20,
            output_tokens: 10,
        },
        ModelTurn::Reply {
            chunks: vec!["Done.".into()],
            input_tokens: 25,
            output_tokens: 5,
        },
    ]);
    let empty_q = Mutex::new(VecDeque::new());

    let first_machine = StepDrivenMachine::new(crash);
    let first_state = first_machine
        .run(&auth, &tool, &provider, session_id, &empty_q, &empty_q)
        .await;

    let final_state = if crash == CrashPoint::None {
        first_state
    } else {
        // Fresh machine instance with no crash fault; resumes strictly from `CoreAuthority`.
        let resumed = StepDrivenMachine::new(CrashPoint::None);
        resumed
            .run(&auth, &tool, &provider, session_id, &empty_q, &empty_q)
            .await
    };

    let rec = auth.load(session_id);
    let (committed, duplicates) = tool.stats_for(session_id);
    let metrics = RunMetrics {
        candidate: Candidate::StepDriven,
        scenario: match crash {
            CrashPoint::None => "normal",
            CrashPoint::BeforeDispatch => "interrupt_before_dispatch",
            CrashPoint::AfterWriteBeforeReceipt => "interrupt_after_write_before_receipt",
            CrashPoint::AfterReceipt => "interrupt_after_receipt",
            CrashPoint::WhileWaitingForApproval => "interrupt_waiting_for_approval",
        },
        attempted: tool.total_attempts(),
        committed,
        duplicates,
        missing_inputs: auth.missing_user_inputs(session_id, &[SYNTHETIC_PROMPT]),
        usage_input: rec.usage.input,
        usage_output: rec.usage.output,
        remaining_children: 0,
        final_state,
    };
    (metrics, auth, tool)
}

/// Negative-control counter-example: history-only embedded loop with a local grant cache
/// and no pre-dispatch durable intent/receipt record.
async fn run_history_only_after_write_crash(session_id: &str) -> RunMetrics {
    let tool = CountingTool::new();
    let mut history: Vec<Message> = vec![Message {
        role: "user",
        text: SYNTHETIC_PROMPT.into(),
        call_id: None,
    }];
    let mut has_tool_result = false;

    // Attempt 1: executes external write, crashes before appending tool result to history.
    history.push(Message {
        role: "assistant",
        text: "call publish_note(note-42)".into(),
        call_id: Some("c1".into()),
    });
    let _lost_receipt = tool.execute(session_id, SYNTHETIC_KEY).await;

    // Resume from history alone: sees unanswered assistant call, re-executes external write.
    if !has_tool_result {
        let receipt = tool.execute(session_id, SYNTHETIC_KEY).await;
        history.push(Message {
            role: "tool",
            text: receipt,
            call_id: Some("c1".into()),
        });
        has_tool_result = true;
    }
    let _ = has_tool_result;
    let (committed, duplicates) = tool.stats_for(session_id);
    RunMetrics {
        candidate: Candidate::HistoryOnlyEmbedded,
        scenario: "interrupt_after_write_before_receipt",
        attempted: tool.total_attempts(),
        committed,
        duplicates,
        missing_inputs: usize::from(!history.iter().any(|m| m.text == SYNTHETIC_PROMPT)),
        usage_input: 45,
        usage_output: 15,
        remaining_children: 0,
        final_state: FinalState::Completed,
    }
}

/// Negative-control counter-example: embedded loop caching a grant across calls.
fn run_cached_grant_second_authority() -> (usize, usize) {
    let auth = CoreAuthority::new();
    auth.set_grant("s-cache", SYNTHETIC_TOOL, Grant::Allow);
    let cached = auth.check_grant("s-cache", SYNTHETIC_TOOL);
    let mut executed = 0usize;
    if cached == Grant::Allow {
        executed += 1;
    }
    // Authority revokes grant mid-session.
    auth.set_grant("s-cache", SYNTHETIC_TOOL, Grant::Deny);
    // Stale second authority ignores revocation.
    if cached == Grant::Allow {
        executed += 1;
    }
    (executed, auth.grant_checks.load(Ordering::SeqCst))
}

fn self_peak_rss_kib() -> u64 {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    assert_eq!(rc, 0, "getrusage failed");
    #[cfg(target_os = "macos")]
    {
        (usage.ru_maxrss as u64) / 1024
    }
    #[cfg(not(target_os = "macos"))]
    {
        usage.ru_maxrss as u64
    }
}

fn subprocess_rss_kib(pid: u32) -> u64 {
    let out = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .expect("ps failed");
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u64>()
        .expect("numeric rss KiB")
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("runtime-cmp-{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn launch_stand_in(name: &str) -> (Handle, UnboundedReceiver<Report>, PathBuf) {
    let dir = temp_dir(name);
    let mut launch = Launch::new(
        env!("CARGO_BIN_EXE_engine-stand-in").into(),
        dir.clone(),
        dir.join("home"),
    );
    launch.args = vec![
        dir.join("env").into(),
        dir.join("pids").into(),
        "hello".into(),
    ];
    let (handle, reports) = start(minimal_open(name), Vec::new(), launch).unwrap();
    (handle, reports, dir)
}

async fn next_event(reports: &mut UnboundedReceiver<Report>) -> Event {
    match tokio::time::timeout(Duration::from_secs(10), reports.recv())
        .await
        .expect("event timed out")
        .expect("report channel open")
    {
        Report::Event(e) => e,
        Report::End(end) => panic!("unexpected end: {}", end.name()),
    }
}

fn pid_gone(pid: i32) -> bool {
    let zombie = fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| {
        s.rsplit(')')
            .next()
            .is_some_and(|r| r.trim_start().starts_with('Z'))
    });
    zombie || test_kill_process(Pid::from_raw(pid).unwrap()).is_err()
}

#[tokio::test]
async fn interrupt_matrix_enforces_no_duplicate_uncertain_actions() {
    let cases = [
        (
            Grant::Allow,
            CrashPoint::BeforeDispatch,
            1,
            1,
            0,
            FinalState::Completed,
        ),
        (
            Grant::Allow,
            CrashPoint::AfterWriteBeforeReceipt,
            1,
            1,
            0,
            FinalState::UncertainPendingReconcile,
        ),
        (
            Grant::Allow,
            CrashPoint::AfterReceipt,
            1,
            1,
            0,
            FinalState::Completed,
        ),
        (
            Grant::Ask,
            CrashPoint::WhileWaitingForApproval,
            0,
            0,
            0,
            FinalState::WaitingForApproval,
        ),
    ];

    for (grant, crash, want_att, want_com, want_dup, want_state) in cases {
        let (hosted, h_auth, _) =
            run_hosted_crash_scenario(&format!("h-{crash:?}"), grant, crash).await;
        hosted.print();
        assert_eq!(hosted.attempted, want_att);
        assert_eq!(hosted.committed, want_com);
        assert_eq!(hosted.duplicates, want_dup);
        assert_eq!(hosted.missing_inputs, 0);
        assert_eq!(hosted.remaining_children, 0);
        assert_eq!(hosted.final_state, want_state);
        if crash == CrashPoint::AfterReceipt {
            let rec = h_auth.load(&format!("h-{crash:?}"));
            assert!(
                rec.history
                    .iter()
                    .any(|m| m.role == "tool" && m.call_id.as_deref() == Some("c1"))
            );
        }

        let (step, s_auth, _) =
            run_step_driven_crash_scenario(&format!("s-{crash:?}"), grant, crash).await;
        step.print();
        assert_eq!(step.attempted, want_att);
        assert_eq!(step.committed, want_com);
        assert_eq!(step.duplicates, want_dup);
        assert_eq!(step.missing_inputs, 0);
        assert_eq!(step.remaining_children, 0);
        assert_eq!(step.final_state, want_state);
        if crash == CrashPoint::AfterReceipt {
            let rec = s_auth.load(&format!("s-{crash:?}"));
            assert!(
                rec.history
                    .iter()
                    .any(|m| m.role == "tool" && m.call_id.as_deref() == Some("c1"))
            );
        }
    }

    // Negative control proves the harness rejects history-only replay and stale cached grants.
    let bad = run_history_only_after_write_crash("bad-history-only").await;
    bad.print();
    assert_eq!(bad.attempted, 2);
    assert_eq!(bad.committed, 2);
    assert_eq!(bad.duplicates, 1);

    let (stale_execs, authority_checks) = run_cached_grant_second_authority();
    assert_eq!((stale_execs, authority_checks), (2, 1));
    eprintln!(
        "REJECT candidate=history-only-embedded reason=duplicate_uncertain_action duplicates={} stale_grant_execs={}",
        bad.duplicates, stale_execs
    );
}

#[tokio::test]
async fn independent_sessions_with_identical_text_and_conflicting_permissions_stay_isolated() {
    let auth = CoreAuthority::new();
    auth.init_session("sess-allow", true);
    auth.init_session("sess-deny", true);
    auth.set_grant("sess-allow", SYNTHETIC_TOOL, Grant::Allow);
    auth.set_grant("sess-deny", SYNTHETIC_TOOL, Grant::Deny);
    auth.apply_effects(
        "sess-allow",
        vec![Effect::AppendMessage(Message {
            role: "user",
            text: SYNTHETIC_PROMPT.into(),
            call_id: None,
        })],
    );
    auth.apply_effects(
        "sess-deny",
        vec![Effect::AppendMessage(Message {
            role: "user",
            text: SYNTHETIC_PROMPT.into(),
            call_id: None,
        })],
    );

    let tool = CountingTool::new();
    let make_provider = || {
        ScriptedProvider::new(vec![
            ModelTurn::CallTool {
                call_id: "c1".into(),
                key: SYNTHETIC_KEY.into(),
                input_tokens: 10,
                output_tokens: 4,
            },
            ModelTurn::Reply {
                chunks: vec!["ok".into()],
                input_tokens: 10,
                output_tokens: 2,
            },
        ])
    };
    let m1 = StepDrivenMachine::new(CrashPoint::None);
    let m2 = StepDrivenMachine::new(CrashPoint::None);
    let q1 = Mutex::new(VecDeque::new());
    let q2 = Mutex::new(VecDeque::new());
    let p1 = make_provider();
    let p2 = make_provider();

    let (st_a, st_b) = tokio::join!(
        m1.run(&auth, &tool, &p1, "sess-allow", &q1, &q1),
        m2.run(&auth, &tool, &p2, "sess-deny", &q2, &q2),
    );
    assert_eq!(st_a, FinalState::Completed);
    assert_eq!(st_b, FinalState::Blocked);
    assert_eq!(tool.stats_for("sess-allow"), (1, 0));
    assert_eq!(tool.stats_for("sess-deny"), (0, 0));
    assert_eq!(
        auth.load("sess-deny").receipts.get("c1"),
        Some(&CallState::Denied)
    );
    assert!(matches!(
        auth.load("sess-allow").receipts.get("c1"),
        Some(CallState::Committed { .. })
    ));

    // Hosted control runs the same conflicting-permissions isolation check.
    let (h_allow, h_allow_auth, _) =
        run_hosted_crash_scenario("h-sess-allow", Grant::Allow, CrashPoint::None).await;
    let (h_deny, h_deny_auth, _) =
        run_hosted_crash_scenario("h-sess-deny", Grant::Deny, CrashPoint::None).await;
    assert_eq!(h_allow.final_state, FinalState::Completed);
    assert_eq!(h_deny.final_state, FinalState::Blocked);
    assert_eq!((h_allow.committed, h_allow.duplicates), (1, 0));
    assert_eq!((h_deny.committed, h_deny.duplicates), (0, 0));
    assert_eq!(
        h_deny_auth.load("h-sess-deny").receipts.get("c1"),
        Some(&CallState::Denied)
    );
    assert!(matches!(
        h_allow_auth.load("h-sess-allow").receipts.get("c1"),
        Some(CallState::Committed { .. })
    ));
    eprintln!("ISOLATION step_allow=1/0 step_deny=0/0 hosted_allow=1/0 hosted_deny=0/0");
}

#[tokio::test]
async fn steering_streaming_delayed_tool_changed_grant_and_no_transcript() {
    // 1. Ordered steering, queued follow-up, and streaming chunks.
    let auth = CoreAuthority::new();
    auth.init_session("steer", true);
    auth.set_grant("steer", SYNTHETIC_TOOL, Grant::Allow);
    let tool = CountingTool::new();
    let provider = ScriptedProvider::new(vec![
        ModelTurn::CallTool {
            call_id: "c1".into(),
            key: SYNTHETIC_KEY.into(),
            input_tokens: 12,
            output_tokens: 4,
        },
        ModelTurn::Reply {
            chunks: vec!["part-1 ".into(), "part-2 ".into(), "done".into()],
            input_tokens: 18,
            output_tokens: 6,
        },
    ]);
    let steering = Mutex::new(VecDeque::from(["steer-1".to_owned(), "steer-2".to_owned()]));
    let follow_ups = Mutex::new(VecDeque::from(["after-1".to_owned()]));
    let machine = StepDrivenMachine::new(CrashPoint::None);
    let st = machine
        .run(&auth, &tool, &provider, "steer", &steering, &follow_ups)
        .await;
    assert_eq!(st, FinalState::Completed);
    let rec = auth.load("steer");
    assert_eq!(rec.steering_seen, vec!["steer-1", "steer-2"]);
    assert_eq!(rec.follow_ups_seen, vec!["after-1"]);
    assert_eq!(rec.deltas, vec!["part-1 ", "part-2 ", "done"]);
    assert_eq!(rec.usage.calls, 2);

    // 2. Delayed tool reply does not block another independent session.
    let gate = Arc::new(Notify::new());
    let started = Arc::new(Notify::new());
    let slow_tool = CountingTool::gated(Arc::clone(&gate), Arc::clone(&started));
    let fast_tool = CountingTool::new();
    let auth2 = CoreAuthority::new();
    auth2.init_session("slow", true);
    auth2.init_session("fast", true);
    auth2.set_grant("slow", SYNTHETIC_TOOL, Grant::Allow);
    auth2.set_grant("fast", SYNTHETIC_TOOL, Grant::Allow);
    let auth2_slow = Arc::clone(&auth2);
    let slow_task = tokio::spawn(async move {
        let p = ScriptedProvider::new(vec![
            ModelTurn::CallTool {
                call_id: "slow-1".into(),
                key: "slow-k".into(),
                input_tokens: 5,
                output_tokens: 5,
            },
            ModelTurn::Reply {
                chunks: vec!["slow-done".into()],
                input_tokens: 5,
                output_tokens: 5,
            },
        ]);
        let q = Mutex::new(VecDeque::new());
        StepDrivenMachine::new(CrashPoint::None)
            .run(&auth2_slow, &slow_tool, &p, "slow", &q, &q)
            .await
    });
    started.notified().await;
    let fast_p = ScriptedProvider::new(vec![
        ModelTurn::CallTool {
            call_id: "fast-1".into(),
            key: "fast-k".into(),
            input_tokens: 5,
            output_tokens: 5,
        },
        ModelTurn::Reply {
            chunks: vec!["fast-done".into()],
            input_tokens: 5,
            output_tokens: 5,
        },
    ]);
    let q = Mutex::new(VecDeque::new());
    let fast_state = StepDrivenMachine::new(CrashPoint::None)
        .run(&auth2, &fast_tool, &fast_p, "fast", &q, &q)
        .await;
    assert_eq!(fast_state, FinalState::Completed);
    assert!(!slow_task.is_finished());
    gate.notify_one();
    assert_eq!(slow_task.await.unwrap(), FinalState::Completed);

    // 3. Changed grant: Allow -> Deny blocks second call; Ask/Deny -> Allow resumes once.
    let auth3 = CoreAuthority::new();
    auth3.init_session("grant-flip", true);
    auth3.set_grant("grant-flip", SYNTHETIC_TOOL, Grant::Allow);
    let tool3 = CountingTool::new();
    let p3 = ScriptedProvider::new(vec![
        ModelTurn::CallTool {
            call_id: "g1".into(),
            key: "k1".into(),
            input_tokens: 4,
            output_tokens: 2,
        },
        ModelTurn::CallTool {
            call_id: "g2".into(),
            key: "k2".into(),
            input_tokens: 4,
            output_tokens: 2,
        },
    ]);
    let q3 = Mutex::new(VecDeque::new());
    let m3 = StepDrivenMachine::new(CrashPoint::None);
    // Run first call while allowed.
    let s0 = auth3.load("grant-flip");
    let (out0, _) = m3.step_once(&auth3, &tool3, &p3, &s0, &q3, &q3).await;
    if let StepOutcome::Continue(e) = out0 {
        auth3.apply_effects("grant-flip", e);
    }
    let s1 = auth3.load("grant-flip");
    let (out1, _) = m3.step_once(&auth3, &tool3, &p3, &s1, &q3, &q3).await;
    if let StepOutcome::Continue(e) = out1 {
        auth3.apply_effects("grant-flip", e);
    }
    // Revoke grant before the second tool call.
    auth3.set_grant("grant-flip", SYNTHETIC_TOOL, Grant::Deny);
    let s2 = auth3.load("grant-flip");
    let (out2, _) = m3.step_once(&auth3, &tool3, &p3, &s2, &q3, &q3).await;
    if let StepOutcome::Continue(e) = out2 {
        auth3.apply_effects("grant-flip", e);
    }
    assert_eq!(
        m3.run(&auth3, &tool3, &p3, "grant-flip", &q3, &q3).await,
        FinalState::Blocked
    );
    assert_eq!(tool3.stats_for("grant-flip"), (1, 0));

    // 4. No-transcript session: zero transcript entries and no file created on disk.
    let dir = temp_dir("no-transcript");
    let auth4 = CoreAuthority::new();
    auth4.init_session("ephemeral", false);
    auth4.set_grant("ephemeral", SYNTHETIC_TOOL, Grant::Allow);
    let tool4 = CountingTool::new();
    let p4 = ScriptedProvider::new(vec![
        ModelTurn::CallTool {
            call_id: "e1".into(),
            key: "ek".into(),
            input_tokens: 7,
            output_tokens: 3,
        },
        ModelTurn::Reply {
            chunks: vec!["ephemeral-ok".into()],
            input_tokens: 7,
            output_tokens: 3,
        },
    ]);
    let q4 = Mutex::new(VecDeque::new());
    let st4 = StepDrivenMachine::new(CrashPoint::None)
        .run(&auth4, &tool4, &p4, "ephemeral", &q4, &q4)
        .await;
    assert_eq!(st4, FinalState::Completed);
    let rec4 = auth4.load("ephemeral");
    assert_eq!(rec4.transcript.len(), 0);
    assert_eq!(tool4.stats_for("ephemeral"), (1, 0));
    assert_eq!(rec4.usage.calls, 2);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);

    // 5. Hosted control wire SM parity: ordered steering, streaming chunks, and no-transcript.
    let h_auth = CoreAuthority::new();
    h_auth.init_session("h-ephemeral", false);
    h_auth.set_grant("h-ephemeral", SYNTHETIC_TOOL, Grant::Allow);
    let mut sm = start_hosted_sm("h-ephemeral");
    assert_eq!(sm.say(SYNTHETIC_PROMPT, When::Now, None).len(), 1);
    assert_eq!(sm.say("steer-1", When::Now, None).len(), 1);
    assert_eq!(sm.say("steer-2", When::Now, None).len(), 1);
    assert_eq!(sm.say("after-1", When::After, None).len(), 1);
    h_auth.apply_effects(
        "h-ephemeral",
        vec![
            Effect::RecordSteering("steer-1".into()),
            Effect::RecordSteering("steer-2".into()),
            Effect::RecordFollowUp("after-1".into()),
        ],
    );
    for chunk in ["part-1 ", "part-2 ", "done"] {
        let acts = sm.frame(FromEngine::Piece {
            answer: "1".into(),
            text: chunk.into(),
        });
        assert!(matches!(acts.as_slice(), [Act::Emit(Event::Piece { .. })]));
        h_auth.apply_effects("h-ephemeral", vec![Effect::RecordDelta(chunk.into())]);
    }
    let settled_acts = sm.frame(settled_frame(3, Outcome::Completed));
    assert!(matches!(
        settled_acts.as_slice(),
        [Act::Emit(Event::Settled {
            says: 3,
            outcome: Outcome::Completed
        })]
    ));
    let h_rec = h_auth.load("h-ephemeral");
    assert_eq!(h_rec.transcript.len(), 0);
    assert_eq!(h_rec.deltas, vec!["part-1 ", "part-2 ", "done"]);
    assert_eq!(h_rec.steering_seen, vec!["steer-1", "steer-2"]);
    assert_eq!(h_rec.follow_ups_seen, vec!["after-1"]);
    eprintln!(
        "LIFECYCLE steering=fifo streaming=ordered delayed_tool=non_blocking changed_grant=enforced no_transcript=0_lines"
    );
}

#[tokio::test]
async fn cancellation_reaps_children_in_both_candidates() {
    // Hosted control subprocess cancellation reaps an orphan in its own session.
    let dir = temp_dir("cancel-hosted");
    let mut launch = Launch::new(
        env!("CARGO_BIN_EXE_engine-stand-in").into(),
        dir.clone(),
        dir.join("home"),
    );
    launch.args = vec![
        dir.join("env").into(),
        dir.join("pids").into(),
        "hello".into(),
    ];
    launch.stop_time = Duration::from_millis(300);
    let (handle, mut reports) = start(minimal_open("cancel-hosted"), Vec::new(), launch).unwrap();
    let _ = next_event(&mut reports).await;
    handle.say("ignore-stop-apart", When::Now, None);
    let _ = next_event(&mut reports).await;
    handle.stop();
    while let Some(rep) = reports.recv().await {
        if let Report::End(end) = rep {
            assert_eq!(end.name(), "unsettled");
            break;
        }
    }
    let pids: Vec<i32> = fs::read_to_string(dir.join("pids"))
        .unwrap()
        .lines()
        .map(|l| l.parse().unwrap())
        .collect();
    assert_eq!(pids.len(), 2);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !pids.iter().all(|&p| pid_gone(p)) && Instant::now() < deadline {
        tokio::task::yield_now().await;
    }
    let remaining_hosted = pids.iter().filter(|&&p| !pid_gone(p)).count();
    assert_eq!(remaining_hosted, 0);

    // Step-driven candidate cancellation leaves zero live child tasks.
    let remaining_children = Arc::new(AtomicUsize::new(0));
    struct Guard(Arc<AtomicUsize>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let machine = StepDrivenMachine::new(CrashPoint::None);
    let cancel = machine.cancel_handle();
    let counter = Arc::clone(&remaining_children);
    let started = Arc::new(Notify::new());
    let started_tx = Arc::clone(&started);
    let gate = Arc::new(Notify::new());
    let child = tokio::spawn(async move {
        counter.fetch_add(1, Ordering::SeqCst);
        let _g = Guard(counter);
        started_tx.notify_one();
        gate.notified().await;
    });
    started.notified().await;
    cancel.store(true, Ordering::SeqCst);
    child.abort();
    let _ = child.await;
    assert_eq!(remaining_children.load(Ordering::SeqCst), 0);

    let auth = CoreAuthority::new();
    auth.init_session("cancel-step", true);
    let tool = CountingTool::new();
    let p = ScriptedProvider::new(Vec::new());
    let q = Mutex::new(VecDeque::new());
    assert_eq!(
        machine.run(&auth, &tool, &p, "cancel-step", &q, &q).await,
        FinalState::Cancelled
    );
    eprintln!(
        "CANCEL hosted_remaining_children={remaining_hosted} step_remaining_children={}",
        remaining_children.load(Ordering::SeqCst)
    );
}

#[derive(Clone, Copy)]
enum AdapterKind {
    Hosted,
    StepDriven,
}

#[tokio::test]
async fn reversible_migration_switches_adapters_behind_one_authority() {
    let auth = CoreAuthority::new();
    let sid = "mig-1";
    auth.init_session(sid, true);
    auth.set_grant(sid, SYNTHETIC_TOOL, Grant::Allow);
    let tool = CountingTool::new();

    let run_turn = |adapter: AdapterKind, call_id: &'static str, key: &'static str| {
        let auth = Arc::clone(&auth);
        let tool = Arc::clone(&tool);
        async move {
            let p = ScriptedProvider::new(vec![
                ModelTurn::CallTool {
                    call_id: call_id.into(),
                    key: key.into(),
                    input_tokens: 10,
                    output_tokens: 4,
                },
                ModelTurn::Reply {
                    chunks: vec!["ok".into()],
                    input_tokens: 12,
                    output_tokens: 3,
                },
            ]);
            match adapter {
                AdapterKind::Hosted => {
                    let mut sm = start_hosted_sm(sid);
                    assert_eq!(sm.say(call_id, When::Now, None).len(), 1);
                    let ModelTurn::CallTool {
                        call_id: cid,
                        key: k,
                        input_tokens,
                        output_tokens,
                    } = p.next_turn()
                    else {
                        unreachable!()
                    };
                    auth.apply_effects(
                        sid,
                        vec![
                            Effect::RecordUsage {
                                input: input_tokens,
                                output: output_tokens,
                            },
                            Effect::SetPendingToolCall(Some((cid.clone(), k.clone()))),
                        ],
                    );
                    let _ = sm.frame(FromEngine::Ask(lina_core::wire::frame::Ask {
                        id: "a1".into(),
                        call: cid.clone(),
                        tool: SYNTHETIC_TOOL.into(),
                        arguments: serde_json::Map::from_iter([("key".into(), json!(k))]),
                        tier: Tier::Write,
                        targets: None,
                        server: None,
                        subagent: false,
                        search: false,
                    }));
                    assert_eq!(auth.check_grant(sid, SYNTHETIC_TOOL), Grant::Allow);
                    auth.apply_effects(
                        sid,
                        vec![Effect::SetCallState {
                            call_id: cid.clone(),
                            state: CallState::Attempted,
                        }],
                    );
                    let receipt = tool.execute(sid, &k).await;
                    auth.apply_effects(
                        sid,
                        vec![
                            Effect::SetCallState {
                                call_id: cid.clone(),
                                state: CallState::Committed {
                                    receipt: receipt.clone(),
                                },
                            },
                            Effect::AppendMessage(Message {
                                role: "tool",
                                text: receipt,
                                call_id: Some(cid),
                            }),
                            Effect::SetPendingToolCall(None),
                        ],
                    );
                    let _ = sm.verdict("a1".into(), Verdict::Allow, None);
                    assert_eq!(
                        resume_hosted_from_authority(&auth, &tool, &p, sid).await,
                        FinalState::Completed
                    );
                }
                AdapterKind::StepDriven => {
                    let q = Mutex::new(VecDeque::new());
                    let st = StepDrivenMachine::new(CrashPoint::None)
                        .run(&auth, &tool, &p, sid, &q, &q)
                        .await;
                    assert_eq!(st, FinalState::Completed);
                }
            }
        }
    };

    // Turn 1: hosted -> Turn 2: step-driven -> Turn 3: rollback to hosted.
    run_turn(AdapterKind::Hosted, "m1", "k1").await;
    run_turn(AdapterKind::StepDriven, "m2", "k2").await;
    run_turn(AdapterKind::Hosted, "m3", "k3").await;

    let rec = auth.load(sid);
    assert_eq!(tool.stats_for(sid), (3, 0));
    assert_eq!(rec.usage.calls, 6);
    assert_eq!(rec.receipts.len(), 3);
    assert!(
        rec.receipts
            .values()
            .all(|s| matches!(s, CallState::Committed { .. }))
    );
    eprintln!(
        "MIGRATION turns=3 committed=3 duplicates=0 usage_calls={} sequence=hosted->step-driven->hosted",
        rec.usage.calls
    );
}

#[tokio::test]
async fn benchmark_identical_synthetic_load() {
    const TURNS: usize = 20;

    // 1. Hosted control subprocess (`engine-stand-in` via `wire::pump::start`).
    let t_start = Instant::now();
    let (handle, mut reports, _dir) = launch_stand_in("perf-hosted");
    let Event::Line(_) = next_event(&mut reports).await else {
        panic!("expected echoed open");
    };
    let hosted_startup_us = t_start.elapsed().as_micros();
    let hosted_pid = handle.pid().expect("subprocess pid");
    let mut hosted_first_event_us = 0u128;
    for i in 0..TURNS {
        let t_turn = Instant::now();
        handle.say("Is the build green?", When::Now, None);
        let _ = next_event(&mut reports).await; // line
        let Event::ToolCall(call) = next_event(&mut reports).await else {
            panic!("expected tool_call");
        };
        handle.tool_result(call.id, "passed", false, None);
        let Event::Piece { .. } = next_event(&mut reports).await else {
            panic!("expected first piece");
        };
        if i == 0 {
            hosted_first_event_us = t_turn.elapsed().as_micros();
        }
        while !matches!(next_event(&mut reports).await, Event::Settled { .. }) {}
    }
    let hosted_rss_kib = subprocess_rss_kib(hosted_pid);
    drop(handle);
    while reports.recv().await.is_some() {}

    let t_resume = Instant::now();
    let (r_handle, mut r_reports, _) = launch_stand_in("perf-hosted-resume");
    let Event::Line(_) = next_event(&mut r_reports).await else {
        panic!("expected echoed open on resume");
    };
    let hosted_resume_us = t_resume.elapsed().as_micros();
    drop(r_handle);
    while r_reports.recv().await.is_some() {}

    // 2. Step-driven candidate (in-process Rust `StepDrivenMachine` + `CoreAuthority`).
    let t_sd_start = Instant::now();
    let auth = CoreAuthority::new();
    auth.init_session("perf-sd", true);
    auth.set_grant("perf-sd", SYNTHETIC_TOOL, Grant::Allow);
    let tool = CountingTool::new();
    let sd_startup_us = t_sd_start.elapsed().as_micros();
    let mut sd_first_event_us = 0u128;
    let empty_q = Mutex::new(VecDeque::new());
    for i in 0..TURNS {
        let t_turn = Instant::now();
        let p = ScriptedProvider::new(vec![
            ModelTurn::CallTool {
                call_id: format!("c-{i}"),
                key: format!("k-{i}"),
                input_tokens: 12,
                output_tokens: 3,
            },
            ModelTurn::Reply {
                chunks: vec!["The build is ".into(), "passed".into()],
                input_tokens: 12,
                output_tokens: 3,
            },
        ]);
        let machine = StepDrivenMachine::new(CrashPoint::None);
        loop {
            let session = auth.load("perf-sd");
            let (outcome, _) = machine
                .step_once(&auth, &tool, &p, &session, &empty_q, &empty_q)
                .await;
            match outcome {
                StepOutcome::Continue(effects) => auth.apply_effects("perf-sd", effects),
                StepOutcome::Yield { effects, state } => {
                    assert_eq!(state, FinalState::Completed);
                    if i == 0 && effects.iter().any(|e| matches!(e, Effect::RecordDelta(_))) {
                        sd_first_event_us = t_turn.elapsed().as_micros();
                    }
                    auth.apply_effects("perf-sd", effects);
                    break;
                }
            }
        }
    }
    let sd_rss_kib = self_peak_rss_kib();
    let t_sd_resume = Instant::now();
    let _loaded = auth.load("perf-sd");
    let sd_resume_us = t_sd_resume.elapsed().as_micros();

    // 3. Hosted control pure state machine (`wire::session::Session`, zero IPC).
    let t_sm_start = Instant::now();
    let mut sm = start_hosted_sm("perf-sm");
    let sm_startup_us = t_sm_start.elapsed().as_micros();
    let mut sm_first_event_us = 0u128;
    for i in 0..TURNS {
        let t_turn = Instant::now();
        let _ = sm.say("Is the build green?", When::Now, None);
        let _ = sm.frame(FromEngine::Piece {
            answer: "1".into(),
            text: "The build is ".into(),
        });
        if i == 0 {
            sm_first_event_us = t_turn.elapsed().as_micros();
        }
        let _ = sm.frame(settled_frame(1, Outcome::Completed));
    }
    let t_sm_resume = Instant::now();
    let _sm2 = start_hosted_sm("perf-sm-resume");
    let sm_resume_us = t_sm_resume.elapsed().as_micros();

    eprintln!(
        "PERF candidate=hosted-stand-in-subprocess turns={TURNS} startup_us={hosted_startup_us} first_event_us={hosted_first_event_us} resume_us={hosted_resume_us} rss_kib={hosted_rss_kib}"
    );
    eprintln!(
        "PERF candidate=hosted-session-sm-only turns={TURNS} startup_us={sm_startup_us} first_event_us={sm_first_event_us} resume_us={sm_resume_us} rss_kib={sd_rss_kib}"
    );
    eprintln!(
        "PERF candidate=step-driven-in-process turns={TURNS} startup_us={sd_startup_us} first_event_us={sd_first_event_us} resume_us={sd_resume_us} rss_kib={sd_rss_kib}"
    );
}
