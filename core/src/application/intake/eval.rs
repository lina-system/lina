//! Offline evaluation of intake routing rules and candidate models against a labelled JSONL sample (lina#57).
//!
//! Each sample line matches the owner-approved shape:
//! `{"id","source","text","context","expected":{"route","goal","kit","size","agent"}}`.
//! Model evaluation calls the same one-shot, tool-free `model::classify_with_meta` path used in
//! live intake (`Purpose::Intake` in `public.model_calls`). It scores both:
//! - `pipeline:<model>`: rules first, calling the model only on `NeedsModel` items passing prefilter.
//! - `model:<model>`: raw classifier output on every sample item (including `outside`).
//!
//! `accept_mode` `observe`/`off` downgrades are not applied here so predictions are scored directly
//! against the labelled `expected.route`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_postgres::Client;
use uuid::Uuid;

use super::model::{self, ClassifyInput, OpenGoalCandidate};
use super::rules::{
    self, ExplicitTarget, IntakeConfig, OutsideNotice, Route, RuleOutcome, Source, WorkSize,
};
use super::store;
use crate::model::Magpie;
use crate::store::AgentId;

/// Canonical default agent label used when recording `Purpose::Intake` rows during eval runs.
pub const DEFAULT_EVAL_AGENT: &str = "intake-eval";

/// One labelled item from the intake evaluation JSONL sample.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SampleItem {
    pub id: String,
    pub source: Source,
    pub text: String,
    #[serde(default)]
    pub context: SampleContext,
    pub expected: Expected,
}

/// Synthetic routing context supplied alongside a sample item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SampleContext {
    #[serde(default)]
    pub sender: Option<String>,
    #[serde(default = "default_true")]
    pub sender_on_roster: bool,
    #[serde(default)]
    pub is_bot: bool,
    #[serde(default)]
    pub reply_to_kind: Option<String>,
    #[serde(default)]
    pub reply_to_id: Option<Uuid>,
    #[serde(default)]
    pub thread_key: Option<String>,
    #[serde(default)]
    pub thread_goal_id: Option<Uuid>,
    #[serde(default)]
    pub open_goals: Vec<OpenGoal>,
    #[serde(default)]
    pub open_todos: Vec<OpenTodo>,
    #[serde(default)]
    pub outside: Option<OutsideContext>,
}

impl Default for SampleContext {
    fn default() -> Self {
        Self {
            sender: None,
            sender_on_roster: true,
            is_bot: false,
            reply_to_kind: None,
            reply_to_id: None,
            thread_key: None,
            thread_goal_id: None,
            open_goals: Vec::new(),
            open_todos: Vec::new(),
            outside: None,
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenGoal {
    pub goal_id: Uuid,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenTodo {
    pub todo_id: Uuid,
    pub title: String,
}

/// Fixed-schema outside notice metadata stored in `context.outside`.
/// `what` defaults to the item's `text` when omitted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutsideContext {
    pub who: String,
    pub when: String,
    #[serde(default)]
    pub what: Option<String>,
    pub source_id: String,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub thread_key: Option<String>,
    #[serde(default)]
    pub is_bot: bool,
}

/// Ground-truth label assigned by the owner or a reviewer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expected {
    #[serde(
        deserialize_with = "deserialize_eval_route",
        serialize_with = "serialize_eval_route"
    )]
    pub route: Route,
    #[serde(default)]
    pub goal: Option<Uuid>,
    #[serde(default)]
    pub kit: Option<String>,
    #[serde(default)]
    pub size: Option<WorkSize>,
    #[serde(default)]
    pub agent: Option<String>,
}

fn parse_eval_route(raw: &str) -> Option<Route> {
    match raw.trim() {
        "attach" => Some(Route::AttachGoal),
        other => Route::parse(other),
    }
}

/// Canonical route string for eval reports (`attach` matches issue #57's sample schema).
pub fn route_label(route: Route) -> &'static str {
    match route {
        Route::AttachGoal => "attach",
        other => other.as_str(),
    }
}

fn deserialize_eval_route<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Route, D::Error> {
    let raw = String::deserialize(d)?;
    parse_eval_route(&raw).ok_or_else(|| serde::de::Error::custom(format!("unknown route '{raw}'")))
}

fn serialize_eval_route<S: serde::Serializer>(route: &Route, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(route_label(*route))
}

