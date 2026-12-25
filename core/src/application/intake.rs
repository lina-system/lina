//! Unified receiving place for owner words, agent messages, and outside notices (lina#58).
//!
//! Every item enters through [`receive`] or [`receive_with_model`], receives an idempotent
//! [`IntakeDecision`] keyed by `request_key`, writes a one-line timeline record, and routes
//! work without changing any session's system prompt, toolset, or earlier context.

pub mod delivery;
pub mod eval;
mod exchange;
pub use delivery::{
    AgentDelivery, DeliveryState, MAX_AGENT_ROUND_TRIPS, decision_label,
    format_delivery_status_line, list_deliveries, mark_delivery_read, mark_delivery_read_by_id,
    retarget_delivery_turn,
};
pub use exchange::send_from;
pub(crate) use exchange::send_from_consultation;
mod model;
mod rules;
mod store;

use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub use rules::{
    AcceptMode, DEFAULT_OWNER_TODO_AGENT, DEFAULT_WORK_KIT, ExplicitTarget, GroundStrength,
    IntakeConfig, KitRule, OutsideNotice, OutsideRule, Route, RoutineProposalSpec, RuleOutcome,
    Source, SpeakerKind, TodoDomainRule, WorkSize, default_todo_domain_rules,
    extract_explicit_target, format_timeline_line, parse_routine_proposal, passes_model_prefilter,
    quote_for_session, routine_proposal_name, select_todo_agent, select_work_plan,
};

use crate::events;
use crate::goals::handoff::{self, Handed};
use crate::goals::prepare::{self, WorkPlan};
use crate::goals::{self, GoalId, GoalTitle, NewTodo, OpenedBy, TodoId};
use crate::memory::exclusion;
use crate::model::Magpie;
use crate::permissions::ask::todo::{APPROVE, REJECT};
use crate::permissions::{floor, redact};
use crate::scheduler::{self, RoutineChange};
use crate::settings;
use crate::store::{AgentId, OwnerStore, Store, StoreError, Transaction};
use crate::talk;
use crate::world::responsibilities::{self, OwnerIntent, ResolvedBy};

pub(crate) const ROUTINE_PROPOSAL_ONCE_PREFIX: &str = "intake:routine_proposal:";
/// Ends the reason of a decision whose to-do was kept without a preparation (lina#1596).
const UNPREPARED: &str = "; not prepared: the daily preparation ceiling is reached";

/// One item arriving at the receiving place.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IntakeRequest {
    /// Stable idempotency key; submitting the same key twice yields one decision and one result.
    pub request_key: String,
    #[serde(default)]
    pub agent: String,
    pub source: Source,
    /// Sender identity (for `agent`: sending agent id; for `outside`: matches `outside.who`).
    #[serde(default)]
    pub sender: String,
    /// Message text for `owner` or `agent` items. Ignored when `source == Outside` (uses `outside.what`).
    #[serde(default)]
    pub text: String,
    /// Fixed schema required when `source == Source::Outside`.
    #[serde(default)]
    pub outside: Option<OutsideNotice>,
    /// Optional reply target (recorded notice id, outgoing id, or todo id).
    #[serde(default)]
    pub reply_to: Option<Uuid>,
    /// Optional thread identifier; follow-up items on an open goal's thread route directly there.
    #[serde(default)]
    pub thread_key: Option<String>,
    /// True when the sender is a bot (excluded from model classification pre-filter).
    #[serde(default)]
    pub is_bot: bool,
    /// Optional explicit work kind hint.
    #[serde(default)]
    pub kind: Option<String>,
    /// Optional explicit work size hint.
    #[serde(default)]
    pub size: Option<WorkSize>,
}

/// Recorded grounds for a goal opened from an outside notice, validated on resume.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalGrounds {
    pub goal_id: Uuid,
    pub source: String,
    pub sender: String,
    pub matched_rule: String,
    pub strength: GroundStrength,
    pub rule_version: String,
    pub thread_key: Option<String>,
}

/// Result of checking whether an outside-opened goal's grounds still hold on resume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroundsCheck {
    NotOutside,
    Valid(GoalGrounds),
    Invalid {
        grounds: GoalGrounds,
        reason: String,
    },
}

