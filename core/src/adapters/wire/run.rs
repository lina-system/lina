//! Shared run contract layered over [`super::session::Session`] without changing wire protocol v1.
//!
//! Each caller (`conversation`, `goal`, `worker`, `scoped_lookup`, `cognition`, `world`) owns the
//! lifetime and wake policy of its run. Core remains the single [`Authority`] for run fencing,
//! input revisions, fresh grants, pre-dispatch effect intent/receipts, transcript persistence, and
//! ordered event records.

use std::collections::{BTreeMap, BTreeSet};

use uuid::Uuid;

use super::frame::{
    Ask, BackgroundItem, Broken, Call, FromEngine, Open, Outcome, ToEngine, Usage, Verdict, When,
    Words,
};
use super::session::{Act, End, Event, Session, Timer};

/// Identity of one execution run, fenced by attempt and generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RunId {
    pub run: Uuid,
    /// Monotonically increases across resumes within the same generation (starts at 1).
    pub attempt: u64,
    /// Advances when a run is replaced so late output from an older generation is fenced (starts at 1).
    pub generation: u64,
}

impl RunId {
    pub fn initial(run: Uuid) -> Self {
        Self {
            run,
            attempt: 1,
            generation: 1,
        }
    }

    pub fn next_attempt(self) -> Self {
        Self {
            attempt: self.attempt + 1,
            ..self
        }
    }

    pub fn replacement(self) -> Self {
        Self {
            attempt: 1,
            generation: self.generation + 1,
            ..self
        }
    }
}

/// Caller scope sharing this single run contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RunKind {
    Conversation,
    Goal,
    Worker,
    ScopedLookup,
    Cognition,
    World,
}

impl RunKind {
    /// Only non-private goal runs may request worker dispatch.
    pub const fn may_dispatch_worker(self) -> bool {
        matches!(self, Self::Goal)
    }

    /// Scoped lookups, cognition steps, and World steps never persist conversation transcripts.
    pub const fn allows_transcript(self) -> bool {
        matches!(self, Self::Conversation | Self::Goal | Self::Worker)
    }

    /// Detached subagent handoff (`detach_task`) belongs to hosted conversations only (#1999).
    pub const fn allows_detach(self) -> bool {
        matches!(self, Self::Conversation)
    }
}

/// Configuration for one run; policy checks derive strictly from `kind` and `private`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunSpec {
    pub id: RunId,
    pub kind: RunKind,
    pub agent: String,
    pub input_revision: u64,
    pub private: bool,
    /// Tool names that dispatch workers; enforced by `Run` so non-goal and private runs cannot dispatch.
    pub worker_dispatch_tools: BTreeSet<String>,
}

impl RunSpec {
    pub fn new(id: RunId, kind: RunKind, agent: impl Into<String>, input_revision: u64) -> Self {
        Self {
            id,
            kind,
            agent: agent.into(),
            input_revision,
            private: !kind.allows_transcript(),
            worker_dispatch_tools: BTreeSet::new(),
        }
    }

    pub fn with_private(mut self) -> Self {
        self.private = true;
        self
    }

    pub fn with_worker_dispatch_tools<I, S>(mut self, tools: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.worker_dispatch_tools = tools.into_iter().map(Into::into).collect();
        self
    }

    pub fn persists_transcript(&self) -> bool {
        !self.private && self.kind.allows_transcript()
    }

    pub fn allows_worker_dispatch(&self) -> bool {
        !self.private && self.kind.may_dispatch_worker()
    }

    pub fn allows_detach(&self) -> bool {
        !self.private && self.kind.allows_detach()
    }
}

/// Lifecycle phase observed by the host for cancellation attribution and safe-boundary flushing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Starting,
    Idle,
    Output,
    WaitingApproval,
    ToolExecution,
    Settled,
    Cancelled,
    Failed,
}