#[derive(Debug, thiserror::Error)]
pub enum EvalError {
    #[error("could not read {path}: {source}")]
    Read {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("could not write {path}: {source}")]
    Write {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("sample line {line}: {message}")]
    Sample { line: usize, message: String },
    #[error("could not serialize report: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid report {path}: {source}")]
    Report {
        path: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("the report compares no model with the rules")]
    NoCandidate,
    #[error(transparent)]
    Postgres(#[from] tokio_postgres::Error),
}

/// Load and validate a JSONL sample file from disk.
pub fn load_sample(path: &Path) -> Result<Vec<SampleItem>, EvalError> {
    let raw = fs::read_to_string(path).map_err(|source| EvalError::Read {
        path: path.display().to_string(),
        source,
    })?;
    parse_sample(&raw)
}

/// Parse and validate JSONL sample text.
pub fn parse_sample(raw: &str) -> Result<Vec<SampleItem>, EvalError> {
    let mut items = Vec::new();
    let mut seen_ids = BTreeSet::new();
    for (idx, line) in raw.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let item: SampleItem = serde_json::from_str(trimmed).map_err(|e| EvalError::Sample {
            line: line_no,
            message: e.to_string(),
        })?;
        if item.id.trim().is_empty() {
            return Err(EvalError::Sample {
                line: line_no,
                message: "item id must not be empty".to_owned(),
            });
        }
        if !seen_ids.insert(item.id.clone()) {
            return Err(EvalError::Sample {
                line: line_no,
                message: format!("duplicate item id '{}'", item.id),
            });
        }
        if item.text.trim().is_empty() {
            return Err(EvalError::Sample {
                line: line_no,
                message: "item text must not be empty".to_owned(),
            });
        }
        if let Some(kind) = item.context.reply_to_kind.as_deref()
            && !matches!(kind, "goal" | "todo" | "notice")
        {
            return Err(EvalError::Sample {
                line: line_no,
                message: format!("invalid reply_to_kind '{kind}'"),
            });
        }
        if item.source == Source::Outside {
            let notice = outside_notice(&item).ok_or_else(|| EvalError::Sample {
                line: line_no,
                message: "outside item requires context.outside".to_owned(),
            })?;
            notice.validate().map_err(|msg| EvalError::Sample {
                line: line_no,
                message: msg.to_owned(),
            })?;
        }
        if let Some(agent) = item.expected.agent.as_deref()
            && agent.trim().is_empty()
        {
            return Err(EvalError::Sample {
                line: line_no,
                message: "expected.agent must not be blank".to_owned(),
            });
        }
        items.push(item);
    }
    if items.is_empty() {
        return Err(EvalError::Sample {
            line: 1,
            message: "sample file contains no items".to_owned(),
        });
    }
    Ok(items)
}

fn outside_notice(item: &SampleItem) -> Option<OutsideNotice> {
    let ctx = item.context.outside.as_ref()?;
    Some(OutsideNotice {
        who: ctx.who.clone(),
        when: ctx.when.clone(),
        what: ctx.what.clone().unwrap_or_else(|| item.text.clone()),
        source_id: ctx.source_id.clone(),
        channel: ctx.channel.clone(),
        thread_key: ctx
            .thread_key
            .clone()
            .or_else(|| item.context.thread_key.clone()),
        is_bot: ctx.is_bot || item.context.is_bot,
    })
}

fn effective_text<'a>(item: &'a SampleItem, outside: Option<&'a OutsideNotice>) -> &'a str {
    if item.source == Source::Outside
        && let Some(notice) = outside
    {
        return notice.what.as_str();
    }
    item.text.as_str()
}

fn effective_sender(item: &SampleItem, outside: Option<&OutsideNotice>) -> String {
    if item.source == Source::Outside
        && let Some(notice) = outside
    {
        return notice.who.trim().to_owned();
    }
    if let Some(sender) = item.context.sender.as_deref()
        && !sender.trim().is_empty()
    {
        return sender.trim().to_owned();
    }
    match item.source {
        Source::Owner => "owner".to_owned(),
        Source::Agent => "agent".to_owned(),
        Source::Outside => String::new(),
    }
}

fn reply_target(item: &SampleItem) -> Option<(Uuid, &'static str)> {
    let id = item.context.reply_to_id?;
    let kind = match item.context.reply_to_kind.as_deref()? {
        "goal" => "goal",
        "todo" => "todo",
        "notice" => "notice",
        _ => return None,
    };
    Some((id, kind))
}

fn explicit_target_exists(item: &SampleItem, text: &str) -> bool {
    match rules::extract_explicit_target(text) {
        Some(ExplicitTarget::Goal(id)) => item.context.open_goals.iter().any(|g| g.goal_id == id),
        Some(ExplicitTarget::Todo(id)) => item.context.open_todos.iter().any(|t| t.todo_id == id),
        None => false,
    }
}