/// Persisted outcome of one intake item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntakeDecision {
    pub decision_id: Uuid,
    pub request_key: String,
    pub agent: String,
    pub source: Source,
    pub speaker_kind: SpeakerKind,
    pub sender: String,
    pub source_id: Option<String>,
    pub thread_key: Option<String>,
    pub route: Route,
    pub decided_by: String,
    pub target_kind: Option<String>,
    pub target_id: Option<Uuid>,
    pub linked_goal_id: Option<Uuid>,
    pub assigned_agent: Option<String>,
    pub work_kind: Option<String>,
    pub work_size: Option<WorkSize>,
    pub work_kit: Option<String>,
    pub placement: Option<String>,
    pub accept_mode: AcceptMode,
    pub would_route: Option<Route>,
    pub reason: String,
    pub timeline_line: String,
    pub created_at: i64,
    /// True when this response was served from an earlier decision with the same `request_key`.
    pub deduplicated: bool,
    /// Content ready for session delivery (only populated when the route delivers to a session).
    /// Non-owner content is always line-by-line quoted as `<external-data>`.
    pub session_payload: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum IntakeError {
    #[error("{0}")]
    Invalid(String),
    #[error("unknown agent: {0}")]
    UnknownAgent(String),
    #[error("outside goal grounds no longer hold: {0}")]
    GroundsInvalid(String),
    #[error("store error: {0}")]
    Store(#[from] StoreError),
}

/// Load the current [`IntakeConfig`] from install settings, falling back to defaults.
pub async fn load_config(tx: &Transaction<'_>) -> Result<IntakeConfig, StoreError> {
    settings::intake_config(tx).await
}

/// The configured model, if live intake may send items from `source` to it.
///
/// Its recorded evaluation must beat the rules on that source with the configured reasoning effort, in a sample
/// with at least [`eval::MIN_LABELLED_ITEMS`] items of the source. A result for another source, model or effort
/// does not count (lina#1247).
pub(crate) async fn eligible_model(
    tx: &Transaction<'_>,
    source: Source,
    config: &IntakeConfig,
) -> Result<Option<String>, StoreError> {
    let Some(model) = config
        .model
        .as_deref()
        .filter(|m| config.model_enabled && !m.trim().is_empty())
    else {
        return Ok(None);
    };
    let passed = store::model_beat_rules(tx, source, model, &config.reasoning_effort).await?;
    Ok(passed.then(|| model.to_owned()))
}

/// Receive one item using rule-first routing only (model disabled).
pub async fn receive(
    store: &Store,
    request: &IntakeRequest,
    config: &IntakeConfig,
) -> Result<IntakeDecision, IntakeError> {
    receive_with_model(store, request, config, None).await
}

/// Result of running intake inside the HTTP server, carrying any queued turn or mid-run steer to schedule.
pub(crate) struct Received {
    pub decision: IntakeDecision,
    pub queued_turn: Option<talk::Turn>,
    pub mid_run_steer: Option<talk::steer::NoteSteer>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PassDelivery {
    From(exchange::Exchange),
    Deliver,
    CallerDelivers,
}

impl PassDelivery {
    fn exchange(self) -> Option<exchange::Exchange> {
        match self {
            Self::From(message) => Some(message),
            Self::Deliver | Self::CallerDelivers => None,
        }
    }

    fn matches(self, stored: &store::StoredDecision, agent: &AgentId) -> bool {
        self.exchange() == stored.exchange
            && (stored.exchange.is_none() || stored.decision.agent == agent.as_str())
    }
}

/// Check whether a completed non-`pass` intake decision already exists for `request_key`.
/// `pass` decisions are excluded because `talk.messages` is the source of truth for whether a
/// passed owner-chat turn was actually admitted.
pub(crate) async fn has_completed_non_pass_decision(
    store: &Store,
    agent: &AgentId,
    request_key: &str,
) -> Result<bool, StoreError> {
    store
        .scoped(agent, async |tx| {
            Ok(store::find_by_request_key(tx, request_key)
                .await?
                .is_some_and(|stored| {
                    stored.pending.is_none() && stored.decision.route != Route::Pass
                }))
        })
        .await
}

/// Result of preparing an intake item (validation, pre-check, rules, and optional model call)
/// before acquiring the server's turn-scheduling lock for DB admission.
pub(crate) enum PreparedIntake {
    /// Already decided with no pending cross-agent work and no turn to schedule.
    Done(Box<IntakeDecision>),
    /// Ready to commit (or complete pending cross-agent delivery) under the caller's scheduling lock.
    PendingCommit(Box<PendingCommit>),
}

/// Opaque prepared intake work ready for `commit_prepared`.
pub(crate) struct PendingCommit {
    kind: PendingCommitKind,
    standing_change: Option<StandingChange>,
    daily_preparations: i64,
}

/// An unambiguous owner-device standing reassignment parsed from ordinary chat.
pub(crate) struct StandingChange {
    pub area: String,
    pub scope: String,
    pub agent: String,
}

enum PendingCommitKind {
    RetryCrossAgent(Box<RetryCrossAgent>),
    Write(Box<PreparedWrite>),
}

struct RetryCrossAgent {
    agent: AgentId,
    stored: store::StoredDecision,
    speaker_kind: SpeakerKind,
    outside_source_label: String,
    outside_date: String,
    sender: String,
    text: String,
}

struct PreparedWrite {
    request_key: String,
    agent: AgentId,
    source: Source,
    reply_to: Option<Uuid>,
    owner_turn_id: Option<Uuid>,
    owner_device: bool,
    speaker_kind: SpeakerKind,
    accept_mode: AcceptMode,
    pass_delivery: PassDelivery,
    thread_key: Option<String>,
    reply_target: Option<store::ResolvedReplyTarget>,
    sender: String,
    text: String,
    /// `text` as a record may keep it.
    kept: String,
    outside_source_label: String,
    outside_date: String,
    source_id: Option<String>,
    route: Route,
    decided_by: String,
    target_id: Option<Uuid>,
    reason: String,
    matched_outside_rule: Option<(String, GroundStrength, String)>,
    would_route: Option<Route>,
    title: String,
    work_kind: String,
    work_size: WorkSize,
    work_kit: String,
    todo_agent: Option<String>,
    routed_agent: Option<String>,
    session_payload: Option<String>,
    sender_owner_since_epoch: Option<SystemTime>,
    reply_agent_origin: Option<(Option<Uuid>, Option<String>)>,
    consult_op: Option<talk::consult::ConsultOp>,
}

/// Receive one item through the unified intake pipeline, optionally calling `model` for
/// pre-filtered items that no deterministic rule placed.
pub async fn receive_with_model(
    store: &Store,
    request: &IntakeRequest,
    config: &IntakeConfig,
    model: Option<&Magpie>,
) -> Result<IntakeDecision, IntakeError> {
    match prepare_inner(
        store,
        request,
        config,
        model,
        PassDelivery::Deliver,
        None,
        false,
        None,
    )
    .await?
    {
        PreparedIntake::Done(decision) => Ok(*decision),
        PreparedIntake::PendingCommit(pending) => commit_prepared(store, None, *pending)
            .await
            .map(|received| received.decision),
    }
}

/// Prepare one item for HTTP intake (`POST /api/lina/intake`), running rules and any model
/// classification before the caller acquires its scheduling lock for `commit_prepared`.
pub(crate) async fn prepare_for_http(
    store: &Store,
    request: &IntakeRequest,
    config: &IntakeConfig,
    model: Option<&Magpie>,
) -> Result<PreparedIntake, IntakeError> {
    prepare_inner(
        store,
        request,
        config,
        model,
        PassDelivery::Deliver,
        None,
        false,
        None,
    )
    .await
}

/// Prepare one item from ordinary owner chat (`POST /agents/{agent}/talk`), leaving `pass`
/// delivery to the chat handler so the turn is admitted once with full client input and SSE stream.
/// Any non-`pass` route that admits a turn uses `owner_turn_id` so the stored message id matches
/// the `talk.started` frame returned to the chat client.
pub(crate) async fn prepare_for_owner_chat(
    store: &Store,
    request: &IntakeRequest,
    config: &IntakeConfig,
    model: Option<&Magpie>,
    owner_turn_id: Uuid,
    owner_device: bool,
) -> Result<PreparedIntake, IntakeError> {
    prepare_inner(
        store,
        request,
        config,
        model,
        PassDelivery::CallerDelivers,
        Some(owner_turn_id),
        owner_device,
        None,
    )
    .await
}

#[allow(
    clippy::too_many_arguments,
    reason = "internal intake pipeline passes optional owner turn, device flag, and consultation op alongside request context"
)]
async fn prepare_inner(
    store: &Store,
    request: &IntakeRequest,
    config: &IntakeConfig,
    model: Option<&Magpie>,
    pass_delivery: PassDelivery,
    owner_turn_id: Option<Uuid>,
    owner_device: bool,
    consult_op: Option<talk::consult::ConsultOp>,
) -> Result<PreparedIntake, IntakeError> {
    validate_request(request)?;
    let speaker_kind = request.source.speaker_kind();
    let accept_mode = config.accept_mode_for(request.source);
    let raw_text = effective_text(request);
    let text = redact::stored(raw_text.trim());
    let outside_source_label = request
        .outside
        .as_ref()
        .map(OutsideNotice::source_label)
        .unwrap_or_else(|| request.source.as_str().to_owned());
    let outside_date = request
        .outside
        .as_ref()
        .map(|n| n.when.as_str())
        .unwrap_or("");
    let (agent, routed_note, routed_agent) = if request.agent.trim().is_empty() {
        // Check idempotency before resolving a fresh recipient so retries keep returning the
        // original decision even after the area default or active lead is removed.
        if let Some(mut stored) = store
            .shared(async |tx| store::find_by_request_key(tx, request.request_key.trim()).await)
            .await?
        {
            let existing_agent = AgentId::new(&stored.decision.agent);
            if !pass_delivery.matches(&stored, &existing_agent) {
                return Err(IntakeError::Invalid(
                    "message belongs to another exchange".into(),
                ));
            }
            stored.decision.deduplicated = true;
            if stored.pending.is_some() {
                return Ok(PreparedIntake::PendingCommit(Box::new(PendingCommit {
                    kind: PendingCommitKind::RetryCrossAgent(Box::new(RetryCrossAgent {
                        agent: existing_agent,
                        stored,
                        speaker_kind,
                        outside_source_label,
                        outside_date: outside_date.to_owned(),
                        sender: effective_sender(request),
                        text,
                    })),
                    standing_change: None,
                    daily_preparations: config.daily_preparations,
                })));
            }
            stored.decision.session_payload = session_payload_for(
                stored.decision.route,
                speaker_kind,
                &outside_source_label,
                outside_date,
                &effective_sender(request),
                &text,
            );
            return Ok(PreparedIntake::Done(Box::new(stored.decision)));
        }
        let Some((chosen, note)) = store
            .shared(async |tx| recipient(tx, request, &raw_text).await)
            .await?
        else {
            return Err(IntakeError::Invalid(
                "agent must not be empty when no eligible default or active lead is set".into(),
            ));
        };
        (AgentId::new(&chosen), Some(note), Some(chosen))
    } else {
        (AgentId::new(request.agent.trim()), None, None)
    };

    let sender_owner_since_epoch = if request.source == Source::Agent {
        let sender_id = AgentId::new(request.sender.trim());
        store
            .scoped(&sender_id, async |tx| {
                delivery::sender_owner_since(
                    tx,
                    sender_id.as_str(),
                    agent.as_str(),
                    pass_delivery.exchange().map(|e| e.from),
                    request.reply_to,
                )
                .await
            })
            .await?
    } else {
        None
    };

    // 1. Check idempotency and gather DB context in one scoped read.
    let pre = store
        .scoped(&agent, async |tx| {
            if let Some(mut stored) =
                store::find_by_request_key(tx, request.request_key.trim()).await?
            {
                if !pass_delivery.matches(&stored, &agent) {
                    return Ok(PreCheck::WrongExchange);
                }
                stored.decision.deduplicated = true;
                return Ok(if stored.pending.is_some() {
                    PreCheck::Pending(Box::new(stored))
                } else {
                    PreCheck::Existing(Box::new(stored.decision))
                });
            }
            if !store::agent_on_roster(tx, agent.as_str()).await? {
                return Ok(PreCheck::UnknownAgent);
            }
            let thread_key = effective_thread_key(request);
            let open_thread_goal = match thread_key.as_deref() {
                Some(key) => store::find_open_thread_goal(tx, key).await?,
                None => None,
            };
            let reply_target = match request.reply_to {
                Some(reply_id) => store::resolve_reply_target(tx, reply_id).await?,
                None => None,
            };
            let sender = effective_sender(request);
            let reply_agent_origin = if request.source == Source::Agent
                && !matches!(pass_delivery, PassDelivery::From(_))
                && reply_target.is_none()
                && let Some(reply_id) = request.reply_to
            {
                match store::find_agent_decision_context(tx, reply_id).await? {
                    Some((prior_target, prior_sender, prior_conv, prior_thread))
                        if prior_target == sender && prior_sender == agent.as_str() =>
                    {
                        Some((prior_conv, prior_thread))
                    }
                    _ => None,
                }
            } else {
                None
            };
            let sender_on_roster = store::sender_on_roster(tx, request.source, &sender).await?;
            let text = effective_text(request);
            let explicit_valid = match rules::extract_explicit_target(&text) {
                Some(target) if store::entity_exists(tx, target).await? => Some(target),
                _ => None,
            };
            let live_model = match model {
                Some(_) => eligible_model(tx, request.source, config).await?,
                None => None,
            };
            let open_goals = if live_model.is_some() {
                store::list_open_goals(tx, &agent, model::MAX_OPEN_GOAL_CANDIDATES).await?
            } else {
                Vec::new()
            };
            let areas = responsibilities::list_areas(tx).await?;
            let known_agents = responsibilities::served_agents(tx).await?;
            Ok(PreCheck::Ready(Box::new(PreContext {
                thread_key,
                open_thread_goal,
                reply_target,
                reply_agent_origin,
                sender,
                sender_on_roster,
                explicit_valid,
                live_model,
                open_goals,
                areas,
                known_agents,
            })))
        })
        .await?;

    let ctx = match pre {
        PreCheck::Existing(mut existing) => {
            existing.session_payload = session_payload_for(
                existing.route,
                speaker_kind,
                &outside_source_label,
                outside_date,
                &effective_sender(request),
                &text,
            );
            return Ok(PreparedIntake::Done(existing));
        }
        PreCheck::Pending(stored) => {
            return Ok(PreparedIntake::PendingCommit(Box::new(PendingCommit {
                kind: PendingCommitKind::RetryCrossAgent(Box::new(RetryCrossAgent {
                    agent,
                    stored: *stored,
                    speaker_kind,
                    outside_source_label,
                    outside_date: outside_date.to_owned(),
                    sender: effective_sender(request),
                    text,
                })),
                standing_change: None,
                daily_preparations: config.daily_preparations,
            })));
        }
        PreCheck::WrongExchange => {
            return Err(IntakeError::Invalid(
                "message belongs to another exchange".into(),
            ));
        }
        PreCheck::UnknownAgent => return Err(IntakeError::UnknownAgent(agent.as_str().to_owned())),
        PreCheck::Ready(ctx) => *ctx,
    };

    let is_bot = request.is_bot || request.outside.as_ref().is_some_and(|n| n.is_bot);

    // 2. Evaluate deterministic rules first (zero model calls).
    let mut rule_outcome = match consult_op.as_ref() {
        Some(talk::consult::ConsultOp::Open { .. } | talk::consult::ConsultOp::Revise { .. }) => {
            RuleOutcome::Decided {
                route: Route::Pass,
                decided_by: "rule:consult_request".into(),
                target_id: None,
                reason: "read-only consultation request".into(),
                matched_outside_rule: None,
                kind: None,
                size: None,
            }
        }
        Some(talk::consult::ConsultOp::FollowUp { .. }) => RuleOutcome::Decided {
            route: Route::Pass,
            decided_by: "rule:consult_followup".into(),
            target_id: None,
            reason: "follow-up within open consultation".into(),
            matched_outside_rule: None,
            kind: None,
            size: None,
        },
        Some(talk::consult::ConsultOp::Answer { .. }) => RuleOutcome::Decided {
            route: Route::Pass,
            decided_by: "rule:agent_answer".into(),
            target_id: None,
            reason: "reply to an agent question".into(),
            matched_outside_rule: None,
            kind: None,
            size: None,
        },
        None if (matches!(pass_delivery, PassDelivery::From(_)) && request.reply_to.is_some())
            || ctx.reply_agent_origin.is_some() =>
        {
            RuleOutcome::Decided {
                route: Route::Pass,
                decided_by: "rule:agent_answer".into(),
                target_id: None,
                reason: "reply to an agent question".into(),
                matched_outside_rule: None,
                kind: None,
                size: None,
            }
        }
        None => rules::evaluate_rules(
            request.source,
            &text,
            request.outside.as_ref(),
            ctx.reply_target.map(|r| (r.target_id, r.target_kind)),
            ctx.open_thread_goal,
            config,
        ),
    };

    // Verify explicit goal/todo IDs actually exist in the store; if not, do not falsely attach.
    if let RuleOutcome::Decided {
        ref decided_by,
        target_id: Some(_),
        ..
    } = rule_outcome
        && (decided_by == "rule:explicit_goal_id" || decided_by == "rule:explicit_todo_id")
        && ctx.explicit_valid.is_none()
    {
        rule_outcome = RuleOutcome::NeedsModel;
    }

    // 3. Determine route, deciding authority, work plan, and matched outside rule.
    let (
        mut route,
        mut decided_by,
        mut target_id,
        mut reason,
        matched_outside_rule,
        kind_hint,
        size_hint,
    ) = match rule_outcome {
        RuleOutcome::Decided {
            route,
            decided_by,
            target_id,
            reason,
            matched_outside_rule,
            kind,
            size,
        } => (
            route,
            decided_by,
            target_id,
            reason,
            matched_outside_rule,
            kind.or_else(|| request.kind.clone()),
            size.or(request.size),
        ),
        RuleOutcome::NeedsModel => {
            let classifier = model.zip(ctx.live_model.as_deref()).filter(|_| {
                rules::passes_model_prefilter(request.source, ctx.sender_on_roster, is_bot, config)
            });
            if let Some((magpie, model_name)) = classifier {
                match model::classify(
                    magpie,
                    &model::ClassifyInput {
                        agent: &agent,
                        model_name,
                        effort: &config.reasoning_effort,
                        request_key: request.request_key.trim(),
                        source: request.source,
                        sender: &ctx.sender,
                        text: &text,
                        open_goals: &ctx.open_goals,
                    },
                )
                .await
                {
                    Some(m) => (
                        m.route,
                        format!("model:{}", m.model_name),
                        m.target_id,
                        m.reason,
                        None,
                        m.kind.or_else(|| request.kind.clone()),
                        m.size.or(request.size),
                    ),
                    None => (
                        Route::Pass,
                        "rule:model_fallback_pass".to_owned(),
                        None,
                        "model returned no valid decision; passed through".to_owned(),
                        None,
                        request.kind.clone(),
                        request.size,
                    ),
                }
            } else {
                let by = if is_bot || (request.source != Source::Owner && !ctx.sender_on_roster) {
                    "rule:prefilter_pass"
                } else {
                    "rule:no_model_pass"
                };
                (
                    Route::Pass,
                    by.to_owned(),
                    None,
                    "no rule placed item and model not called; passed through".to_owned(),
                    None,
                    request.kind.clone(),
                    request.size,
                )
            }
        }
    };

    // 4. Enforce per-source accept_mode (`off`, `observe`, `auto`).
    // Owner's own words ALWAYS work in every mode (`accept_mode_for(Owner) == Auto`).
    let mut would_route: Option<Route> = None;
    if request.source != Source::Owner {
        match accept_mode {
            AcceptMode::Off => {
                if route != Route::Aside {
                    would_route = Some(route);
                    route = Route::Aside;
                    decided_by = "rule:accept_mode_off".to_owned();
                    target_id = None;
                    reason = format!("source {} accept_mode is off", request.source.as_str());
                }
            }
            AcceptMode::Observe => {
                if route.opens_work() {
                    would_route = Some(route);
                    let prior_reason = reason.clone();
                    route = Route::Observe;
                    decided_by = "rule:observe_only".to_owned();
                    target_id = None;
                    reason = format!(
                        "would open {}: {prior_reason}",
                        would_route.unwrap().as_str()
                    );
                }
            }
            AcceptMode::Auto => {}
        }
    }

    // The person's word on what LINA may keep needs an agent; a record would only repeat it (lina#2323).
    if request.source == Source::Owner
        && !matches!(route, Route::Pass | Route::AttachGoal)
        && exclusion::changes(&text)
    {
        would_route = Some(route);
        route = Route::Pass;
        decided_by = "rule:exclusion_request".to_owned();
        target_id = None;
        reason = "changes what may be kept".to_owned();
    }
    let (kept, kept_reason) = store
        .scoped(&agent, async |tx| {
            Ok((
                exclusion::without(tx, &text, None).await?,
                exclusion::without(tx, &reason, Some(&text)).await?,
            ))
        })
        .await?;
    reason = kept_reason;

    // Work opens under the item's first line. A line made only of bucket words would title a goal that gathers
    // unrelated work (lina#67), so the item goes to the session, which opens a goal for each piece of work in it.
    let title = summarize_title(&kept);
    if route.opens_work()
        && let Err(bucket) = GoalTitle::parse(&title)
    {
        would_route = Some(route);
        route = Route::Pass;
        decided_by = "rule:catch_all_title".to_owned();
        target_id = None;
        reason = bucket.to_string();
    }

    // Only a turn uses an excluded detail, and it erases its own message when it ends.
    let text = if matches!(route, Route::Pass | Route::AttachGoal) {
        text
    } else {
        kept.clone()
    };

    let (work_kind, work_size, work_kit) =
        rules::select_work_plan(&text, kind_hint.as_deref(), size_hint, config);
    let todo_agent = if route == Route::OwnerTodo {
        store
            .shared(async |tx| responsibilities::resolve_area_default(tx, &text, None).await)
            .await?
            .map(|(resp_agent, _)| resp_agent)
            .or_else(|| rules::domain_todo_agent(&text, config))
    } else {
        None
    };
    let standing_change = if owner_device
        && request.source == Source::Owner
        && pass_delivery == PassDelivery::CallerDelivers
        && route == Route::Pass
    {
        match responsibilities::classify_standing_request(
            &text,
            &ctx.areas,
            agent.as_str(),
            &ctx.known_agents,
        ) {
            OwnerIntent::SetStandingDefault { area, scope } => Some(StandingChange {
                area,
                scope,
                agent: agent.as_str().to_owned(),
            }),
            OwnerIntent::OneOff | OwnerIntent::Unclear => None,
        }
    } else {
        None
    };
    if let Some(note) = routed_note.as_deref() {
        reason = if reason.is_empty() {
            note.to_owned()
        } else {
            format!("{reason}; {note}")
        };
    }
    let source_id = request
        .outside
        .as_ref()
        .map(|n| n.source_id.trim().to_owned());
    let session_payload = session_payload_for(
        route,
        speaker_kind,
        &outside_source_label,
        outside_date,
        &ctx.sender,
        &text,
    );

    Ok(PreparedIntake::PendingCommit(Box::new(PendingCommit {
        kind: PendingCommitKind::Write(Box::new(PreparedWrite {
            request_key: request.request_key.trim().to_owned(),
            agent,
            source: request.source,
            reply_to: request.reply_to,
            owner_turn_id,
            owner_device,
            speaker_kind,
            accept_mode,
            pass_delivery,
            thread_key: ctx.thread_key,
            reply_target: ctx.reply_target,
            sender: ctx.sender,
            text,
            kept,
            outside_source_label,
            outside_date: outside_date.to_owned(),
            source_id,
            route,
            decided_by,
            target_id,
            reason,
            matched_outside_rule,
            would_route,
            title,
            work_kind,
            work_size,
            work_kit,
            todo_agent,
            routed_agent,
            session_payload,
            sender_owner_since_epoch,
            reply_agent_origin: ctx.reply_agent_origin,
            consult_op,
        })),
        standing_change,
        daily_preparations: config.daily_preparations,
    })))
}