/// Distinct delivery modes mapped directly onto v1 wire frames.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    /// Immediate mid-turn steering (`say` with `when: "now"`).
    ImmediateSteer {
        input_id: Uuid,
        words: Words,
        notes: Option<String>,
    },
    /// Queued follow-up input (`say` with `when: "after"`).
    QueuedFollowUp {
        input_id: Uuid,
        words: Words,
        notes: Option<String>,
    },
    /// Input admitted only at a safe boundary without interrupting generation.
    SafeBoundary(BoundaryInput),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoundaryInput {
    /// Goal/worker note (`ToEngine::Note`).
    Note { note_id: Uuid, text: String },
    /// Background results (`ToEngine::BackgroundResult`), held until a safe tool/idle boundary (#1999).
    Background(Vec<BackgroundItem>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryKind {
    ImmediateSteer,
    QueuedFollowUp,
    SafeNote,
    SafeBackground,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmitStatus {
    Sent,
    BufferedAtSafeBoundary,
    Duplicate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grant {
    Allow,
    Deny,
}

/// Authoritative identity for an outward write across attempts of the same run.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EffectKey {
    pub run: Uuid,
    pub idempotency_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EffectState {
    /// Persisted before invoking an external write so crashes never trigger automatic resubmission.
    Attempted,
    Committed {
        receipt: String,
    },
    Denied {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DispatchDecision {
    Execute,
    ReuseReceipt(String),
    UncertainPendingReconcile,
    Blocked(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TranscriptWrite {
    Line(String),
    Rewrite {
        from: u64,
        lines: Vec<String>,
        size: u64,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct RunEventEnvelope {
    pub id: RunId,
    pub kind: RunKind,
    /// Strictly increasing per run starting at 1.
    pub seq: u64,
    pub event: RunEvent,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RunEvent {
    InputAccepted {
        input_id: Uuid,
        delivery: DeliveryKind,
    },
    OutputPiece {
        answer: String,
        text: String,
    },
    ApprovalRequested {
        ask: Ask,
    },
    ApprovalDecided {
        ask_id: String,
        verdict: Verdict,
    },
    ToolRequested {
        call: Call,
    },
    ToolBlocked {
        call_id: String,
        tool: String,
        reason: String,
    },
    BackgroundDelivered {
        ids: Vec<Uuid>,
        delivered_at: u64,
    },
    Usage(Usage),
    Terminal {
        outcome: Terminal,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Terminal {
    Completed,
    RoundLimit,
    Cancelled { during: Phase, reason: String },
    Failed { message: String },
    Ended(End),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RunError {
    #[error("invalid run identity: attempt and generation must start at 1")]
    InvalidRunId,
    #[error("run {run} generation {expected} is stale; active generation is {actual}")]
    StaleGeneration {
        run: Uuid,
        expected: u64,
        actual: u64,
    },
    #[error(
        "run {run} generation {generation} attempt {expected} is stale; latest attempt is {actual}"
    )]
    StaleAttempt {
        run: Uuid,
        generation: u64,
        expected: u64,
        actual: u64,
    },
    #[error("run {run} input revision {expected} is stale; current revision is {current}")]
    StaleInputRevision {
        run: Uuid,
        expected: u64,
        current: u64,
    },
    #[error("run {run} cannot resume because grant for tool {tool:?} is denied")]
    GrantRevoked { run: Uuid, tool: String },
    #[error("run kind {0:?} cannot dispatch a worker")]
    WorkerDispatchForbidden(RunKind),
    #[error("run is already ended or cancelling")]
    Stopped,
    #[error("no pending ask with id {0:?}")]
    UnknownAsk(String),
    #[error("no pending tool call with id {0:?}")]
    UnknownCall(String),
    #[error("run is missing from authority")]
    MissingRun,
}

/// Single core authority consulted for fencing, revisions, grants, receipts, transcripts, and events.
pub trait Authority {
    fn active_generation(&self, run: Uuid) -> Option<u64>;
    fn latest_attempt(&self, run: Uuid, generation: u64) -> Option<u64>;
    fn register_run(&mut self, spec: &RunSpec) -> Result<(), RunError>;
    fn current_input_revision(&self, run: Uuid) -> Option<u64>;
    fn check_grant(&self, spec: &RunSpec, tool: &str) -> Grant;
    fn effect_state(&self, key: &EffectKey) -> Option<EffectState>;
    fn record_attempt(&mut self, key: EffectKey) -> Result<(), RunError>;
    fn record_commit(&mut self, key: EffectKey, receipt: String) -> Result<(), RunError>;
    fn record_denied(&mut self, key: EffectKey, reason: String) -> Result<(), RunError>;
    fn record_transcript(&mut self, id: RunId, write: TranscriptWrite);
    fn record_event(&mut self, envelope: RunEventEnvelope);
}

const WORKER_DISPATCH_REFUSED: &str = "this run scope cannot dispatch a worker";
const DETACH_REFUSED: &str = "this run scope cannot detach a background task";
const GRANT_DENIED: &str = "grant denied by core authority";
const CANCELLING_REFUSED: &str = "run is cancelling and cannot acquire new authority";

/// One fenced execution session wrapping the existing v1 [`Session`] state machine.
pub struct Run {
    spec: RunSpec,
    session: Session,
    phase: Phase,
    next_seq: u64,
    unsettled_says: u32,
    buffered_turn: bool,
    cancelling: bool,
    cancelled_during: Option<Phase>,
    cancel_reason: Option<String>,
    terminal_emitted: bool,
    seen_inputs: BTreeSet<Uuid>,
    /// Deduplicates `Usage` frames that carry a gateway `request` UUID (`open.request_ids = true`).
    seen_usage_requests: BTreeSet<Uuid>,
    open_asks: BTreeMap<String, Ask>,
    open_calls: BTreeMap<String, Call>,
    pending_background: Vec<BackgroundItem>,
}

impl Run {
    pub fn start(
        spec: RunSpec,
        open: Open,
        lines: Vec<String>,
        authority: &mut dyn Authority,
    ) -> Result<(Self, Vec<Act>), RunError> {
        if spec.id.attempt < 1 || spec.id.generation < 1 {
            return Err(RunError::InvalidRunId);
        }
        authority.register_run(&spec)?;
        let replay = if spec.persists_transcript() {
            lines
        } else {
            Vec::new()
        };
        let (session, acts) = Session::start(open, replay);
        Ok((Self::new(spec, session), acts))
    }

    /// Resumes `run` on a strictly newer attempt after verifying generation, input revision, and required grants.
    pub fn resume(
        spec: RunSpec,
        open: Open,
        lines: Vec<String>,
        required_grants: &[&str],
        authority: &mut dyn Authority,
    ) -> Result<(Self, Vec<Act>), RunError> {
        if spec.id.attempt < 1 || spec.id.generation < 1 {
            return Err(RunError::InvalidRunId);
        }
        let Some(active_gen) = authority.active_generation(spec.id.run) else {
            return Err(RunError::MissingRun);
        };
        if spec.id.generation != active_gen {
            return Err(RunError::StaleGeneration {
                run: spec.id.run,
                expected: spec.id.generation,
                actual: active_gen,
            });
        }
        let Some(current_rev) = authority.current_input_revision(spec.id.run) else {
            return Err(RunError::MissingRun);
        };
        if spec.input_revision != current_rev {
            return Err(RunError::StaleInputRevision {
                run: spec.id.run,
                expected: spec.input_revision,
                current: current_rev,
            });
        }
        if let Some(prev_attempt) = authority.latest_attempt(spec.id.run, active_gen)
            && spec.id.attempt <= prev_attempt
        {
            return Err(RunError::StaleAttempt {
                run: spec.id.run,
                generation: active_gen,
                expected: spec.id.attempt,
                actual: prev_attempt,
            });
        }
        for &tool in required_grants {
            if authority.check_grant(&spec, tool) != Grant::Allow {
                return Err(RunError::GrantRevoked {
                    run: spec.id.run,
                    tool: tool.to_owned(),
                });
            }
        }
        authority.register_run(&spec)?;
        let replay = if spec.persists_transcript() {
            lines
        } else {
            Vec::new()
        };
        let (session, acts) = Session::start(open, replay);
        Ok((Self::new(spec, session), acts))
    }

    fn new(spec: RunSpec, session: Session) -> Self {
        Self {
            spec,
            session,
            phase: Phase::Starting,
            next_seq: 1,
            unsettled_says: 0,
            buffered_turn: false,
            cancelling: false,
            cancelled_during: None,
            cancel_reason: None,
            terminal_emitted: false,
            seen_inputs: BTreeSet::new(),
            seen_usage_requests: BTreeSet::new(),
            open_asks: BTreeMap::new(),
            open_calls: BTreeMap::new(),
            pending_background: Vec::new(),
        }
    }

    pub fn spec(&self) -> &RunSpec {
        &self.spec
    }

    pub fn id(&self) -> RunId {
        self.spec.id
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn is_terminal(&self) -> bool {
        self.terminal_emitted
    }

    /// Returns any background items that were never delivered before the run ended or was cancelled.
    pub fn take_undelivered_background(&mut self) -> Vec<BackgroundItem> {
        std::mem::take(&mut self.pending_background)
    }

    pub fn submit_input(
        &mut self,
        input: Input,
        authority: &mut dyn Authority,
    ) -> Result<(SubmitStatus, Vec<Act>), RunError> {
        self.ensure_active(authority)?;
        if self.cancelling {
            return Err(RunError::Stopped);
        }
        match input {
            Input::ImmediateSteer {
                input_id,
                words,
                notes,
            } => {
                if !self.seen_inputs.insert(input_id) {
                    return Ok((SubmitStatus::Duplicate, Vec::new()));
                }
                let raw = self.session.say(words, When::Now, notes);
                self.unsettled_says += 1;
                self.note_turn_started();
                self.emit(
                    authority,
                    RunEvent::InputAccepted {
                        input_id,
                        delivery: DeliveryKind::ImmediateSteer,
                    },
                );
                let out = self.apply_acts(raw, authority);
                Ok((SubmitStatus::Sent, out))
            }
            Input::QueuedFollowUp {
                input_id,
                words,
                notes,
            } => {
                if !self.seen_inputs.insert(input_id) {
                    return Ok((SubmitStatus::Duplicate, Vec::new()));
                }
                let raw = self.session.say(words, When::After, notes);
                self.unsettled_says += 1;
                self.note_turn_started();
                self.emit(
                    authority,
                    RunEvent::InputAccepted {
                        input_id,
                        delivery: DeliveryKind::QueuedFollowUp,
                    },
                );
                let out = self.apply_acts(raw, authority);
                Ok((SubmitStatus::Sent, out))
            }
            Input::SafeBoundary(BoundaryInput::Note { note_id, text }) => {
                if !self.seen_inputs.insert(note_id) {
                    return Ok((SubmitStatus::Duplicate, Vec::new()));
                }
                let raw = self.session.turn(ToEngine::Note { note_id, text });
                self.unsettled_says += 1;
                self.note_turn_started();
                self.emit(
                    authority,
                    RunEvent::InputAccepted {
                        input_id: note_id,
                        delivery: DeliveryKind::SafeNote,
                    },
                );
                let out = self.apply_acts(raw, authority);
                Ok((SubmitStatus::Sent, out))
            }
            Input::SafeBoundary(BoundaryInput::Background(items)) => {
                let fresh: Vec<BackgroundItem> = items
                    .into_iter()
                    .filter(|item| self.seen_inputs.insert(item.id))
                    .collect();
                if fresh.is_empty() {
                    return Ok((SubmitStatus::Duplicate, Vec::new()));
                }
                if self.phase == Phase::Idle
                    && self.open_asks.is_empty()
                    && self.open_calls.is_empty()
                {
                    let out = self.send_background(fresh, authority);
                    Ok((SubmitStatus::Sent, out))
                } else {
                    self.pending_background.extend(fresh);
                    Ok((SubmitStatus::BufferedAtSafeBoundary, Vec::new()))
                }
            }
        }
    }

    pub fn request_worker_dispatch(
        &mut self,
        authority: &mut dyn Authority,
        worker_tool: &str,
    ) -> Result<(), RunError> {
        self.ensure_active(authority)?;
        if self.cancelling {
            return Err(RunError::Stopped);
        }
        if !self.spec.allows_worker_dispatch() {
            return Err(RunError::WorkerDispatchForbidden(self.spec.kind));
        }
        if authority.check_grant(&self.spec, worker_tool) != Grant::Allow {
            return Err(RunError::GrantRevoked {
                run: self.spec.id.run,
                tool: worker_tool.to_owned(),
            });
        }
        Ok(())
    }

    /// Evaluates whether an outward write may run now, recording `Attempted` before returning `Execute`.
    pub fn dispatch_effect(
        &mut self,
        authority: &mut dyn Authority,
        tool: &str,
        idempotency_key: &str,
    ) -> Result<DispatchDecision, RunError> {
        self.ensure_active(authority)?;
        let key = EffectKey {
            run: self.spec.id.run,
            idempotency_key: idempotency_key.to_owned(),
        };
        if self.cancelling {
            return Ok(DispatchDecision::Blocked(CANCELLING_REFUSED.to_owned()));
        }
        if self.spec.worker_dispatch_tools.contains(tool) && !self.spec.allows_worker_dispatch() {
            authority.record_denied(key, WORKER_DISPATCH_REFUSED.to_owned())?;
            return Ok(DispatchDecision::Blocked(
                WORKER_DISPATCH_REFUSED.to_owned(),
            ));
        }
        match authority.effect_state(&key) {
            Some(EffectState::Committed { receipt }) => {
                return Ok(DispatchDecision::ReuseReceipt(receipt));
            }
            Some(EffectState::Attempted) => {
                return Ok(DispatchDecision::UncertainPendingReconcile);
            }
            Some(EffectState::Denied { .. }) | None => {}
        }
        if authority.check_grant(&self.spec, tool) != Grant::Allow {
            authority.record_denied(key, GRANT_DENIED.to_owned())?;
            return Ok(DispatchDecision::Blocked(GRANT_DENIED.to_owned()));
        }
        authority.record_attempt(key)?;
        Ok(DispatchDecision::Execute)
    }

    pub fn decide_ask(
        &mut self,
        ask_id: &str,
        allow: bool,
        note: Option<String>,
        authority: &mut dyn Authority,
    ) -> Result<Vec<Act>, RunError> {
        self.ensure_active(authority)?;
        if self.cancelling {
            return Err(RunError::Stopped);
        }
        let Some(ask) = self.open_asks.remove(ask_id) else {
            return Err(RunError::UnknownAsk(ask_id.to_owned()));
        };
        let verdict = if !allow {
            Verdict::Block {
                reason: "denied by caller".to_owned(),
            }
        } else if self.spec.worker_dispatch_tools.contains(&ask.tool)
            && !self.spec.allows_worker_dispatch()
        {
            Verdict::Block {
                reason: WORKER_DISPATCH_REFUSED.to_owned(),
            }
        } else if authority.check_grant(&self.spec, &ask.tool) != Grant::Allow {
            Verdict::Block {
                reason: GRANT_DENIED.to_owned(),
            }
        } else {
            Verdict::Allow
        };
        let raw = self
            .session
            .verdict(ask_id.to_owned(), verdict.clone(), note);
        self.emit(
            authority,
            RunEvent::ApprovalDecided {
                ask_id: ask_id.to_owned(),
                verdict,
            },
        );
        self.refresh_active_phase();
        Ok(self.apply_acts(raw, authority))
    }

    pub fn tool_result(
        &mut self,
        call_id: &str,
        text: impl Into<String>,
        is_error: bool,
        note: Option<String>,
        authority: &mut dyn Authority,
    ) -> Result<Vec<Act>, RunError> {
        self.ensure_active(authority)?;
        if self.cancelling {
            return Err(RunError::Stopped);
        }
        if self.open_calls.remove(call_id).is_none() {
            return Err(RunError::UnknownCall(call_id.to_owned()));
        }
        let raw = self
            .session
            .tool_result(call_id.to_owned(), text.into(), is_error, note);
        let mut out = self.apply_acts(raw, authority);
        self.refresh_active_phase();
        if !self.cancelling && self.open_calls.is_empty() && self.open_asks.is_empty() {
            out.extend(self.flush_background(authority));
        }
        Ok(out)
    }

    pub fn cancel(
        &mut self,
        reason: impl Into<String>,
        authority: &mut dyn Authority,
    ) -> Result<Vec<Act>, RunError> {
        if self.terminal_emitted {
            return Ok(Vec::new());
        }
        self.ensure_fenced(authority)?;
        if self.cancelling {
            return Ok(Vec::new());
        }
        let reason = reason.into();
        let during = self.phase;
        self.cancelling = true;
        self.cancelled_during = Some(during);
        self.cancel_reason = Some(reason.clone());
        self.open_asks.clear();
        self.open_calls.clear();
        self.pending_background.clear();

        let raw = if self.unsettled_says > 0 {
            self.session.stop()
        } else {
            self.session.hang_up()
        };
        let mut out = self.apply_acts(raw, authority);
        if !self.terminal_emitted && self.phase == Phase::Idle {
            let hang = self.session.hang_up();
            out.extend(self.apply_acts(hang, authority));
        }
        Ok(out)
    }

    pub fn on_frame(
        &mut self,
        frame: FromEngine,
        authority: &mut dyn Authority,
    ) -> Result<Vec<Act>, RunError> {
        self.ensure_active(authority)?;
        let is_hello = matches!(frame, FromEngine::Hello { .. });
        let raw = self.session.frame(frame);
        let mut out = self.apply_acts(raw, authority);
        if is_hello && !self.terminal_emitted && self.phase == Phase::Starting {
            if self.buffered_turn {
                self.buffered_turn = false;
                self.phase = Phase::Output;
            } else {
                self.phase = Phase::Idle;
                if !self.cancelling {
                    out.extend(self.flush_background(authority));
                }
            }
        }
        Ok(out)
    }

    pub fn broken(
        &mut self,
        broken: &Broken,
        authority: &mut dyn Authority,
    ) -> Result<Vec<Act>, RunError> {
        self.ensure_active(authority)?;
        let raw = self.session.broken(broken);
        Ok(self.apply_acts(raw, authority))
    }

    pub fn output_closed(&mut self, authority: &mut dyn Authority) -> Result<Vec<Act>, RunError> {
        self.ensure_active(authority)?;
        let raw = self.session.output_closed();
        Ok(self.apply_acts(raw, authority))
    }

    pub fn expired(
        &mut self,
        timer: Timer,
        authority: &mut dyn Authority,
    ) -> Result<Vec<Act>, RunError> {
        self.ensure_active(authority)?;
        let raw = self.session.expired(timer);
        Ok(self.apply_acts(raw, authority))
    }

    fn ensure_fenced(&self, authority: &dyn Authority) -> Result<(), RunError> {
        let Some(active_gen) = authority.active_generation(self.spec.id.run) else {
            return Err(RunError::MissingRun);
        };
        if self.spec.id.generation != active_gen {
            return Err(RunError::StaleGeneration {
                run: self.spec.id.run,
                expected: self.spec.id.generation,
                actual: active_gen,
            });
        }
        if let Some(latest) = authority.latest_attempt(self.spec.id.run, active_gen)
            && self.spec.id.attempt != latest
        {
            return Err(RunError::StaleAttempt {
                run: self.spec.id.run,
                generation: active_gen,
                expected: self.spec.id.attempt,
                actual: latest,
            });
        }
        Ok(())
    }

    fn ensure_active(&self, authority: &dyn Authority) -> Result<(), RunError> {
        if self.terminal_emitted {
            return Err(RunError::Stopped);
        }
        self.ensure_fenced(authority)
    }

    fn note_turn_started(&mut self) {
        if self.phase == Phase::Starting {
            self.buffered_turn = true;
        } else if self.phase == Phase::Idle {
            self.phase = Phase::Output;
        }
    }

    fn refresh_active_phase(&mut self) {
        if self.terminal_emitted || self.cancelling {
            return;
        }
        self.phase = if !self.open_asks.is_empty() {
            Phase::WaitingApproval
        } else if !self.open_calls.is_empty() {
            Phase::ToolExecution
        } else if self.unsettled_says > 0 {
            Phase::Output
        } else if self.phase == Phase::Starting {
            Phase::Starting
        } else {
            Phase::Idle
        };
    }

    fn emit(&mut self, authority: &mut dyn Authority, event: RunEvent) {
        let seq = self.next_seq;
        self.next_seq += 1;
        authority.record_event(RunEventEnvelope {
            id: self.spec.id,
            kind: self.spec.kind,
            seq,
            event,
        });
    }

    fn emit_terminal(&mut self, authority: &mut dyn Authority, outcome: Terminal, phase: Phase) {
        if self.terminal_emitted {
            return;
        }
        self.terminal_emitted = true;
        self.phase = phase;
        self.open_asks.clear();
        self.open_calls.clear();
        self.pending_background.clear();
        self.emit(authority, RunEvent::Terminal { outcome });
    }

    fn flush_background(&mut self, authority: &mut dyn Authority) -> Vec<Act> {
        if self.pending_background.is_empty() {
            return Vec::new();
        }
        let items = std::mem::take(&mut self.pending_background);
        self.send_background(items, authority)
    }

    fn send_background(
        &mut self,
        items: Vec<BackgroundItem>,
        authority: &mut dyn Authority,
    ) -> Vec<Act> {
        for item in &items {
            self.emit(
                authority,
                RunEvent::InputAccepted {
                    input_id: item.id,
                    delivery: DeliveryKind::SafeBackground,
                },
            );
        }
        self.session.background_result(items)
    }

    fn apply_acts(&mut self, raw: Vec<Act>, authority: &mut dyn Authority) -> Vec<Act> {
        let mut out = Vec::new();
        for act in raw {
            if self.terminal_emitted {
                break;
            }
            match act {
                Act::Emit(event) => out.extend(self.handle_event(event, authority)),
                Act::End(end) => {
                    if self.cancelling {
                        let during = self.cancelled_during.unwrap_or(self.phase);
                        let reason = self.cancel_reason.take().unwrap_or_default();
                        self.emit_terminal(
                            authority,
                            Terminal::Cancelled { during, reason },
                            Phase::Cancelled,
                        );
                    } else {
                        let phase = if end == End::Closed {
                            Phase::Settled
                        } else {
                            Phase::Failed
                        };
                        self.emit_terminal(authority, Terminal::Ended(end.clone()), phase);
                    }
                    out.push(Act::End(end));
                }
                other => out.push(other),
            }
        }
        out
    }

    fn handle_event(&mut self, event: Event, authority: &mut dyn Authority) -> Vec<Act> {
        match event {
            Event::Line(line) => {
                if !self.cancelling && self.spec.persists_transcript() {
                    authority.record_transcript(self.spec.id, TranscriptWrite::Line(line));
                }
                Vec::new()
            }
            Event::Rewrite { from, lines, size } => {
                if !self.cancelling && self.spec.persists_transcript() {
                    authority.record_transcript(
                        self.spec.id,
                        TranscriptWrite::Rewrite { from, lines, size },
                    );
                }
                Vec::new()
            }
            Event::Piece { answer, text } => {
                if !self.cancelling {
                    self.phase = Phase::Output;
                    self.emit(authority, RunEvent::OutputPiece { answer, text });
                }
                Vec::new()
            }
            Event::Usage(usage) => {
                if let Some(req_id) = usage.request.as_deref()
                    && !self.seen_usage_requests.insert(*req_id)
                {
                    return Vec::new();
                }
                self.emit(authority, RunEvent::Usage(usage));
                Vec::new()
            }
            Event::Ask(ask) => {
                let block_reason = if self.cancelling {
                    Some(CANCELLING_REFUSED)
                } else if self.spec.worker_dispatch_tools.contains(&ask.tool)
                    && !self.spec.allows_worker_dispatch()
                {
                    Some(WORKER_DISPATCH_REFUSED)
                } else if authority.check_grant(&self.spec, &ask.tool) != Grant::Allow {
                    Some(GRANT_DENIED)
                } else {
                    None
                };
                if let Some(reason) = block_reason {
                    let _ = authority.record_denied(
                        EffectKey {
                            run: self.spec.id.run,
                            idempotency_key: ask.call.clone(),
                        },
                        reason.to_owned(),
                    );
                    let verdict = Verdict::Block {
                        reason: reason.to_owned(),
                    };
                    let acts = self.session.verdict(ask.id, verdict, None);
                    self.emit(
                        authority,
                        RunEvent::ToolBlocked {
                            call_id: ask.call,
                            tool: ask.tool,
                            reason: reason.to_owned(),
                        },
                    );
                    return acts;
                }
                self.phase = Phase::WaitingApproval;
                self.open_asks.insert(ask.id.clone(), ask.clone());
                self.emit(authority, RunEvent::ApprovalRequested { ask });
                Vec::new()
            }
            Event::ToolCall(call) => {
                let block_reason = if self.cancelling {
                    Some(CANCELLING_REFUSED)
                } else if self.spec.worker_dispatch_tools.contains(&call.tool)
                    && !self.spec.allows_worker_dispatch()
                {
                    Some(WORKER_DISPATCH_REFUSED)
                } else if authority.check_grant(&self.spec, &call.tool) != Grant::Allow {
                    Some(GRANT_DENIED)
                } else {
                    None
                };
                if let Some(reason) = block_reason {
                    let _ = authority.record_denied(
                        EffectKey {
                            run: self.spec.id.run,
                            idempotency_key: call.call.clone(),
                        },
                        reason.to_owned(),
                    );
                    let acts = self
                        .session
                        .tool_result(call.id, reason.to_owned(), true, None);
                    self.emit(
                        authority,
                        RunEvent::ToolBlocked {
                            call_id: call.call,
                            tool: call.tool,
                            reason: reason.to_owned(),
                        },
                    );
                    return acts;
                }
                self.phase = Phase::ToolExecution;
                self.open_calls.insert(call.id.clone(), call.clone());
                self.emit(authority, RunEvent::ToolRequested { call });
                Vec::new()
            }
            Event::DetachTask(req) => {
                if self.cancelling || !self.spec.allows_detach() {
                    return self.session.detach_accepted(
                        req.id,
                        None,
                        Some(
                            if self.cancelling {
                                CANCELLING_REFUSED
                            } else {
                                DETACH_REFUSED
                            }
                            .to_owned(),
                        ),
                    );
                }
                Vec::new()
            }
            Event::BackgroundDelivered(delivered) => {
                if !self.cancelling {
                    self.emit(
                        authority,
                        RunEvent::BackgroundDelivered {
                            ids: delivered.ids,
                            delivered_at: delivered.delivered_at,
                        },
                    );
                }
                Vec::new()
            }
            Event::Settled { says, outcome } => {
                self.unsettled_says = self.unsettled_says.saturating_sub(says);
                self.open_asks.clear();
                self.open_calls.clear();
                if self.cancelling {
                    if self.unsettled_says == 0 {
                        let during = self.cancelled_during.unwrap_or(self.phase);
                        let reason = self.cancel_reason.take().unwrap_or_default();
                        self.emit_terminal(
                            authority,
                            Terminal::Cancelled { during, reason },
                            Phase::Cancelled,
                        );
                    }
                    return Vec::new();
                }
                match outcome {
                    Outcome::Completed if self.unsettled_says > 0 => {
                        self.phase = Phase::Output;
                        self.flush_background(authority)
                    }
                    Outcome::Completed => {
                        self.emit_terminal(authority, Terminal::Completed, Phase::Settled);
                        Vec::new()
                    }
                    Outcome::RoundLimit => {
                        self.emit_terminal(authority, Terminal::RoundLimit, Phase::Settled);
                        Vec::new()
                    }
                    Outcome::Stopped => {
                        self.emit_terminal(
                            authority,
                            Terminal::Cancelled {
                                during: self.phase,
                                reason: "stopped".to_owned(),
                            },
                            Phase::Cancelled,
                        );
                        Vec::new()
                    }
                    Outcome::Failed(failed) => {
                        self.emit_terminal(
                            authority,
                            Terminal::Failed {
                                message: failed.message,
                            },
                            Phase::Failed,
                        );
                        Vec::new()
                    }
                    Outcome::RateLimited { message, .. } => {
                        self.emit_terminal(authority, Terminal::Failed { message }, Phase::Failed);
                        Vec::new()
                    }
                }
            }
            Event::Noted { .. }
            | Event::Steered { .. }
            | Event::Unasked(_)
            | Event::ReportCard(_)
            | Event::Read(_)
            | Event::Held
            | Event::Subagent(_)
            | Event::SubagentProgress(_)
            | Event::Retry(_)
            | Event::CommandDeclared { .. }
            | Event::CommandStarted { .. }
            | Event::Arrived { .. }
            | Event::Stopped => Vec::new(),
        }
    }
}