fn rule_outcome_for(
    item: &SampleItem,
    text: &str,
    outside: Option<&OutsideNotice>,
    config: &IntakeConfig,
) -> RuleOutcome {
    let mut outcome = rules::evaluate_rules(
        item.source,
        text,
        outside,
        reply_target(item),
        item.context.thread_goal_id,
        config,
    );
    if let RuleOutcome::Decided {
        ref decided_by,
        target_id: Some(_),
        ..
    } = outcome
        && (decided_by == "rule:explicit_goal_id" || decided_by == "rule:explicit_todo_id")
        && !explicit_target_exists(item, text)
    {
        outcome = RuleOutcome::NeedsModel;
    }
    outcome
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prediction {
    #[serde(
        serialize_with = "serialize_eval_route",
        deserialize_with = "deserialize_eval_route"
    )]
    pub route: Route,
    pub decided_by: String,
    pub goal: Option<Uuid>,
    pub kind: String,
    pub kit: String,
    pub size: WorkSize,
    pub agent: Option<String>,
    pub used_model: bool,
    pub fallback: Option<String>,
}

struct DecisionChoice<'a> {
    route: Route,
    decided_by: String,
    goal: Option<Uuid>,
    kind_hint: Option<&'a str>,
    size_hint: Option<WorkSize>,
    used_model: bool,
    fallback: Option<String>,
}

fn build_prediction(text: &str, choice: DecisionChoice<'_>, config: &IntakeConfig) -> Prediction {
    let (kind, size, kit) =
        rules::select_work_plan(text, choice.kind_hint, choice.size_hint, config);
    let agent = (choice.route == Route::OwnerTodo).then(|| rules::select_todo_agent(text, config));
    Prediction {
        route: choice.route,
        decided_by: choice.decided_by,
        goal: choice.goal,
        kind,
        kit,
        size,
        agent,
        used_model: choice.used_model,
        fallback: choice.fallback,
    }
}

fn apply_catch_all_guard(text: &str, pred: &mut Prediction) {
    let title = super::summarize_title(text);
    if pred.route.opens_work() && crate::goals::GoalTitle::parse(&title).is_err() {
        pred.route = Route::Pass;
        pred.decided_by = "rule:catch_all_title".to_owned();
        pred.goal = None;
        pred.agent = None;
    }
}

fn prediction_from_model(
    text: &str,
    call: &model::ClassifyCall,
    config: &IntakeConfig,
) -> Prediction {
    let choice = match &call.decision {
        Some(m) => DecisionChoice {
            route: m.route,
            decided_by: format!("model:{}", m.model_name),
            goal: m.target_id,
            kind_hint: m.kind.as_deref(),
            size_hint: m.size,
            used_model: true,
            fallback: None,
        },
        None => DecisionChoice {
            route: Route::Pass,
            decided_by: "rule:model_fallback_pass".to_owned(),
            goal: None,
            kind_hint: None,
            size_hint: None,
            used_model: true,
            fallback: call.fallback.map(str::to_owned),
        },
    };
    build_prediction(text, choice, config)
}