/// Who an item that names no agent goes to, and why. The person's words that answer an item or follow a goal's thread
/// go to the agent that keeps it, so a change of lead never moves them (lina#1634); words that open with a served
/// agent's name go to that agent. A name that opens a reply, or words on an open goal's thread, can be the answer itself
/// and calls nobody; on an ended goal's thread it does. Everything else goes to its area's default, else to the lead.
async fn recipient(
    tx: &Transaction<'_>,
    request: &IntakeRequest,
    text: &str,
) -> Result<Option<(String, String)>, StoreError> {
    if request.source == Source::Owner {
        let served = responsibilities::served_agents(tx).await?;
        let named = responsibilities::named_agent(text, &served);
        let mut item = None;
        if let Some(reply_to) = request.reply_to {
            item = store::resolve_reply_target(tx, reply_to)
                .await?
                .map(|target| target.question_item.unwrap_or(target.target_id));
        }
        let replied = item.is_some();
        if !replied && let Some(key) = effective_thread_key(request) {
            item = store::find_thread_goal(tx, &key).await?;
        }
        if let Some(item) = item
            && let Some(place) = goals::session::item_place(tx, item).await?
            && (replied || named.is_none() || place.goal_state.as_deref() == Some("open"))
        {
            let keeper = place.agent.as_str().to_owned();
            let note = format!("routed to {keeper}, which keeps {item}");
            return Ok(Some((keeper, note)));
        }
        if let Some(named) = named {
            return Ok(Some((named.to_owned(), format!("{named} was named"))));
        }
    }
    let resolved = responsibilities::resolve_for_text(tx, text, None).await?;
    let Some(chosen) = resolved.agent_id else {
        return Ok(None);
    };
    let note = match (resolved.by, resolved.area) {
        (ResolvedBy::AreaDefault, Some(area)) => {
            format!("routed to {chosen} (responsibility:{area})")
        }
        (_, Some(area)) => {
            format!("no eligible specialist for {area}; routed to active lead {chosen}")
        }
        (_, None) => format!("routed to active lead {chosen}"),
    };
    Ok(Some((chosen, note)))
}

/// Who prepares a to-do no area or domain rule places: the agent the person chose for their to-dos, `operations`, the
/// agent that keeps the person's own things, the lead, and last the agent that was told.
async fn default_todo_agent(tx: &Transaction<'_>, told: &AgentId) -> Result<String, StoreError> {
    let person = goals::person(tx).await?;
    if let Some(chosen) = person.todo_agent.as_deref()
        && goals::agent_served(tx, &AgentId::new(chosen)).await?
    {
        return Ok(chosen.to_owned());
    }
    if store::agent_on_roster(tx, DEFAULT_OWNER_TODO_AGENT).await? {
        return Ok(DEFAULT_OWNER_TODO_AGENT.to_owned());
    }
    if let Some(keeper) = person.keeper()
        && goals::agent_served(tx, &AgentId::new(keeper)).await?
    {
        return Ok(keeper.to_owned());
    }
    Ok(responsibilities::active_lead(tx)
        .await?
        .unwrap_or_else(|| told.as_str().to_owned()))
}

/// Commit a prepared intake decision (or recover pending cross-agent delivery) and return any
/// newly admitted turn for the caller to schedule.
pub(crate) async fn commit_prepared(
    store: &Store,
    owner_store: Option<&OwnerStore>,
    pending: PendingCommit,
) -> Result<Received, IntakeError> {
    commit_prepared_with_steers(store, owner_store, pending, false).await
}