/// Per-item record written to `cases.jsonl` when `--output` is set.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CaseRecord {
    pub decider: String,
    pub id: String,
    pub source: Source,
    #[serde(
        serialize_with = "serialize_eval_route",
        deserialize_with = "deserialize_eval_route"
    )]
    pub expected_route: Route,
    pub expected_goal: Option<Uuid>,
    pub expected_kit: Option<String>,
    pub expected_size: Option<WorkSize>,
    pub expected_agent: Option<String>,
    pub prediction: Prediction,
    pub route_correct: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_byok: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CountScore {
    pub correct: usize,
    pub total: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentFieldScore {
    pub field: String,
    pub end_to_end: CountScore,
    pub given_owner_todo: CountScore,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfusionMatrix {
    pub labels: Vec<String>,
    pub rows: BTreeMap<String, BTreeMap<String, usize>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelCallSummary {
    pub requested_model: String,
    pub calls: usize,
    pub fallbacks: usize,
    pub fallback_reasons: BTreeMap<String, usize>,
    pub response_models: Vec<String>,
    pub is_byok_values: Vec<bool>,
    pub cost_reported_calls: usize,
    pub total_cost: Option<f64>,
    pub median_ms: u64,
    pub max_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeciderReport {
    pub name: String,
    pub overall: CountScore,
    pub by_source: BTreeMap<String, CountScore>,
    pub by_route: BTreeMap<String, CountScore>,
    pub confusion: ConfusionMatrix,
    pub goal_target: CountScore,
    pub kit_agreement: CountScore,
    pub size_agreement: CountScore,
    pub agent_overall: CountScore,
    pub agent_given_owner_todo: CountScore,
    pub agent_by_field: Vec<AgentFieldScore>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_calls: Option<ModelCallSummary>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvalReport {
    pub sample_path: Option<String>,
    pub total_items: usize,
    pub source_counts: BTreeMap<String, usize>,
    pub reasoning_effort: String,
    pub eval_agent: String,
    pub deciders: Vec<DeciderReport>,
}

/// Result of running evaluation: the summary report plus per-item records for JSONL output.
#[derive(Clone, Debug)]
pub struct EvalOutput {
    pub report: EvalReport,
    pub cases: Vec<CaseRecord>,
}

/// Options controlling an evaluation run.
pub struct EvaluateOptions<'a> {
    pub sample_path: Option<&'a str>,
    pub config: &'a IntakeConfig,
    pub reasoning_effort: &'a str,
    pub eval_agent: &'a AgentId,
}

struct ScoredRow {
    item: SampleItem,
    prediction: Prediction,
    response_model: Option<String>,
    usage: Option<Value>,
    duration_ms: Option<u64>,
}

fn usage_cost(usage: Option<&Value>) -> Option<f64> {
    usage?.get("cost")?.as_f64()
}

fn usage_is_byok(usage: Option<&Value>) -> Option<bool> {
    usage?.get("is_byok")?.as_bool()
}

fn record_case(decider: &str, row: &ScoredRow) -> CaseRecord {
    CaseRecord {
        decider: decider.to_owned(),
        id: row.item.id.clone(),
        source: row.item.source,
        expected_route: row.item.expected.route,
        expected_goal: row.item.expected.goal,
        expected_kit: row.item.expected.kit.clone(),
        expected_size: row.item.expected.size,
        expected_agent: row.item.expected.agent.clone(),
        route_correct: row.prediction.route == row.item.expected.route,
        prediction: row.prediction.clone(),
        response_model: row.response_model.clone(),
        cost: usage_cost(row.usage.as_ref()),
        is_byok: usage_is_byok(row.usage.as_ref()),
        usage: row.usage.clone(),
        duration_ms: row.duration_ms,
    }
}

fn summarize_decider(
    name: &str,
    rows: &[ScoredRow],
    requested_model: Option<&str>,
    count_only_used_model: bool,
) -> DeciderReport {
    let mut overall = CountScore {
        correct: 0,
        total: rows.len(),
    };
    let mut by_source: BTreeMap<String, CountScore> = BTreeMap::new();
    for src in [Source::Owner, Source::Agent, Source::Outside] {
        by_source.insert(
            src.as_str().to_owned(),
            CountScore {
                correct: 0,
                total: 0,
            },
        );
    }
    let mut by_route: BTreeMap<String, CountScore> = BTreeMap::new();
    let mut label_set: BTreeSet<String> = BTreeSet::new();
    let mut matrix: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut goal_target = CountScore {
        correct: 0,
        total: 0,
    };
    let mut kit_agreement = CountScore {
        correct: 0,
        total: 0,
    };
    let mut size_agreement = CountScore {
        correct: 0,
        total: 0,
    };
    let mut agent_overall = CountScore {
        correct: 0,
        total: 0,
    };
    let mut agent_given_owner_todo = CountScore {
        correct: 0,
        total: 0,
    };
    let mut field_scores: BTreeMap<String, (CountScore, CountScore)> = BTreeMap::new();

    let mut calls = 0usize;
    let mut fallbacks = 0usize;
    let mut fallback_reasons: BTreeMap<String, usize> = BTreeMap::new();
    let mut response_models: BTreeSet<String> = BTreeSet::new();
    let mut is_byok_values: BTreeSet<bool> = BTreeSet::new();
    let mut cost_reported_calls = 0usize;
    let mut total_cost = 0.0_f64;
    let mut durations: Vec<u64> = Vec::new();

    for row in rows {
        let exp = &row.item.expected;
        let pred = &row.prediction;
        let exp_route = route_label(exp.route).to_owned();
        let pred_route = route_label(pred.route).to_owned();
        let ok = pred.route == exp.route;

        if ok {
            overall.correct += 1;
        }
        let src_entry = by_source
            .entry(row.item.source.as_str().to_owned())
            .or_insert(CountScore {
                correct: 0,
                total: 0,
            });
        src_entry.total += 1;
        if ok {
            src_entry.correct += 1;
        }
        let route_entry = by_route.entry(exp_route.clone()).or_insert(CountScore {
            correct: 0,
            total: 0,
        });
        route_entry.total += 1;
        if ok {
            route_entry.correct += 1;
        }

        label_set.insert(exp_route.clone());
        label_set.insert(pred_route.clone());
        *matrix
            .entry(exp_route)
            .or_default()
            .entry(pred_route)
            .or_insert(0) += 1;

        if let Some(expected_goal) = exp.goal {
            goal_target.total += 1;
            if pred.route == Route::AttachGoal && pred.goal == Some(expected_goal) {
                goal_target.correct += 1;
            }
        }
        if let Some(expected_kit) = exp.kit.as_deref() {
            kit_agreement.total += 1;
            if pred.kit.eq_ignore_ascii_case(expected_kit) {
                kit_agreement.correct += 1;
            }
        }
        if let Some(expected_size) = exp.size {
            size_agreement.total += 1;
            if pred.size == expected_size {
                size_agreement.correct += 1;
            }
        }
        if exp.route == Route::OwnerTodo
            && let Some(expected_agent) = exp.agent.as_deref()
        {
            agent_overall.total += 1;
            let (e2e, cond) = field_scores
                .entry(expected_agent.to_owned())
                .or_insert_with(|| {
                    (
                        CountScore {
                            correct: 0,
                            total: 0,
                        },
                        CountScore {
                            correct: 0,
                            total: 0,
                        },
                    )
                });
            e2e.total += 1;
            if pred.route == Route::OwnerTodo {
                agent_given_owner_todo.total += 1;
                cond.total += 1;
                if pred
                    .agent
                    .as_deref()
                    .is_some_and(|a| a.eq_ignore_ascii_case(expected_agent))
                {
                    agent_overall.correct += 1;
                    agent_given_owner_todo.correct += 1;
                    e2e.correct += 1;
                    cond.correct += 1;
                }
            }
        }

        let include_call = if count_only_used_model {
            pred.used_model
        } else {
            requested_model.is_some()
        };
        if include_call {
            calls += 1;
            if let Some(why) = pred.fallback.as_deref() {
                fallbacks += 1;
                *fallback_reasons.entry(why.to_owned()).or_insert(0) += 1;
            }
            if let Some(rm) = row.response_model.as_deref() {
                response_models.insert(rm.to_owned());
            }
            if let Some(byok) = usage_is_byok(row.usage.as_ref()) {
                is_byok_values.insert(byok);
            }
            if let Some(cost) = usage_cost(row.usage.as_ref()) {
                cost_reported_calls += 1;
                total_cost += cost;
            }
            if let Some(ms) = row.duration_ms {
                durations.push(ms);
            }
        }
    }

    let labels: Vec<String> = label_set.into_iter().collect();
    let agent_by_field = field_scores
        .into_iter()
        .map(|(field, (end_to_end, given_owner_todo))| AgentFieldScore {
            field,
            end_to_end,
            given_owner_todo,
        })
        .collect();

    let model_calls = requested_model.map(|requested| {
        durations.sort_unstable();
        let (median_ms, max_ms) = match durations.as_slice() {
            [] => (0, 0),
            sorted => {
                let n = sorted.len();
                ((sorted[(n - 1) / 2] + sorted[n / 2]) / 2, sorted[n - 1])
            }
        };
        ModelCallSummary {
            requested_model: requested.to_owned(),
            calls,
            fallbacks,
            fallback_reasons,
            response_models: response_models.into_iter().collect(),
            is_byok_values: is_byok_values.into_iter().collect(),
            cost_reported_calls,
            total_cost: (cost_reported_calls > 0).then_some(total_cost),
            median_ms,
            max_ms,
        }
    });

    DeciderReport {
        name: name.to_owned(),
        overall,
        by_source,
        by_route,
        confusion: ConfusionMatrix {
            labels,
            rows: matrix,
        },
        goal_target,
        kit_agreement,
        size_agreement,
        agent_overall,
        agent_given_owner_todo,
        agent_by_field,
        model_calls,
    }
}

fn source_counts(items: &[SampleItem]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for src in [Source::Owner, Source::Agent, Source::Outside] {
        counts.insert(src.as_str().to_owned(), 0);
    }
    for item in items {
        *counts.entry(item.source.as_str().to_owned()).or_insert(0) += 1;
    }
    counts
}

fn evaluate_rule_rows(
    items: &[SampleItem],
    config: &IntakeConfig,
) -> Vec<(RuleOutcome, ScoredRow)> {
    items
        .iter()
        .map(|item| {
            let outside = outside_notice(item);
            let text = effective_text(item, outside.as_ref());
            let outcome = rule_outcome_for(item, text, outside.as_ref(), config);
            let choice = match &outcome {
                RuleOutcome::Decided {
                    route,
                    decided_by,
                    target_id,
                    kind,
                    size,
                    ..
                } => DecisionChoice {
                    route: *route,
                    decided_by: decided_by.clone(),
                    goal: *target_id,
                    kind_hint: kind.as_deref(),
                    size_hint: *size,
                    used_model: false,
                    fallback: None,
                },
                RuleOutcome::NeedsModel => DecisionChoice {
                    route: Route::Pass,
                    decided_by: "rule:no_model_pass".to_owned(),
                    goal: None,
                    kind_hint: None,
                    size_hint: None,
                    used_model: false,
                    fallback: None,
                },
            };
            let mut prediction = build_prediction(text, choice, config);
            apply_catch_all_guard(text, &mut prediction);
            (
                outcome,
                ScoredRow {
                    item: item.clone(),
                    prediction,
                    response_model: None,
                    usage: None,
                    duration_ms: None,
                },
            )
        })
        .collect()
}

/// Evaluate the deterministic rule set alone (no gateway, no store required).
pub fn evaluate_rules_only(items: &[SampleItem], opts: &EvaluateOptions<'_>) -> EvalOutput {
    let rule_rows = evaluate_rule_rows(items, opts.config);
    let rows: Vec<ScoredRow> = rule_rows.into_iter().map(|(_, row)| row).collect();
    let cases = rows.iter().map(|row| record_case("rules", row)).collect();
    let report = EvalReport {
        sample_path: opts.sample_path.map(str::to_owned),
        total_items: items.len(),
        source_counts: source_counts(items),
        reasoning_effort: opts.reasoning_effort.to_owned(),
        eval_agent: opts.eval_agent.as_str().to_owned(),
        deciders: vec![summarize_decider("rules", &rows, None, false)],
    };
    EvalOutput { report, cases }
}

/// Evaluate the deterministic rule set and every candidate model in `models`.
///
/// Each candidate model is called once per sample item through the gateway (`Purpose::Intake`,
/// tool-free). From that single pass, the report scores both `pipeline:<model>` (rules first, model
/// only on `NeedsModel` items passing the pre-filter) and `model:<model>` (direct classifier output
/// on every item).
pub async fn evaluate(
    items: &[SampleItem],
    gateway: Option<&Magpie>,
    models: &[String],
    opts: &EvaluateOptions<'_>,
) -> EvalOutput {
    let Some(magpie) = gateway.filter(|_| !models.is_empty()) else {
        return evaluate_rules_only(items, opts);
    };

    let rule_results = evaluate_rule_rows(items, opts.config);
    let rule_rows: Vec<ScoredRow> = rule_results
        .iter()
        .map(|(_, r)| ScoredRow {
            item: r.item.clone(),
            prediction: r.prediction.clone(),
            response_model: None,
            usage: None,
            duration_ms: None,
        })
        .collect();

    let mut deciders = vec![summarize_decider("rules", &rule_rows, None, false)];
    let mut cases: Vec<CaseRecord> = rule_rows
        .iter()
        .map(|row| record_case("rules", row))
        .collect();

    for model_name in models {
        let mut pipeline_rows = Vec::with_capacity(items.len());
        let mut direct_rows = Vec::with_capacity(items.len());
        let pipeline_name = format!("pipeline:{model_name}");
        let direct_name = format!("model:{model_name}");

        for (item, (rule_outcome, rule_row)) in items.iter().zip(rule_results.iter()) {
            let outside = outside_notice(item);
            let text = effective_text(item, outside.as_ref());
            let sender = effective_sender(item, outside.as_ref());
            let open_goals: Vec<OpenGoalCandidate> = item
                .context
                .open_goals
                .iter()
                .map(|g| OpenGoalCandidate {
                    goal_id: g.goal_id,
                    title: g.title.clone(),
                })
                .collect();
            let request_key = format!("eval:{model_name}:{}", item.id);
            let call = model::classify_with_meta(
                magpie,
                &ClassifyInput {
                    agent: opts.eval_agent,
                    model_name,
                    effort: opts.reasoning_effort,
                    request_key: &request_key,
                    source: item.source,
                    sender: &sender,
                    text,
                    open_goals: &open_goals,
                },
            )
            .await;

            let direct_pred = prediction_from_model(text, &call, opts.config);
            direct_rows.push(ScoredRow {
                item: item.clone(),
                prediction: direct_pred.clone(),
                response_model: call.response_model.clone(),
                usage: call.usage.clone(),
                duration_ms: Some(call.duration_ms),
            });

            let is_bot =
                item.context.is_bot || item.context.outside.as_ref().is_some_and(|o| o.is_bot);
            let pipeline_row = match rule_outcome {
                RuleOutcome::Decided { .. } => ScoredRow {
                    item: item.clone(),
                    prediction: rule_row.prediction.clone(),
                    response_model: None,
                    usage: None,
                    duration_ms: None,
                },
                RuleOutcome::NeedsModel => {
                    if rules::passes_model_prefilter(
                        item.source,
                        item.context.sender_on_roster,
                        is_bot,
                        opts.config,
                    ) {
                        let mut pipeline_pred = direct_pred;
                        apply_catch_all_guard(text, &mut pipeline_pred);
                        ScoredRow {
                            item: item.clone(),
                            prediction: pipeline_pred,
                            response_model: call.response_model,
                            usage: call.usage,
                            duration_ms: Some(call.duration_ms),
                        }
                    } else {
                        let by = if is_bot
                            || (item.source != Source::Owner && !item.context.sender_on_roster)
                        {
                            "rule:prefilter_pass"
                        } else {
                            "rule:no_model_pass"
                        };
                        ScoredRow {
                            item: item.clone(),
                            prediction: build_prediction(
                                text,
                                DecisionChoice {
                                    route: Route::Pass,
                                    decided_by: by.to_owned(),
                                    goal: None,
                                    kind_hint: None,
                                    size_hint: None,
                                    used_model: false,
                                    fallback: None,
                                },
                                opts.config,
                            ),
                            response_model: None,
                            usage: None,
                            duration_ms: None,
                        }
                    }
                }
            };
            pipeline_rows.push(pipeline_row);
        }

        cases.extend(
            pipeline_rows
                .iter()
                .map(|row| record_case(&pipeline_name, row)),
        );
        cases.extend(direct_rows.iter().map(|row| record_case(&direct_name, row)));
        deciders.push(summarize_decider(
            &pipeline_name,
            &pipeline_rows,
            Some(model_name),
            true,
        ));
        deciders.push(summarize_decider(
            &direct_name,
            &direct_rows,
            Some(model_name),
            false,
        ));
    }

    let report = EvalReport {
        sample_path: opts.sample_path.map(str::to_owned),
        total_items: items.len(),
        source_counts: source_counts(items),
        reasoning_effort: opts.reasoning_effort.to_owned(),
        eval_agent: opts.eval_agent.as_str().to_owned(),
        deciders,
    };
    EvalOutput { report, cases }
}

fn fmt_score(score: &CountScore) -> String {
    if score.total == 0 {
        "n/a".to_owned()
    } else {
        let pct = (score.correct as f64) * 100.0 / (score.total as f64);
        format!("{}/{} ({pct:.1}%)", score.correct, score.total)
    }
}

/// Render a human-readable Markdown report covering every requested accuracy and agreement metric.
pub fn format_markdown(report: &EvalReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Intake evaluation");
    if let Some(path) = report.sample_path.as_deref() {
        let _ = writeln!(out, "- Sample: `{path}`");
    }
    let owner_n = report.source_counts.get("owner").copied().unwrap_or(0);
    let agent_n = report.source_counts.get("agent").copied().unwrap_or(0);
    let outside_n = report.source_counts.get("outside").copied().unwrap_or(0);
    let _ = writeln!(
        out,
        "- Items: {} (owner: {owner_n}, agent: {agent_n}, outside: {outside_n})",
        report.total_items
    );
    let _ = writeln!(out, "- Reasoning effort: `{}`", report.reasoning_effort);
    let _ = writeln!(out, "- Ledger agent: `{}`", report.eval_agent);

    for d in &report.deciders {
        let _ = writeln!(out, "\n## `{}`", d.name);
        let _ = writeln!(out, "- Overall route accuracy: {}", fmt_score(&d.overall));
        let _ = writeln!(
            out,
            "- Goal attachment target: {}",
            fmt_score(&d.goal_target)
        );
        let _ = writeln!(out, "- Work kit agreement: {}", fmt_score(&d.kit_agreement));
        let _ = writeln!(
            out,
            "- Work size agreement: {}",
            fmt_score(&d.size_agreement)
        );
        let _ = writeln!(
            out,
            "- Owner to-do `agent` agreement (end-to-end): {}",
            fmt_score(&d.agent_overall)
        );
        let _ = writeln!(
            out,
            "- Owner to-do `agent` agreement (when route=owner_todo): {}",
            fmt_score(&d.agent_given_owner_todo)
        );

        if let Some(mc) = &d.model_calls {
            let cost = mc.total_cost.map_or_else(
                || "unreported".to_owned(),
                |c| format!("{c:.6} ({}/{} calls)", mc.cost_reported_calls, mc.calls),
            );
            let resp_models = if mc.response_models.is_empty() {
                "none".to_owned()
            } else {
                mc.response_models.join(", ")
            };
            let byok = if mc.is_byok_values.is_empty() {
                "unreported".to_owned()
            } else {
                mc.is_byok_values
                    .iter()
                    .map(|b| b.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let _ = writeln!(
                out,
                "- Model calls: {} (fallbacks: {}, median: {} ms, max: {} ms, cost: {cost}, response_model: {resp_models}, is_byok: {byok})",
                mc.calls, mc.fallbacks, mc.median_ms, mc.max_ms
            );
            if !mc.fallback_reasons.is_empty() {
                let parts: Vec<String> = mc
                    .fallback_reasons
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect();
                let _ = writeln!(out, "- Fallback reasons: {}", parts.join(", "));
            }
        }

        let _ = writeln!(
            out,
            "\n### Accuracy per source\n| Source | Accuracy |\n| --- | --- |"
        );
        for src in ["owner", "agent", "outside"] {
            if let Some(score) = d.by_source.get(src) {
                let _ = writeln!(out, "| `{src}` | {} |", fmt_score(score));
            }
        }

        let _ = writeln!(
            out,
            "\n### Accuracy per route\n| Route | Accuracy |\n| --- | --- |"
        );
        for (route, score) in &d.by_route {
            let _ = writeln!(out, "| `{route}` | {} |", fmt_score(score));
        }

        let _ = write!(
            out,
            "\n### Confusion table (rows=expected, cols=predicted)\n| expected \\ predicted |"
        );
        for label in &d.confusion.labels {
            let _ = write!(out, " `{label}` |");
        }
        let _ = writeln!(out);
        let _ = write!(out, "| --- |");
        for _ in &d.confusion.labels {
            let _ = write!(out, " --- |");
        }
        let _ = writeln!(out);
        for exp_label in &d.confusion.labels {
            let Some(row) = d.confusion.rows.get(exp_label) else {
                continue;
            };
            let _ = write!(out, "| `{exp_label}` |");
            for pred_label in &d.confusion.labels {
                let count = row.get(pred_label).copied().unwrap_or(0);
                let _ = write!(out, " {count} |");
            }
            let _ = writeln!(out);
        }

        if !d.agent_by_field.is_empty() {
            let _ = writeln!(
                out,
                "\n### Owner to-do `agent` agreement per field\n| Field | End-to-end | When route=owner_todo |\n| --- | --- | --- |"
            );
            for field in &d.agent_by_field {
                let _ = writeln!(
                    out,
                    "| `{}` | {} | {} |",
                    field.field,
                    fmt_score(&field.end_to_end),
                    fmt_score(&field.given_owner_todo)
                );
            }
        }
    }

    out
}

/// Write `report.md`, `report.json`, and `cases.jsonl` into `output_dir`.
pub fn write_outputs(output_dir: &Path, output: &EvalOutput) -> Result<(), EvalError> {
    fs::create_dir_all(output_dir).map_err(|source| EvalError::Write {
        path: output_dir.display().to_string(),
        source,
    })?;
    let report_md = output_dir.join("report.md");
    fs::write(&report_md, format_markdown(&output.report)).map_err(|source| EvalError::Write {
        path: report_md.display().to_string(),
        source,
    })?;
    let report_json = output_dir.join("report.json");
    fs::write(&report_json, serde_json::to_string_pretty(&output.report)?).map_err(|source| {
        EvalError::Write {
            path: report_json.display().to_string(),
            source,
        }
    })?;
    let mut lines = String::new();
    for case in &output.cases {
        lines.push_str(&serde_json::to_string(case)?);
        lines.push('\n');
    }
    let cases_path = output_dir.join("cases.jsonl");
    fs::write(&cases_path, lines).map_err(|source| EvalError::Write {
        path: cases_path.display().to_string(),
        source,
    })?;
    Ok(())
}

/// The fewest labelled items of a source the sample must hold before live intake may use the model there. It
/// limits the size of the sample, not of the win: items a rule decided count too, and a win by one item qualifies.
pub const MIN_LABELLED_ITEMS: usize = 30;

/// Read a `report.json` that [`write_outputs`] wrote.
pub fn load_report(path: &Path) -> Result<EvalReport, EvalError> {
    let raw = fs::read_to_string(path).map_err(|source| EvalError::Read {
        path: path.display().to_string(),
        source,
    })?;
    serde_json::from_str(&raw).map_err(|source| EvalError::Report {
        path: path.display().to_string(),
        source,
    })
}

/// Record how each candidate did against the rules on each source the sample measured, for live intake
/// to read (lina#1247). Only the `pipeline:` score counts, since live intake also runs the rules first.
pub async fn record(client: &mut Client, report: &EvalReport) -> Result<(), EvalError> {
    let rules = report
        .deciders
        .iter()
        .find(|d| d.name == "rules")
        .ok_or(EvalError::NoCandidate)?;
    let candidates: Vec<(&str, &DeciderReport)> = report
        .deciders
        .iter()
        .filter_map(|d| Some((d.name.strip_prefix("pipeline:")?, d)))
        .collect();
    if candidates.is_empty() {
        return Err(EvalError::NoCandidate);
    }
    let tx = client.transaction().await?;
    for (model, candidate) in candidates {
        for (source, score) in candidate.by_source.iter().filter(|(_, s)| s.total > 0) {
            let rules_score = rules.by_source.get(source).ok_or(EvalError::NoCandidate)?;
            store::record_model_result(
                &tx,
                source,
                model,
                &report.reasoning_effort,
                score,
                rules_score,
            )
            .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}