/// Commit a prepared intake decision. When `defer_mid_run_steer` is true (HTTP server path),
/// a `reply_to` joining a running turn returns `Received::mid_run_steer` for `app.services.steers`
/// instead of inserting the note row without waking the live engine.
pub(crate) async fn commit_prepared_with_steers(
    store: &Store,
    owner_store: Option<&OwnerStore>,
    pending: PendingCommit,
    defer_mid_run_steer: bool,
) -> Result<Received, IntakeError> {
    let standing_change = pending.standing_change;
    let daily_preparations = pending.daily_preparations;
    let write = match pending.kind {
        PendingCommitKind::Write(write) => *write,
        PendingCommitKind::RetryCrossAgent(retry) => {
            let RetryCrossAgent {
                agent,
                mut stored,
                speaker_kind,
                outside_source_label,
                outside_date,
                sender,
                text,
            } = *retry;
            let queued_turn = if let Some(pending) = stored.pending.take() {
                Box::pin(complete_pending_cross_agent(
                    store,
                    &agent,
                    &mut stored.decision,
                    pending,
                    daily_preparations,
                ))
                .await?
            } else {
                None
            };
            stored.decision.session_payload = session_payload_for(
                stored.decision.route,
                speaker_kind,
                &outside_source_label,
                &outside_date,
                &sender,
                &text,
            );
            return Ok(Received {
                decision: stored.decision,
                queued_turn,
                mid_run_steer: None,
            });
        }
    };
    let mut owner_client = match (standing_change.as_ref(), owner_store) {
        (Some(_), Some(owner)) => Some(owner.client().await?),
        (Some(_), None) => {
            return Err(IntakeError::Invalid(
                "standing reassignment requires owner store".into(),
            ));
        }
        (None, _) => None,
    };
    let PreparedWrite {
        request_key,
        agent,
        source,
        reply_to,
        owner_turn_id,
        owner_device,
        speaker_kind,
        accept_mode,
        pass_delivery,
        thread_key,
        reply_target,
        sender,
        text,
        kept,
        outside_source_label,
        outside_date,
        source_id,
        mut route,
        mut decided_by,
        mut target_id,
        mut reason,
        matched_outside_rule,
        mut would_route,
        title,
        work_kind,
        work_size,
        work_kit,
        todo_agent,
        routed_agent,
        mut session_payload,
        sender_owner_since_epoch,
        reply_agent_origin,
        consult_op,
    } = write;

    // 5. Commit side effects and the intake decision record.
    let mut assigned_agent: Option<String> = routed_agent;
    let mut target_kind: Option<String> = None;
    let mut linked_goal_id: Option<Uuid> = None;
    let mut delivered_to_owned_goal = false;

    let (mut stored, mut queued_turn, mid_run_steer) = store
        .scoped(&agent, async |tx| {
            let key = request_key.as_str();
            store::lock_request_key(tx, key).await?;
            // Re-check idempotency inside the serialized write transaction.
            if let Some(mut existing) = store::find_by_request_key(tx, key).await? {
                if !pass_delivery.matches(&existing, &agent) {
                    return Ok(Err(IntakeError::Invalid("message belongs to another exchange".into())));
                }
                existing.decision.deduplicated = true;
                return Ok(Ok((existing, None, None)));
            }
            // The lock of the events comes before the conversation's row, the order the goal driver keeps: the other
            // way round deadlocks with a goal's end told in the same conversation (lina#1726).
            tx.execute(events::LOCK, &[]).await?;

            // For agent replies on the exchange path, serialize against competing replies first
            // so a losing reply never writes a second agent-chat message or delivery row.
            let mut reply_dest_conv: Option<Uuid> = None;
            if let Some(op) = consult_op.as_ref() {
                match talk::consult::validate_op_in_tx(tx, op, &sender, agent.as_str()).await? {
                    Ok(Some(conv)) => reply_dest_conv = Some(conv),
                    Ok(None) => {}
                    Err(block) => {
                        return Ok(Err(IntakeError::Invalid(block.message().into())));
                    }
                }
            }
            if source == Source::Agent
                && let Some(question) = pass_delivery.exchange().and_then(|e| e.answer_to)
            {
                match exchange::destination(tx, question, &agent, &sender).await? {
                    exchange::Destination::Original(conv) => reply_dest_conv = Some(conv),
                    exchange::Destination::Answered(existing) => {
                        return Ok(Ok((*existing, None, None)));
                    }
                    exchange::Destination::Obsolete(block) => {
                        return Ok(Err(IntakeError::Invalid(block.message().into())));
                    }
                    exchange::Destination::Unknown => {
                        return Ok(Err(IntakeError::Invalid("unknown agent question".into())));
                    }
                }
            } else if source == Source::Agent
                && let Some((origin_opt, origin_thread)) = reply_agent_origin
            {
                if let Some(question) = reply_to {
                    store::lock_decision(tx, question).await?;
                    match exchange::check_reply_destination(
                        tx,
                        question,
                        origin_thread.as_deref(),
                        origin_opt,
                        &agent,
                    )
                    .await?
                    {
                        exchange::Destination::Original(conv) => reply_dest_conv = Some(conv),
                        exchange::Destination::Answered(existing) => {
                            return Ok(Ok((*existing, None, None)));
                        }
                        exchange::Destination::Obsolete(block) => {
                            return Ok(Err(IntakeError::Invalid(block.message().into())));
                        }
                        exchange::Destination::Unknown => reply_dest_conv = origin_opt,
                    }
                } else {
                    reply_dest_conv = origin_opt;
                }
            }

            // For agent-to-agent messages, store once on the target's agent-to-agent chat and
            // check the 3-round-trip thread loop limit before executing any route side effect.
            let agent_meta = if source == Source::Agent {
                let agent_chat_conv = talk::agent_chat_conversation(tx, &agent).await?;
                let agent_chat_uid = delivery::agent_chat_message_uid(agent.as_str(), key);
                let quoted_text = rules::quote_for_session(
                    SpeakerKind::Agent,
                    &outside_source_label,
                    &outside_date,
                    &sender,
                    &text,
                );
                let chat_native = serde_json::json!({
                    "a2a": {
                        "message_id": key,
                        "sender": sender,
                        "from_conversation": pass_delivery.exchange().map(|e| e.from),
                        "reply_to": reply_to,
                        "thread_key": thread_key,
                    }
                });
                talk::record_agent_chat_message(
                    tx,
                    &agent,
                    agent_chat_conv,
                    &agent_chat_uid,
                    &quoted_text,
                    &chat_native,
                )
                .await?;
                let mut target_convs_for_reset = Vec::new();
                if let Some(conv) = reply_dest_conv {
                    target_convs_for_reset.push(conv);
                } else if route == Route::Pass {
                    if let Some(row) = talk::agent(tx, &agent).await? {
                        target_convs_for_reset.push(talk::app_conversation(tx, &agent, &row).await?);
                    }
                } else if route == Route::AttachGoal
                    && let Some(goal_uuid) = target_id
                    && let Some((conv, goal_agent)) = store::goal_conversation(tx, goal_uuid).await?
                    && goal_agent == agent.as_str()
                {
                    target_convs_for_reset.push(conv);
                }
                let thread = delivery::inspect_thread(
                    tx,
                    &sender,
                    agent.as_str(),
                    thread_key.as_deref(),
                    reply_to,
                    sender_owner_since_epoch,
                    &target_convs_for_reset,
                )
                .await?;
                Some((agent_chat_conv, agent_chat_uid, quoted_text, thread))
            } else {
                None
            };

            if let Some((agent_chat_conv, ref agent_chat_uid, _, ref thread)) = agent_meta
                && thread.round_trip_count > delivery::MAX_AGENT_ROUND_TRIPS
            {
                let recorded_decision = delivery::decision_label(route, target_id);
                let hold_why = delivery::hold_reason(&sender, agent.as_str());
                would_route = Some(route);
                route = Route::Aside;
                decided_by = "rule:loop_limit".to_owned();
                target_id = None;
                reason = hold_why.clone();
                let timeline_line = rules::format_timeline_line(
                    source,
                    route,
                    &decided_by,
                    None,
                    None,
                    would_route,
                    &reason,
                );
                let sender_tl =
                    delivery::sender_held_timeline_line(&sender, agent.as_str(), key, &hold_why);
                let new = store::NewDecision {
                    exchange: pass_delivery.exchange(),
                    request_key: key,
                    agent: &agent,
                    source,
                    speaker_kind,
                    sender: &sender,
                    source_id: source_id.as_deref(),
                    thread_key: thread_key.as_deref(),
                    route,
                    decided_by: &decided_by,
                    target_kind: None,
                    target_id: None,
                    linked_goal_id: None,
                    assigned_agent: None,
                    work_kind: Some(work_kind.as_str()),
                    work_size: Some(work_size),
                    work_kit: Some(work_kit.as_str()),
                    placement: None,
                    accept_mode,
                    would_route,
                    reason: &reason,
                    timeline_line: &timeline_line,
                    pending_cross_agent: None,
                };
                let (stored, _) = store::insert_decision(tx, &new).await?;
                let root_id = thread
                    .thread_root_decision_id
                    .unwrap_or(stored.decision.decision_id);
                let held = delivery::insert_delivery(
                    tx,
                    &delivery::NewDelivery {
                        decision_id: stored.decision.decision_id,
                        target_agent: agent.as_str(),
                        sender_agent: &sender,
                        message_id: key,
                        sender_conversation: pass_delivery.exchange().map(|e| e.from),
                        agent_chat_conversation: agent_chat_conv,
                        agent_chat_message_uid: agent_chat_uid,
                        target_conversation: None,
                        target_turn_id: None,
                        reply_to_decision_id: thread.reply_to_decision_id,
                        reply_to_delivery_id: thread.reply_to_delivery_id,
                        thread_root_decision_id: root_id,
                        thread_key: thread_key.as_deref(),
                        round_trip_count: thread.round_trip_count,
                        decision: &recorded_decision,
                        decided_by: &decided_by,
                        state: delivery::DeliveryState::Held,
                        filed_target_kind: None,
                        filed_target_id: None,
                        hold_reason: Some(&hold_why),
                        target_timeline_line: &timeline_line,
                        sender_timeline_line: Some(&sender_tl),
                    },
                )
                .await?;
                delivery::append_held_events(tx, held.delivery_id, &sender, agent.as_str()).await?;
                if let Some(tk) = thread_key.as_deref() {
                    talk::consult::mark_exhausted_by_thread(tx, tk, "loop_limit").await?;
                }
                return Ok(Ok((stored, None, None)));
            }

            let (placement, pinned_node_id) =
                if matches!(route, Route::NewGoal | Route::AttachGoal | Route::OwnerTodo) {
                    let (p, node_id) = store::choose_placement(tx, work_size).await?;
                    (Some(p), node_id)
                } else {
                    (None, None)
                };
            let mut pending_cross_agent: Option<store::PendingCrossAgent> = None;
            let mut queued_turn: Option<talk::Turn> = None;
            let mut pending_mid_run: Option<talk::steer::NoteSteer> = None;
            let mut delivery_state = delivery::DeliveryState::Filed;
            let mut delivery_target_conv: Option<Uuid> = None;
            let mut delivery_target_turn: Option<Uuid> = None;
            let mut filed_target_kind: Option<String> = None;
            let mut filed_target_id: Option<Uuid> = None;
            let mut pending_owner_tx = None;

            match route {
                Route::NewGoal => {
                    let Some(taker) = handoff::taker(tx, &agent).await? else {
                        return Ok(Err(IntakeError::UnknownAgent(agent.as_str().to_owned())));
                    };
                    let direction = if speaker_kind == SpeakerKind::Owner {
                        text.clone()
                    } else {
                        rules::quote_for_session(
                            speaker_kind,
                            &outside_source_label,
                            &outside_date,
                            &sender,
                            &text,
                        )
                    };
                    let item = Handed {
                        title: GoalTitle::parse(&title).expect("a catch-all title passes the item"),
                        direction: &direction,
                        purpose: Some(work_kind.as_str()),
                        area: None,
                    };
                    let goal = handoff::hand(tx, &taker, item).await?;
                    goals::goal_set_work_plan(
                        tx,
                        goal,
                        Some(work_kit.as_str()),
                        Some(work_size.as_str()),
                        placement.as_deref(),
                        pinned_node_id,
                    )
                    .await?;
                    target_id = Some(goal.0);
                    target_kind = Some("goal".to_owned());
                    if let Some(key) = thread_key.as_deref() {
                        store::link_thread_goal(tx, key, goal.0, &agent).await?;
                    }
                    if source == Source::Outside
                        && let Some((rule_name, strength, rule_version)) =
                            matched_outside_rule.as_ref()
                    {
                        store::record_goal_grounds(
                            tx,
                            &GoalGrounds {
                                goal_id: goal.0,
                                source: outside_source_label.clone(),
                                sender: sender.clone(),
                                matched_rule: rule_name.clone(),
                                strength: *strength,
                                rule_version: rule_version.clone(),
                                thread_key: thread_key.clone(),
                            },
                        )
                        .await?;
                    }
                }
                Route::AttachGoal => {
                    let mut question_item = reply_target
                        .map(|r| r.question_item)
                        .unwrap_or(reply_to);
                    target_kind = Some(if decided_by == "rule:explicit_todo_id" {
                        question_item = target_id.or(question_item);
                        if let Some(todo_uuid) = target_id
                            && let Some(goal_uuid) = store::todo_goal(tx, todo_uuid).await?
                        {
                            target_id = Some(goal_uuid);
                            "goal".to_owned()
                        } else {
                            "todo".to_owned()
                        }
                    } else if decided_by == "rule:reply_target" {
                        reply_target
                            .map(|r| r.target_kind)
                            .unwrap_or("goal")
                            .to_owned()
                    } else {
                        "goal".to_owned()
                    });
                    if source == Source::Agent {
                        // Agent messages may reach a goal session only when naming a goal the target
                        // agent owns (never another agent's goal, never main session, never approvals).
                        if target_kind.as_deref() == Some("goal")
                            && let Some(goal_uuid) = target_id
                            && let Some((conv, goal_agent)) =
                                store::goal_conversation(tx, goal_uuid).await?
                            && goal_agent == agent.as_str()
                        {
                            if let Some(key) = thread_key.as_deref() {
                                store::link_thread_goal(tx, key, goal_uuid, &agent).await?;
                            }
                            let Some(row) = talk::agent(tx, &agent).await? else {
                                return Ok(Err(IntakeError::UnknownAgent(agent.as_str().to_owned())));
                            };
                            let payload = agent_meta
                                .as_ref()
                                .map(|(_, _, q, _)| q.as_str())
                                .unwrap_or(text.as_str());
                            let is_reply = agent_meta
                                .as_ref()
                                .is_some_and(|(_, _, _, th)| th.is_reply_to_target_question);
                            delivered_to_owned_goal = true;
                            delivery_target_conv = Some(conv);
                            if defer_mid_run_steer
                                && is_reply
                                && let Some(run_turn_id) = talk::running_turn(tx, conv).await?
                            {
                                let note_uid = delivery::agent_note_message_uid(agent.as_str(), key);
                                let note_native = serde_json::json!({
                                    "note": true,
                                    "a2a": { "message_id": key, "sender": sender, "reply_to": reply_to }
                                });
                                pending_mid_run = Some(talk::steer::NoteSteer {
                                    agent: agent.clone(),
                                    conversation: conv,
                                    delivery_id: Uuid::nil(),
                                    uid: note_uid,
                                    content: payload.to_owned(),
                                    native: note_native,
                                });
                                delivery_state = delivery::DeliveryState::DeliveredMidRun;
                                delivery_target_turn = Some(run_turn_id);
                            } else {
                                let active = talk::has_active_turn(tx, conv).await?;
                                let turn = deliver_to_conversation(
                                    tx,
                                    &agent,
                                    &row,
                                    conv,
                                    Uuid::new_v4(),
                                    speaker_kind,
                                    owner_device,
                                    &text,
                                    payload,
                                    question_item,
                                    None,
                                )
                                .await?;
                                delivery_state = if active {
                                    delivery::DeliveryState::QueuedNextTurn
                                } else {
                                    delivery::DeliveryState::WokeSession
                                };
                                delivery_target_turn = Some(turn.id);
                                queued_turn = Some(turn);
                            }
                        } else {
                            delivery_state = delivery::DeliveryState::Filed;
                            filed_target_kind = target_kind.clone();
                            filed_target_id = target_id;
                        }
                    } else {
                        let Some(row) = talk::agent(tx, &agent).await? else {
                            return Ok(Err(IntakeError::UnknownAgent(agent.as_str().to_owned())));
                        };
                        let payload = session_payload.as_deref().unwrap_or(text.as_str());
                        if let Some(goal_uuid) = target_id
                            && target_kind.as_deref() == Some("goal")
                        {
                            if let Some(key) = thread_key.as_deref() {
                                store::link_thread_goal(tx, key, goal_uuid, &agent).await?;
                            }
                            if let Some((conv, goal_agent)) =
                                store::goal_conversation(tx, goal_uuid).await?
                            {
                                if goal_agent == agent.as_str() {
                                    queued_turn = Some(
                                        deliver_to_conversation(
                                            tx,
                                            &agent,
                                            &row,
                                            conv,
                                            owner_turn_id.unwrap_or_else(Uuid::new_v4),
                                            speaker_kind,
                                            owner_device,
                                            &text,
                                            payload,
                                            question_item,
                                            None,
                                        )
                                        .await?,
                                    );
                                } else {
                                    pending_cross_agent =
                                        Some(store::PendingCrossAgent::GoalDelivery {
                                            goal_agent,
                                            conversation_id: conv,
                                            speaker_kind,
                                            owner_text: text.clone(),
                                            quoted_payload: payload.to_owned(),
                                            target_item: question_item,
                                            owner_device,
                                        });
                                }
                            } else {
                                let conv = talk::app_conversation(tx, &agent, &row).await?;
                                queued_turn = Some(
                                    deliver_to_conversation(
                                        tx,
                                        &agent,
                                        &row,
                                        conv,
                                        owner_turn_id.unwrap_or_else(Uuid::new_v4),
                                        speaker_kind,
                                        owner_device,
                                        &text,
                                        payload,
                                        question_item,
                                        talk::pointing(question_item.or(target_id)),
                                    )
                                    .await?,
                                );
                            }
                        } else {
                            let conv = talk::app_conversation(tx, &agent, &row).await?;
                            queued_turn = Some(
                                deliver_to_conversation(
                                    tx,
                                    &agent,
                                    &row,
                                    conv,
                                    owner_turn_id.unwrap_or_else(Uuid::new_v4),
                                    speaker_kind,
                                    owner_device,
                                    &text,
                                    payload,
                                    target_id.or(question_item),
                                    talk::pointing(target_id),
                                )
                                .await?,
                            );
                        }
                    }
                }
                Route::OwnerTodo => {
                    let resolved_agent = match todo_agent {
                        Some(domain) if store::agent_on_roster(tx, &domain).await? => domain,
                        _ => default_todo_agent(tx, &agent).await?,
                    };
                    let once_key = format!("intake:todo:{key}");
                    let new_todo = NewTodo {
                        goal: None,
                        task: None,
                        what: &title,
                        why: &text,
                        recommend: "",
                        material: "",
                        once_key: Some(&once_key),
                        options: &[],
                        due: None,
                        judgement: false,
                        held: false,
                        opened_by: OpenedBy::Person,
                    };
                    if let Some(todo_id) = goals::todo_open(tx, &agent, new_todo).await? {
                        let assignee = AgentId::new(&resolved_agent);
                        let _ = goals::todo_assign(tx, todo_id, &assignee).await?;
                        target_id = Some(todo_id.0);
                        target_kind = Some("todo".to_owned());
                        assigned_agent = Some(resolved_agent.clone());
                        let prep_title = format!("Prepare: {title}");
                        let asked = rules::quote_for_session(
                            speaker_kind,
                            &outside_source_label,
                            &outside_date,
                            &sender,
                            &text,
                        );
                        let prep_direction = format!(
                            "Solo preparation for owner to-do {}: draft, review, and gather material for the request \
                             below. Needs the owner before any send, spend, delete, or publish action.\n\n{asked}",
                            todo_id.0
                        );
                        let outside_grounds = (source == Source::Outside)
                            .then(|| {
                                matched_outside_rule.as_ref().map(
                                    |(rule_name, strength, rule_version)| {
                                        store::PendingOutsideGrounds {
                                            source: outside_source_label.clone(),
                                            sender: sender.clone(),
                                            matched_rule: rule_name.clone(),
                                            strength: *strength,
                                            rule_version: rule_version.clone(),
                                            thread_key: thread_key.clone(),
                                        }
                                    },
                                )
                            })
                            .flatten();
                        if assignee.as_str() == agent.as_str() {
                            let Some(taker) = handoff::taker(tx, &agent).await? else {
                                return Ok(Err(IntakeError::UnknownAgent(
                                    agent.as_str().to_owned(),
                                )));
                            };
                            let work = WorkPlan {
                                kit: Some(work_kit.as_str()),
                                size: Some(work_size.as_str()),
                                placement: placement.as_deref(),
                                node: pinned_node_id,
                            };
                            // Boxed, like the deferred work below: inline they make a commit outgrow a thread's 2 MiB stack.
                            let prep = Box::pin(prepare::start(
                                tx,
                                &taker,
                                todo_id,
                                prep_item(&prep_title, &prep_direction),
                                work,
                                daily_preparations,
                            ))
                            .await?;
                            match prep {
                                Some(prep) => {
                                    if let Some(grounds) = outside_grounds.as_ref() {
                                        store::record_goal_grounds(tx, &grounds.for_goal(prep.0))
                                            .await?;
                                    }
                                }
                                None => reason.push_str(UNPREPARED),
                            }
                            linked_goal_id = prep.map(|goal| goal.0);
                        } else {
                            pending_cross_agent = Some(store::PendingCrossAgent::PrepGoal {
                                assignee: resolved_agent,
                                title: prep_title,
                                direction: prep_direction,
                                work_kit: Some(work_kit.clone()),
                                work_size: Some(work_size.as_str().to_owned()),
                                placement: placement.clone(),
                                pinned_node_id,
                                outside_grounds,
                            });
                        }
                    }
                }
                Route::Idea => {
                    let idea_id = store::insert_idea(
                        tx,
                        &agent,
                        "idea",
                        &title,
                        &text,
                        source,
                        key,
                    )
                    .await?;
                    target_id = Some(idea_id);
                    target_kind = Some("idea".to_owned());
                }
                Route::RoutineProposal => {
                    let spec = rules::parse_routine_proposal(&text);
                    let raw_zone = goals::drive::zone_in_tx(tx, &agent).await?;
                    let zone = if scheduler::cron::next_slot(
                        &spec.cron,
                        &raw_zone,
                        SystemTime::now().into(),
                    )
                    .is_ok()
                    {
                        raw_zone
                    } else {
                        "UTC".to_owned()
                    };
                    let idea_id = store::insert_idea(
                        tx,
                        &agent,
                        "routine_proposal",
                        &spec.check,
                        &text,
                        source,
                        key,
                    )
                    .await?;
                    let routine_name = rules::routine_proposal_name(idea_id, &spec.check);
                    let card_what = format!("Recurring check ({}): {}", spec.cadence, spec.check);
                    let card_why = format!(
                        "Schedule routine on cadence {} ({} {}) for {}. Accept to schedule once, or decline to dismiss.",
                        spec.cadence,
                        spec.cron,
                        zone,
                        agent.as_str()
                    );
                    let material = format!(
                        "Check: {}\nCadence: {}\nCron: {}\nTime zone: {}",
                        spec.check, spec.cadence, spec.cron, zone
                    );
                    let once_key = format!("{ROUTINE_PROPOSAL_ONCE_PREFIX}{idea_id}");
                    let options = [APPROVE.to_owned(), REJECT.to_owned()];
                    let new_todo = NewTodo {
                        goal: None,
                        task: None,
                        what: &card_what,
                        why: &card_why,
                        recommend: "",
                        material: &material,
                        once_key: Some(&once_key),
                        options: &options,
                        due: None,
                        judgement: true,
                        held: false,
                        opened_by: OpenedBy::Agent,
                    };
                    let todo_uuid = match goals::todo_open(tx, &agent, new_todo).await? {
                        Some(todo_id) => {
                            let approval = serde_json::json!({
                                "target": card_what,
                                "data": {
                                    "kind": "routine_proposal",
                                    "idea_id": idea_id,
                                    "name": routine_name,
                                    "check": spec.check,
                                    "cadence": spec.cadence,
                                    "cron": spec.cron,
                                    "zone": zone,
                                    "prompt": text,
                                }
                            });
                            goals::todo_approval(
                                tx,
                                todo_id,
                                floor::ROUTINE_PROPOSAL,
                                &approval,
                            )
                            .await?;
                            todo_id.0
                        }
                        None => store::find_open_todo_by_once_key(tx, &once_key)
                            .await?
                            .unwrap_or(idea_id),
                    };
                    target_id = Some(todo_uuid);
                    target_kind = Some("routine_proposal".to_owned());
                }
                Route::Pass => {
                    let Some(row) = talk::agent(tx, &agent).await? else {
                        return Ok(Err(IntakeError::UnknownAgent(agent.as_str().to_owned())));
                    };
                    if let (Some(change), Some(client)) =
                        (standing_change.as_ref(), owner_client.as_mut())
                    {
                        let owner_tx = client.transaction().await.map_err(StoreError::from)?;
                        let req = responsibilities::SetRequest {
                            area: &change.area,
                            scope: Some(&change.scope),
                            label: None,
                            keywords: None,
                            agent_id: &change.agent,
                            make_default: Some(true),
                        };
                        match responsibilities::assign_rows(&owner_tx, &req).await {
                            Ok(_) => pending_owner_tx = Some((owner_tx, change.agent.as_str())),
                            Err(responsibilities::SetError::Fault(
                                responsibilities::Fault::UnknownAgent(id),
                            )) => return Ok(Err(IntakeError::UnknownAgent(id))),
                            Err(responsibilities::SetError::Fault(fault)) => {
                                return Ok(Err(IntakeError::Invalid(format!(
                                    "{}: {fault}",
                                    fault.field()
                                ))));
                            }
                            Err(responsibilities::SetError::Postgres(error)) => {
                                return Err(error.into());
                            }
                        }
                    }
                    let conv = match reply_dest_conv {
                        Some(conv) => conv,
                        None => talk::app_conversation(tx, &agent, &row).await?,
                    };
                    if pass_delivery != PassDelivery::CallerDelivers {
                        let payload = session_payload.as_deref().unwrap_or(text.as_str());
                        let is_reply = agent_meta
                            .as_ref()
                            .is_some_and(|(_, _, _, th)| th.is_reply_to_target_question);
                        if source == Source::Agent
                            && defer_mid_run_steer
                            && is_reply
                            && let Some(run_turn_id) = talk::running_turn(tx, conv).await?
                        {
                            let note_uid = delivery::agent_note_message_uid(agent.as_str(), key);
                            let note_native = serde_json::json!({
                                "note": true,
                                "a2a": { "message_id": key, "sender": sender, "reply_to": reply_to }
                            });
                            pending_mid_run = Some(talk::steer::NoteSteer {
                                agent: agent.clone(),
                                conversation: conv,
                                delivery_id: Uuid::nil(),
                                uid: note_uid,
                                content: payload.to_owned(),
                                native: note_native,
                            });
                            delivery_state = delivery::DeliveryState::DeliveredMidRun;
                            delivery_target_conv = Some(conv);
                            delivery_target_turn = Some(run_turn_id);
                        } else {
                            let active = if source == Source::Agent {
                                talk::has_active_turn(tx, conv).await?
                            } else {
                                false
                            };
                            let turn = deliver_to_conversation(
                                tx,
                                &agent,
                                &row,
                                conv,
                                Uuid::new_v4(),
                                speaker_kind,
                                owner_device,
                                &text,
                                payload,
                                reply_to,
                                None,
                            )
                            .await?;
                            if source == Source::Agent {
                                delivery_state = if active {
                                    delivery::DeliveryState::QueuedNextTurn
                                } else {
                                    delivery::DeliveryState::WokeSession
                                };
                                delivery_target_conv = Some(conv);
                                delivery_target_turn = Some(turn.id);
                            }
                            queued_turn = Some(turn);
                        }
                    }
                    target_kind = Some("conversation".to_owned());
                    target_id = Some(conv);
                }
                Route::Aside | Route::Observe => {
                    if source == Source::Agent {
                        delivery_state = delivery::DeliveryState::Filed;
                        filed_target_kind = Some("aside".to_owned());
                        filed_target_id = None;
                    }
                }
            }

            if source == Source::Agent
                && delivery_state == delivery::DeliveryState::Filed
                && filed_target_kind.is_none()
            {
                filed_target_kind = target_kind.clone();
                filed_target_id = target_id;
            }

            let timeline_line = rules::format_timeline_line(
                source,
                route,
                &decided_by,
                target_id,
                assigned_agent.as_deref(),
                would_route,
                &reason,
            );
            let new = store::NewDecision {
                exchange: pass_delivery.exchange(),
                request_key: key,
                agent: &agent,
                source,
                speaker_kind,
                sender: &sender,
                source_id: source_id.as_deref(),
                thread_key: thread_key.as_deref(),
                route,
                decided_by: &decided_by,
                target_kind: target_kind.as_deref(),
                target_id,
                linked_goal_id,
                assigned_agent: assigned_agent.as_deref(),
                work_kind: Some(work_kind.as_str()),
                work_size: Some(work_size),
                work_kit: Some(work_kit.as_str()),
                placement: placement.as_deref(),
                accept_mode,
                would_route,
                reason: &reason,
                timeline_line: &timeline_line,
                pending_cross_agent: pending_cross_agent.as_ref(),
            };
            let (stored, deduplicated) = store::insert_decision(tx, &new).await?;
            if source == Source::Owner && !deduplicated {
                let goal_id = linked_goal_id
                    .or_else(|| target_id.filter(|_| target_kind.as_deref() == Some("goal")));
                let next_action = match route {
                    Route::NewGoal | Route::AttachGoal => goal_id.map_or_else(
                        || "open or attach goal from request".to_owned(),
                        |gid| format!("follow goal {gid}"),
                    ),
                    Route::OwnerTodo => target_id.map_or_else(
                        || "follow up owner to-do".to_owned(),
                        |tid| format!("follow up owner to-do {tid}"),
                    ),
                    Route::Pass => "answer owner request".to_owned(),
                    Route::Idea => "review captured idea".to_owned(),
                    Route::Aside => "record aside note".to_owned(),
                    Route::Observe => "review observed request".to_owned(),
                    Route::RoutineProposal => "review routine proposal".to_owned(),
                };
                let conv_id = target_id
                    .filter(|_| target_kind.as_deref() == Some("conversation"))
                    .or(delivery_target_conv);
                let turn_id = owner_turn_id.or_else(|| queued_turn.as_ref().map(|t| t.id));
                let summary = if kept.is_empty() { &title } else { &kept };
                let ledger = goals::ledger::record_owner_request(
                    tx,
                    goals::NewOwnerRequest {
                        request_key: key,
                        agent: &agent,
                        intake_decision_id: Some(stored.decision.decision_id),
                        conversation_id: conv_id,
                        turn_id,
                        owner_message_id: None,
                        summary,
                        next_action: &next_action,
                    },
                )
                .await?;
                if let Some(gid) = goal_id {
                    goals::ledger::link_goal(
                        tx,
                        ledger.ledger_id,
                        GoalId(gid),
                        Some(&format!("follow goal {gid}")),
                    )
                    .await?;
                    if route == Route::NewGoal
                        || (route == Route::OwnerTodo && linked_goal_id.is_some())
                    {
                        goals::ledger::register_initial_goal_request(
                            tx,
                            GoalId(gid),
                            Some(ledger.ledger_id),
                            summary,
                        )
                        .await?;
                    }
                    // `Route::AttachGoal` also carries status questions, acknowledgements, withdrawals,
                    // and corrections; keep it in `goals.request_ledger` (linked to the goal above)
                    // rather than creating an unbound work obligation for every thread message.
                }
            }
            if route == Route::OwnerTodo
                && let Some(goal) = linked_goal_id
            {
                prepare::bind_request(tx, GoalId(goal)).await?;
            }
            if let Some((agent_chat_conv, agent_chat_uid, _, thread)) = agent_meta {
                let recorded_decision = delivery::decision_label(route, target_id);
                let root_id = thread
                    .thread_root_decision_id
                    .unwrap_or(stored.decision.decision_id);
                let deliv = delivery::insert_delivery(
                    tx,
                    &delivery::NewDelivery {
                        decision_id: stored.decision.decision_id,
                        target_agent: agent.as_str(),
                        sender_agent: &sender,
                        message_id: key,
                        sender_conversation: pass_delivery.exchange().map(|e| e.from),
                        agent_chat_conversation: agent_chat_conv,
                        agent_chat_message_uid: &agent_chat_uid,
                        target_conversation: delivery_target_conv,
                        target_turn_id: delivery_target_turn,
                        reply_to_decision_id: thread.reply_to_decision_id,
                        reply_to_delivery_id: thread.reply_to_delivery_id,
                        thread_root_decision_id: root_id,
                        thread_key: thread_key.as_deref(),
                        round_trip_count: thread.round_trip_count,
                        decision: &recorded_decision,
                        decided_by: &decided_by,
                        state: delivery_state,
                        filed_target_kind: filed_target_kind.as_deref(),
                        filed_target_id,
                        hold_reason: None,
                        target_timeline_line: &timeline_line,
                        sender_timeline_line: None,
                    },
                )
                .await?;
                if let Some(ref mut steer) = pending_mid_run {
                    steer.delivery_id = deliv.delivery_id;
                }
                let actually_delivered = matches!(
                    delivery_state,
                    delivery::DeliveryState::DeliveredMidRun
                        | delivery::DeliveryState::QueuedNextTurn
                        | delivery::DeliveryState::WokeSession
                );
                if let Some(question_id) = reply_to
                    && thread.is_reply_to_target_question
                    && actually_delivered
                {
                    delivery::mark_answered(
                        tx,
                        question_id,
                        deliv.delivery_id,
                        stored.decision.decision_id,
                        &text,
                    )
                    .await?;
                    talk::consult::mark_answered_by_question(
                        tx,
                        question_id,
                        deliv.delivery_id,
                        stored.decision.decision_id,
                    )
                    .await?;
                }
                if let Some(op) = consult_op
                    && actually_delivered
                {
                    talk::consult::apply_on_commit(
                        tx,
                        op,
                        stored.decision.decision_id,
                        deliv.delivery_id,
                    )
                    .await?;
                }
            }
            if !deduplicated
                && let Some((owner_tx, changed_agent)) = pending_owner_tx
            {
                tx.execute(
                    "INSERT INTO public.events (source, kind, id) VALUES ('agents', 'responsibilities', $1)",
                    &[&changed_agent],
                )
                .await?;
                owner_tx.commit().await.map_err(StoreError::from)?;
            }
            Ok(Ok((stored, queued_turn, pending_mid_run)))
        })
        .await??;

    // Complete any deferred cross-agent work (on initial run or retry recovery).
    if let Some(pending) = stored.pending.take()
        && let Some(turn) = Box::pin(complete_pending_cross_agent(
            store,
            &agent,
            &mut stored.decision,
            pending,
            daily_preparations,
        ))
        .await?
    {
        queued_turn = Some(turn);
    }

    // 6. Populate session delivery payload only when the route delivers content to a session.
    // `aside` and `observe` never put message body into the main session's next turn.
    if delivered_to_owned_goal {
        session_payload = Some(rules::quote_for_session(
            speaker_kind,
            &outside_source_label,
            &outside_date,
            &sender,
            &text,
        ));
    }
    stored.decision.session_payload = if delivered_to_owned_goal {
        session_payload
    } else {
        session_payload_for(
            stored.decision.route,
            speaker_kind,
            &outside_source_label,
            &outside_date,
            &sender,
            &text,
        )
    };

    Ok(Received {
        decision: stored.decision,
        queued_turn,
        mid_run_steer,
    })
}

fn session_payload_for(
    route: Route,
    speaker_kind: SpeakerKind,
    outside_source_label: &str,
    outside_date: &str,
    sender: &str,
    text: &str,
) -> Option<String> {
    match route {
        Route::Pass => Some(rules::quote_for_session(
            speaker_kind,
            outside_source_label,
            outside_date,
            sender,
            text,
        )),
        Route::AttachGoal if speaker_kind != SpeakerKind::Agent => Some(rules::quote_for_session(
            speaker_kind,
            outside_source_label,
            outside_date,
            sender,
            text,
        )),
        Route::AttachGoal
        | Route::NewGoal
        | Route::OwnerTodo
        | Route::Idea
        | Route::Aside
        | Route::Observe
        | Route::RoutineProposal => None,
    }
}

async fn complete_pending_cross_agent(
    store: &Store,
    agent: &AgentId,
    decision: &mut IntakeDecision,
    pending: store::PendingCrossAgent,
    daily_preparations: i64,
) -> Result<Option<talk::Turn>, IntakeError> {
    match pending {
        store::PendingCrossAgent::PrepGoal {
            assignee,
            title,
            direction,
            work_kit,
            work_size,
            placement,
            pinned_node_id,
            outside_grounds,
        } => {
            let assignee_id = AgentId::new(&assignee);
            let todo = TodoId(
                decision
                    .target_id
                    .expect("an owner to-do decision names its to-do"),
            );
            // The goal, its task and the owner's request are written together, so a retry finds all of them or none.
            let prep = store
                .scoped(&assignee_id, async |tx| {
                    let Some(taker) = handoff::taker(tx, &assignee_id).await? else {
                        return Ok(Err(IntakeError::UnknownAgent(assignee.clone())));
                    };
                    let work = WorkPlan {
                        kit: work_kit.as_deref(),
                        size: work_size.as_deref(),
                        placement: placement.as_deref(),
                        node: pinned_node_id,
                    };
                    let item = prep_item(&title, &direction);
                    let Some(goal) =
                        prepare::start(tx, &taker, todo, item, work, daily_preparations).await?
                    else {
                        return Ok(Ok(None));
                    };
                    if let Some(grounds) = outside_grounds.as_ref() {
                        store::record_goal_grounds(tx, &grounds.for_goal(goal.0)).await?;
                    }
                    if let Some(ledger_id) =
                        goals::ledger::link_goal_for_intake_decision(tx, decision.decision_id, goal)
                            .await?
                    {
                        goals::ledger::register_initial_goal_request(
                            tx,
                            goal,
                            Some(ledger_id),
                            &direction,
                        )
                        .await?;
                    }
                    prepare::bind_request(tx, goal).await?;
                    Ok(Ok(Some(goal.0)))
                })
                .await??;
            let note = if prep.is_none() { UNPREPARED } else { "" };
            store
                .scoped(agent, async |tx| {
                    store::lock_request_key(tx, decision.request_key.trim()).await?;
                    store::complete_cross_agent(tx, decision.decision_id, prep, note).await
                })
                .await?;
            decision.linked_goal_id = prep;
            decision.reason.push_str(note);
            decision.timeline_line.push_str(note);
            Ok(None)
        }
        store::PendingCrossAgent::GoalDelivery {
            goal_agent,
            conversation_id,
            speaker_kind,
            owner_text,
            quoted_payload,
            target_item,
            owner_device,
        } => {
            let goal_agent_id = AgentId::new(&goal_agent);
            let turn_id = decision.decision_id;
            let delivered = store
                .scoped(&goal_agent_id, async |tx| {
                    store::lock_cross_agent(tx, decision.decision_id).await?;
                    if store::turn_exists(tx, turn_id).await? {
                        return Ok(Ok(None));
                    }
                    let Some(row) = talk::agent(tx, &goal_agent_id).await? else {
                        return Ok(Err(IntakeError::UnknownAgent(goal_agent.clone())));
                    };
                    let turn = deliver_to_conversation(
                        tx,
                        &goal_agent_id,
                        &row,
                        conversation_id,
                        turn_id,
                        speaker_kind,
                        owner_device,
                        &owner_text,
                        &quoted_payload,
                        target_item,
                        None,
                    )
                    .await?;
                    Ok(Ok(Some(turn)))
                })
                .await??;
            store
                .scoped(agent, async |tx| {
                    store::lock_request_key(tx, decision.request_key.trim()).await?;
                    store::complete_cross_agent(tx, decision.decision_id, None, "").await
                })
                .await?;
            Ok(delivered)
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "delivers an intake row directly into talk admission with explicit transaction and target fields"
)]
async fn deliver_to_conversation(
    tx: &Transaction<'_>,
    agent: &AgentId,
    row: &tokio_postgres::Row,
    conversation: Uuid,
    turn_id: Uuid,
    speaker_kind: SpeakerKind,
    owner_device: bool,
    owner_text: &str,
    quoted_payload: &str,
    target_item: Option<Uuid>,
    native: Option<serde_json::Value>,
) -> Result<talk::Turn, StoreError> {
    if speaker_kind == SpeakerKind::Owner {
        let mut input = talk::input::Input::from_words(talk::input::Client::Terminal, owner_text);
        input.owner_device = owner_device;
        return talk::admit_owner_turn(
            tx,
            agent,
            row,
            conversation,
            target_item,
            turn_id,
            &input,
            native,
            false,
        )
        .await;
    }
    // Goal turns start fresh, so goal conversations must carry a fresh goal digest.
    match goals::session::of_conversation(tx, conversation).await? {
        Some(goal) => {
            goals::session::admit_note(tx, &goal, row, turn_id, quoted_payload, native).await
        }
        None => {
            talk::queue(
                tx,
                agent,
                row,
                conversation,
                turn_id,
                talk::Said::Core(talk::Opener::Note, quoted_payload),
                native,
            )
            .await
        }
    }
}

/// Check whether an outside-opened goal's recorded grounds still hold against the current config.
pub async fn check_resume_grounds(
    tx: &Transaction<'_>,
    goal_id: GoalId,
    config: &IntakeConfig,
) -> Result<GroundsCheck, StoreError> {
    let Some(grounds) = store::load_goal_grounds(tx, goal_id.0).await? else {
        return Ok(GroundsCheck::NotOutside);
    };
    Ok(validate_grounds(grounds, config))
}

/// Check whether an outside-opened goal's recorded grounds still hold against stored settings.
pub async fn check_stored_resume_grounds(
    tx: &Transaction<'_>,
    goal_id: GoalId,
) -> Result<GroundsCheck, StoreError> {
    let Some(grounds) = store::load_goal_grounds(tx, goal_id.0).await? else {
        return Ok(GroundsCheck::NotOutside);
    };
    let config = load_config(tx).await?;
    Ok(validate_grounds(grounds, &config))
}

fn validate_grounds(grounds: GoalGrounds, config: &IntakeConfig) -> GroundsCheck {
    if config.accept_mode_for(Source::Outside) != AcceptMode::Auto {
        return GroundsCheck::Invalid {
            grounds,
            reason: "outside accept_mode is no longer auto".to_owned(),
        };
    }
    let Some(rule) = config.find_outside_rule(&grounds.matched_rule) else {
        return GroundsCheck::Invalid {
            grounds,
            reason: "matched outside rule was removed".to_owned(),
        };
    };
    if !rule.enabled {
        return GroundsCheck::Invalid {
            grounds,
            reason: format!("matched outside rule {} is disabled", rule.name),
        };
    }
    if rule.version != grounds.rule_version {
        let reason = format!(
            "outside rule {} changed from version {} to {}",
            rule.name, grounds.rule_version, rule.version
        );
        return GroundsCheck::Invalid { grounds, reason };
    }
    if let Some(req_sender) = rule.sender.as_deref()
        && !req_sender.eq_ignore_ascii_case(&grounds.sender)
    {
        let reason = format!(
            "sender {} no longer matches outside rule {}",
            grounds.sender, rule.name
        );
        return GroundsCheck::Invalid { grounds, reason };
    }
    GroundsCheck::Valid(grounds)
}

/// Resume a stopped goal only if any recorded outside grounds still hold.
pub async fn resume_goal(
    tx: &Transaction<'_>,
    goal_id: GoalId,
    config: &IntakeConfig,
) -> Result<bool, IntakeError> {
    if let GroundsCheck::Invalid { reason, .. } = check_resume_grounds(tx, goal_id, config).await? {
        return Err(IntakeError::GroundsInvalid(reason));
    }
    Ok(goals::goal_resume_checked(tx, goal_id).await?)
}

/// List recent intake decisions (optionally filtered to one agent).
pub async fn list_decisions(
    tx: &Transaction<'_>,
    agent: Option<&AgentId>,
    limit: i64,
) -> Result<Vec<IntakeDecision>, StoreError> {
    store::list_decisions(tx, agent, limit).await
}

/// Load recorded grounds for a goal opened from outside, if any.
pub async fn goal_grounds(
    tx: &Transaction<'_>,
    goal_id: GoalId,
) -> Result<Option<GoalGrounds>, StoreError> {
    store::load_goal_grounds(tx, goal_id.0).await
}

/// Read an agent delivery receipt by `delivery_id` or `decision_id`.
pub async fn delivery_status(
    tx: &Transaction<'_>,
    id: Uuid,
) -> Result<Option<AgentDelivery>, StoreError> {
    delivery::find_by_id(tx, id).await
}

/// Admit a core-marked agent note as a queued turn (goal or app session) and retarget its receipt.
pub(crate) async fn admit_note_and_retarget(
    tx: &Transaction<'_>,
    note: &talk::steer::NoteSteer,
) -> Result<Option<talk::Turn>, StoreError> {
    let Some(row) = talk::agent(tx, &note.agent).await? else {
        return Ok(None);
    };
    let turn_id = Uuid::new_v4();
    let turn = match goals::session::of_conversation(tx, note.conversation).await? {
        Some(goal) => {
            goals::session::admit_note(
                tx,
                &goal,
                &row,
                turn_id,
                &note.content,
                Some(note.native.clone()),
            )
            .await?
        }
        None => {
            talk::queue_agent_note_with_uid(
                tx,
                &note.agent,
                &row,
                note.conversation,
                turn_id,
                talk::AgentNote {
                    uid: &note.uid,
                    content: &note.content,
                    native: &note.native,
                },
            )
            .await?
        }
    };
    delivery::retarget_delivery_turn(tx, note.delivery_id, turn_id).await?;
    Ok(Some(turn))
}

/// Replay unread `delivered_mid_run` receipts and reload unread queued/woke agent delivery turns
/// on server startup without creating duplicate messages or turns.
pub async fn recover_pending_deliveries(store: &Store) -> Result<Vec<talk::Turn>, StoreError> {
    let pending = store.shared(delivery::pending_deliveries).await?;
    let mut seen_turns = std::collections::HashSet::new();
    let mut turns = Vec::new();
    for item in pending {
        let agent = AgentId::new(&item.target_agent);
        let recovered = match item.state {
            DeliveryState::DeliveredMidRun => {
                store
                    .scoped(&agent, async |tx| {
                        let note_uid =
                            delivery::agent_note_message_uid(&item.target_agent, &item.message_id);
                        if talk::queries::message_content_by_uid(tx, &note_uid)
                            .await?
                            .is_some()
                        {
                            delivery::mark_delivery_read_by_id(tx, item.delivery_id).await?;
                            return Ok(None);
                        }
                        let Some(content) =
                            talk::queries::message_content_by_uid(tx, &item.agent_chat_message_uid)
                                .await?
                        else {
                            eprintln!(
                                "lina-core: missing agent chat message {} for delivery {}",
                                item.agent_chat_message_uid, item.delivery_id
                            );
                            return Ok(None);
                        };
                        let note = talk::steer::NoteSteer {
                            agent: agent.clone(),
                            conversation: item.target_conversation,
                            delivery_id: item.delivery_id,
                            uid: note_uid,
                            content,
                            native: serde_json::json!({
                                "note": true,
                                "a2a": {
                                    "message_id": item.message_id,
                                    "sender": item.sender_agent,
                                    "reply_to": item.reply_to_decision_id,
                                }
                            }),
                        };
                        admit_note_and_retarget(tx, &note).await
                    })
                    .await?
            }
            DeliveryState::QueuedNextTurn | DeliveryState::WokeSession => {
                let Some(turn_id) = item.target_turn_id else {
                    continue;
                };
                if seen_turns.contains(&turn_id) {
                    continue;
                }
                store
                    .scoped(&agent, async |tx| {
                        talk::queries::queued_turn(tx, &agent, turn_id).await
                    })
                    .await?
            }
            DeliveryState::Filed | DeliveryState::Held => None,
        };
        if let Some(turn) = recovered
            && seen_turns.insert(turn.id)
        {
            turns.push(turn);
        }
    }
    Ok(turns)
}

/// Read an agent delivery receipt by `(target_agent, message_id)`.
pub async fn delivery_status_by_message(
    tx: &Transaction<'_>,
    target_agent: &str,
    message_id: &str,
) -> Result<Option<AgentDelivery>, StoreError> {
    delivery::find_by_message(tx, target_agent, message_id).await
}

fn validate_request(request: &IntakeRequest) -> Result<(), IntakeError> {
    if request.request_key.trim().is_empty() {
        return Err(IntakeError::Invalid("request_key must not be empty".into()));
    }
    match request.source {
        Source::Outside => {
            let Some(outside) = request.outside.as_ref() else {
                return Err(IntakeError::Invalid(
                    "outside source requires fixed schema 'outside' object".into(),
                ));
            };
            outside
                .validate()
                .map_err(|msg| IntakeError::Invalid(msg.into()))?;
        }
        Source::Owner | Source::Agent => {
            if request.text.trim().is_empty() {
                return Err(IntakeError::Invalid("text must not be empty".into()));
            }
        }
    }
    Ok(())
}

/// Settle an intake routine proposal when the owner answers its approval card.
/// Approving schedules the proposed routine once in the keeper's app conversation;
/// declining dismisses the proposal without scheduling anything. Returns `Ok(Err(reason))`
/// when scheduling is refused so the caller can roll back closing the card.
pub(crate) async fn routine_proposal_answered(
    tx: &Transaction<'_>,
    todo: TodoId,
    once_key: &str,
    answer: &str,
) -> Result<Result<(), String>, StoreError> {
    let Some(idea_id) = once_key
        .strip_prefix(ROUTINE_PROPOSAL_ONCE_PREFIX)
        .and_then(|s| Uuid::parse_str(s).ok())
    else {
        return Ok(Ok(()));
    };
    match answer {
        REJECT => {
            let _ = store::set_routine_proposal_state(tx, idea_id, "dismissed").await?;
            Ok(Ok(()))
        }
        APPROVE => {
            let Some(stored) = store::load_routine_proposal_for_answer(tx, idea_id, todo.0).await?
            else {
                return Ok(Ok(()));
            };
            if stored.state != "open" {
                return Ok(Ok(()));
            }
            let fallback = rules::parse_routine_proposal(&stored.body);
            let data = stored
                .approval
                .as_ref()
                .and_then(|v| v.get("data"))
                .filter(|v| v.is_object());
            let str_field = |key: &str| {
                data.and_then(|d| d.get(key))
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            };
            let name = str_field("name")
                .map(str::to_owned)
                .unwrap_or_else(|| rules::routine_proposal_name(idea_id, &fallback.check));
            let cron = str_field("cron")
                .map(str::to_owned)
                .unwrap_or(fallback.cron);
            let zone = match str_field("zone") {
                Some(z) => z.to_owned(),
                None => goals::drive::zone_in_tx(tx, &stored.agent).await?,
            };
            let prompt = str_field("prompt")
                .map(str::to_owned)
                .unwrap_or(stored.body);

            let outcome = crate::store::within(tx, &stored.agent, async || {
                let Some(row) = talk::agent(tx, &stored.agent).await? else {
                    return Ok(Err(format!("no agent {}", stored.agent.as_str())));
                };
                tx.batch_execute("SAVEPOINT routine_proposal_set").await?;
                let conv = talk::app_conversation(tx, &stored.agent, &row).await?;
                let change = RoutineChange {
                    cron: Some(&cron),
                    zone: Some(&zone),
                    prompt: Some(&prompt),
                    check_script: None,
                    condition: None,
                    on: Some(true),
                    ..Default::default()
                };
                match scheduler::routine_set(
                    tx,
                    &stored.agent,
                    conv,
                    &name,
                    change,
                    SystemTime::now().into(),
                )
                .await?
                {
                    Ok(_) => {
                        tx.batch_execute("RELEASE SAVEPOINT routine_proposal_set")
                            .await?;
                        Ok(Ok(()))
                    }
                    Err(err) => {
                        tx.batch_execute("ROLLBACK TO SAVEPOINT routine_proposal_set")
                            .await?;
                        tx.batch_execute("RELEASE SAVEPOINT routine_proposal_set")
                            .await?;
                        Ok(Err(err.to_string()))
                    }
                }
            })
            .await?;

            match outcome {
                Ok(()) => {
                    let _ = store::set_routine_proposal_state(tx, idea_id, "accepted").await?;
                    Ok(Ok(()))
                }
                Err(reason) => Ok(Err(reason)),
            }
        }
        _ => Ok(Ok(())),
    }
}

fn effective_text(request: &IntakeRequest) -> String {
    match request.source {
        Source::Outside => request
            .outside
            .as_ref()
            .map(|n| n.what.clone())
            .unwrap_or_default(),
        Source::Owner | Source::Agent => request.text.clone(),
    }
}

fn effective_sender(request: &IntakeRequest) -> String {
    match request.source {
        Source::Outside => request
            .outside
            .as_ref()
            .map(|n| n.who.trim().to_owned())
            .unwrap_or_default(),
        Source::Owner => {
            if request.sender.trim().is_empty() {
                "owner".to_owned()
            } else {
                request.sender.trim().to_owned()
            }
        }
        Source::Agent => request.sender.trim().to_owned(),
    }
}

fn effective_thread_key(request: &IntakeRequest) -> Option<String> {
    request
        .thread_key
        .as_deref()
        .or_else(|| {
            request
                .outside
                .as_ref()
                .and_then(|n| n.thread_key.as_deref())
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// The goal that prepares an owner to-do. Its title starts with "Prepare:", which names work, so it always parses.
fn prep_item<'a>(title: &'a str, direction: &'a str) -> Handed<'a> {
    Handed {
        title: GoalTitle::parse(title).expect("a prep title names work"),
        direction,
        purpose: Some("todo_prep"),
        area: None,
    }
}

fn summarize_title(text: &str) -> String {
    let first = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("Intake item");
    let clean: String = first.split_whitespace().collect::<Vec<_>>().join(" ");
    match clean.char_indices().nth(120) {
        Some((idx, _)) => format!("{}...", &clean[..idx]),
        None => clean,
    }
}

enum PreCheck {
    WrongExchange,
    Existing(Box<IntakeDecision>),
    Pending(Box<store::StoredDecision>),
    UnknownAgent,
    Ready(Box<PreContext>),
}

struct PreContext {
    thread_key: Option<String>,
    open_thread_goal: Option<Uuid>,
    reply_target: Option<store::ResolvedReplyTarget>,
    reply_agent_origin: Option<(Option<Uuid>, Option<String>)>,
    sender: String,
    sender_on_roster: bool,
    explicit_valid: Option<ExplicitTarget>,
    live_model: Option<String>,
    open_goals: Vec<model::OpenGoalCandidate>,
    areas: Vec<responsibilities::AreaView>,
    known_agents: Vec<responsibilities::ServedAgent>,
}
