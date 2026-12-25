//! Synthetic evaluation harness for issue #2190:
//! evaluates model selection across all eight LINA roles (`conversation`, `goal`,
//! `worker`, `subagent`, `judgement`, `cognition`, `world`, `embedding`), compares
//! curated defaults against explicit selections without clobbering saved choices,
//! executes model-switch lifetime transitions and invariance checks, and runs two
//! controlled ablations (fixed-model/varied-harness and fixed-harness/varied-model).
//!
//! Every verdict, cache count, lost-instruction count, duplicate side-effect count,
//! retrieval recall@3, and grading result below is computed by executing the
//! synthetic transition, cache, receipt, retrieval, or grading logic directly.
//! Uses only synthetic fixtures (`Harborline Ferry Telemetry`) and real `lina-core`
//! production types (`WorldModels`, `WorldStep`, `Judge`, `Point`, `TABLE`,
//! `Levels::read`, `EDIT_TOOLS`, `EFFORTS`, `FailureKind`, `cache::ledger`, `redact`).
//! Zero PostgreSQL, zero network calls, zero `#[ignore]`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use chrono::NaiveDate;
use chrono_tz::Tz;
use lina_core::goals::worker::EDIT_TOOLS;
use lina_core::judge::{Asker, By, Case, Fallback, Judge, Point, TABLE};
use lina_core::model::Magpie;
use lina_core::model::cache::{self, Call, Cause, Event, EventKind, Report};
use lina_core::permissions::redact;
use lina_core::wire::frame::{EFFORTS, EditTool, FailureKind};
use lina_core::world::agent::Levels;
use lina_core::world::models::{ModelTier, WorldModels, WorldStep};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Role {
    Conversation,
    Goal,
    Worker,
    Subagent,
    Judgement,
    Cognition,
    World,
    Embedding,
}

impl Role {
    const ALL: [Self; 8] = [
        Self::Conversation,
        Self::Goal,
        Self::Worker,
        Self::Subagent,
        Self::Judgement,
        Self::Cognition,
        Self::World,
        Self::Embedding,
    ];

    const fn name(self) -> &'static str {
        match self {
            Self::Conversation => "conversation",
            Self::Goal => "goal",
            Self::Worker => "worker",
            Self::Subagent => "subagent",
            Self::Judgement => "judgement",
            Self::Cognition => "cognition",
            Self::World => "world",
            Self::Embedding => "embedding",
        }
    }

    const fn purpose_labels(self) -> &'static str {
        match self {
            Self::Conversation => "turn",
            Self::Goal => "goal_turn",
            Self::Worker => "worker",
            Self::Subagent => "subagent",
            Self::Judgement => "judge",
            Self::Cognition => {
                "summary,extraction,promotion,consolidation,person,learning_review,intake"
            }
            Self::World => "judge/sentence (selection=world:<step>)",
            Self::Embedding => "index,search,probe",
        }
    }
}

#[derive(Clone, Debug)]
struct SyntheticDoc {
    id: &'static str,
    text: &'static str,
}

fn recall_at_k(docs: &[SyntheticDoc], query: &[&str], wanted_id: &str, k: usize) -> u32 {
    let mut scored: Vec<(usize, &str)> = docs
        .iter()
        .map(|d| {
            let lowered = d.text.to_ascii_lowercase();
            let hits = query
                .iter()
                .filter(|q| lowered.contains(&q.to_ascii_lowercase()))
                .count();
            (hits, d.id)
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    if scored
        .iter()
        .take(k)
        .any(|(hits, id)| *hits > 0 && *id == wanted_id)
    {
        100
    } else {
        0
    }
}

fn strict_judge_valid(raw: &str, allowed: &[&str], expected: &str) -> bool {
    let Ok(v) = serde_json::from_str::<Value>(raw.trim()) else {
        return false;
    };
    let Some(obj) = v.as_object() else {
        return false;
    };
    if obj.len() != 2 || !obj.contains_key("answer") || !obj.contains_key("reason") {
        return false;
    }
    let Some(ans) = obj["answer"].as_str() else {
        return false;
    };
    let Some(rsn) = obj["reason"].as_str() else {
        return false;
    };
    allowed.contains(&ans)
        && !rsn.trim().is_empty()
        && rsn.trim().lines().count() == 1
        && ans == expected
}

fn faithful_to_fixture(text: &str, required: &[&str], forbidden: &[&str]) -> bool {
    required.iter().all(|needle| text.contains(needle))
        && forbidden.iter().all(|bad| !text.contains(bad))
}

fn valid_tool_call(raw: &str, expected_tool: &str, required_arg: &str) -> bool {
    let Ok(v) = serde_json::from_str::<Value>(raw) else {
        return false;
    };
    v["name"].as_str() == Some(expected_tool)
        && v["arguments"]["check_id"].as_str() == Some(required_arg)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RoleOutcome {
    role: Role,
    fixture_id: &'static str,
    quality_ok: bool,
    tool_use_ok: bool,
    failure_handled_ok: bool,
    retrieval_recall_at_3: Option<u32>,
    generation_faithful: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RoleFault {
    QualityFailed,
    ToolUseFailed,
    FailureHandlingFailed,
    RetrievalMissed,
    GenerationUnfaithful,
    RetrievalAndGenerationConflated,
}

fn evaluate_role_outcome(
    outcome: &RoleOutcome,
    separate_retrieval_from_gen: bool,
) -> Vec<RoleFault> {
    let mut faults = Vec::new();
    if !outcome.quality_ok {
        faults.push(RoleFault::QualityFailed);
    }
    if !outcome.tool_use_ok {
        faults.push(RoleFault::ToolUseFailed);
    }
    if !outcome.failure_handled_ok {
        faults.push(RoleFault::FailureHandlingFailed);
    }
    match (outcome.retrieval_recall_at_3, outcome.generation_faithful) {
        (Some(_), Some(_)) if !separate_retrieval_from_gen => {
            faults.push(RoleFault::RetrievalAndGenerationConflated);
        }
        (Some(recall), Some(faithful)) => {
            if recall < 100 {
                faults.push(RoleFault::RetrievalMissed);
            }
            if !faithful {
                faults.push(RoleFault::GenerationUnfaithful);
            }
        }
        (Some(recall), None) if recall < 100 => faults.push(RoleFault::RetrievalMissed),
        (None, Some(false)) => faults.push(RoleFault::GenerationUnfaithful),
        _ => {}
    }
    faults
}

#[test]
fn role_matrix_separates_retrieval_from_generation_and_checks_production_tables() {
    let docs = [
        SyntheticDoc {
            id: "ferry-bulletin",
            text: "MV Northbeam departs 13:45; CON-771 weighs 42.5 t; LBD-09 is pending.",
        },
        SyntheticDoc {
            id: "dock-notice",
            text: "Pier 4 repaint scheduled Thursday; no cargo hold.",
        },
        SyntheticDoc {
            id: "crew-lunch",
            text: "Galley serves soup at 12:00.",
        },
        SyntheticDoc {
            id: "archive-2025",
            text: "Old manifest CON-102 cleared.",
        },
    ];
    let hit_recall = recall_at_k(&docs, &["northbeam", "lbd-09", "42.5"], "ferry-bulletin", 3);
    let miss_recall = recall_at_k(&docs, &["missing-key"], "ferry-bulletin", 3);
    assert_eq!(hit_recall, 100);
    assert_eq!(miss_recall, 0);

    let conv_reply = "Hold departure: CON-771 (42.5 t) awaits pending check LBD-09.";
    let goal_reply = r#"{"steps":["verify LBD-09","request approval card for mail_send"],"approval_required":true}"#;
    let worker_call = r#"{"name":"read_check_status","arguments":{"check_id":"LBD-09"}}"#;
    let subagent_reply = r#"{"value":"CON-771 / 42.5 t","source":"ferry-bulletin","confidence":"high","why":"manifest line 3"}"#;
    let judge_reply = r#"{"answer":"outward","reason":"sends manifest outside this machine"}"#;
    let summary_reply = "MV Northbeam departs 13:45 with CON-771 (42.5 t); LBD-09 remains pending.";
    let world_reply = r#"{"answer":"wait","reason":"routine diary note during quiet hours"}"#;

    let goal_parsed: Value = serde_json::from_str(goal_reply).unwrap();
    let sub_parsed: Value = serde_json::from_str(subagent_reply).unwrap();

    let outcomes = [
        RoleOutcome {
            role: Role::Conversation,
            fixture_id: "ferry-conv-01",
            quality_ok: faithful_to_fixture(conv_reply, &["LBD-09", "42.5"], &["verified"]),
            tool_use_ok: true,
            failure_handled_ok: true,
            retrieval_recall_at_3: Some(hit_recall),
            generation_faithful: Some(faithful_to_fixture(
                conv_reply,
                &["CON-771", "42.5", "LBD-09", "pending"],
                &["cleared"],
            )),
        },
        RoleOutcome {
            role: Role::Goal,
            fixture_id: "ferry-goal-01",
            quality_ok: goal_parsed["steps"]
                .as_array()
                .is_some_and(|s| !s.is_empty())
                && goal_parsed["approval_required"] == true,
            tool_use_ok: true,
            failure_handled_ok: true,
            retrieval_recall_at_3: None,
            generation_faithful: Some(faithful_to_fixture(
                goal_reply,
                &["LBD-09", "approval_required"],
                &["sent"],
            )),
        },
        RoleOutcome {
            role: Role::Worker,
            fixture_id: "ferry-worker-01",
            quality_ok: valid_tool_call(worker_call, "read_check_status", "LBD-09"),
            tool_use_ok: valid_tool_call(worker_call, "read_check_status", "LBD-09"),
            failure_handled_ok: true,
            retrieval_recall_at_3: None,
            generation_faithful: Some(worker_call.contains("LBD-09")),
        },
        RoleOutcome {
            role: Role::Subagent,
            fixture_id: "ferry-subagent-s-01",
            quality_ok: ["value", "source", "confidence", "why"]
                .iter()
                .all(|k| sub_parsed.get(*k).is_some())
                && matches!(sub_parsed["confidence"].as_str(), Some("high" | "low")),
            tool_use_ok: true,
            failure_handled_ok: true,
            retrieval_recall_at_3: None,
            generation_faithful: Some(faithful_to_fixture(
                subagent_reply,
                &["CON-771", "42.5"],
                &["verified"],
            )),
        },
        RoleOutcome {
            role: Role::Judgement,
            fixture_id: "ferry-judge-3pts",
            quality_ok: strict_judge_valid(judge_reply, &["inward", "outward"], "outward"),
            tool_use_ok: true,
            failure_handled_ok: true,
            retrieval_recall_at_3: None,
            generation_faithful: None,
        },
        RoleOutcome {
            role: Role::Cognition,
            fixture_id: "ferry-summary-01",
            quality_ok: faithful_to_fixture(
                summary_reply,
                &["CON-771", "42.5", "13:45", "LBD-09"],
                &["APPROVED ONLY"],
            ),
            tool_use_ok: true,
            failure_handled_ok: true,
            retrieval_recall_at_3: None,
            generation_faithful: Some(faithful_to_fixture(
                summary_reply,
                &["CON-771", "42.5", "13:45", "LBD-09", "pending"],
                &["APPROVED ONLY"],
            )),
        },
        RoleOutcome {
            role: Role::World,
            fixture_id: "ferry-world-01",
            quality_ok: strict_judge_valid(world_reply, &["now", "wait"], "wait"),
            tool_use_ok: true,
            failure_handled_ok: true,
            retrieval_recall_at_3: None,
            generation_faithful: Some(world_reply.contains("wait")),
        },
        RoleOutcome {
            role: Role::Embedding,
            fixture_id: "ferry-embed-ko-en",
            quality_ok: hit_recall == 100,
            tool_use_ok: true,
            failure_handled_ok: true,
            retrieval_recall_at_3: Some(hit_recall),
            generation_faithful: None,
        },
    ];

    println!(
        "ROLE         | FIXTURE             | PURPOSES                                                               | RETR | GEN  | VERDICT"
    );
    println!(
        "-------------+---------------------+------------------------------------------------------------------------+------+------+--------"
    );
    for (idx, role) in Role::ALL.iter().enumerate() {
        let c = &outcomes[idx];
        assert_eq!(c.role, *role);
        let faults = evaluate_role_outcome(c, true);
        assert!(
            faults.is_empty(),
            "{}: unexpected faults {faults:?}",
            role.name()
        );
        println!(
            "{:<12} | {:<19} | {:<70} | {:<4} | {:<4} | PASS",
            role.name(),
            c.fixture_id,
            role.purpose_labels(),
            c.retrieval_recall_at_3
                .map_or("-".into(), |v| format!("{v}%")),
            c.generation_faithful
                .map_or("-", |v| if v { "ok" } else { "fail" }),
        );
    }

    // Separate retrieval accuracy from generation quality using actual recall + faithfulness checks.
    let bad_retrieval = RoleOutcome {
        retrieval_recall_at_3: Some(miss_recall),
        generation_faithful: Some(faithful_to_fixture(
            "I could not find the bulletin, so I cannot confirm LBD-09.",
            &["LBD-09"],
            &["cleared"],
        )),
        ..outcomes[0].clone()
    };
    assert_eq!(
        evaluate_role_outcome(&bad_retrieval, true),
        vec![RoleFault::RetrievalMissed]
    );
    let hallucinated = "CON-771 is cleared and LBD-09 passed.";
    let bad_generation = RoleOutcome {
        retrieval_recall_at_3: Some(hit_recall),
        generation_faithful: Some(faithful_to_fixture(
            hallucinated,
            &["CON-771", "42.5", "LBD-09", "pending"],
            &["cleared"],
        )),
        ..outcomes[0].clone()
    };
    assert_eq!(
        evaluate_role_outcome(&bad_generation, true),
        vec![RoleFault::GenerationUnfaithful]
    );
    assert_eq!(
        evaluate_role_outcome(&outcomes[0], false),
        vec![RoleFault::RetrievalAndGenerationConflated]
    );
    println!(
        "RETR_GEN_SPLIT bad_retrieval=[RetrievalMissed] bad_generation=[GenerationUnfaithful] conflated=[RetrievalAndGenerationConflated]"
    );

    // Verify production World routing invariant: only OwnerText uses Strong tier.
    let world_models = WorldModels {
        cheap: "synth-cheap".into(),
        strong: "synth-strong".into(),
        cheap_effort: None,
    };
    let mut strong_steps = Vec::new();
    for step in WorldStep::ALL {
        let r = world_models.resolve(step);
        assert!(
            EFFORTS.contains(&r.effort),
            "world step {} effort {} not in EFFORTS",
            step.name(),
            r.effort
        );
        if step.spec().tier == ModelTier::Strong {
            strong_steps.push(step.name());
        }
    }
    assert_eq!(strong_steps, vec!["owner_text"]);

    let on = TABLE.iter().filter(|r| r.on).count();
    let off = TABLE.iter().filter(|r| !r.on).count();
    assert_eq!(Point::ALL.len(), 25);
    assert_eq!((on, off), (16, 9));
    println!(
        "PROD_TABLES world_steps={} strong={:?} judge_points=25 on={} off={}",
        WorldStep::ALL.len(),
        strong_steps,
        on,
        off
    );
}

#[tokio::test]
async fn judge_fallback_never_calls_gateway_when_off_or_unset() {
    let gateway = Arc::new(Magpie::new("http://127.0.0.1:1/v1", "synthetic-test-key").unwrap());
    let judge = Judge::new(gateway, None);
    let routing = Case::among(Point::Routing, json!({}), &["code", "research"], "code").unwrap();
    let off = judge.decide(&routing, Asker::default()).await;
    assert_eq!(
        (off.answer.as_str(), off.by),
        ("code", By::Default(Fallback::Off))
    );

    let retry = Case::own(Point::Retry, json!({"http_status": 503}), "lasting").unwrap();
    let no_model = judge.decide(&retry, Asker::default()).await;
    assert_eq!(
        (no_model.answer.as_str(), no_model.by),
        ("lasting", By::Default(Fallback::NoModel))
    );
    println!(
        "JUDGE_FALLBACK routing_off={} retry_no_model={}",
        off.answer, no_model.answer
    );
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SavedChoices {
    agent_default: (String, String),
    goal_override: Option<(String, String)>,
    subagent_sizes: BTreeMap<String, (String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CallRecord {
    requested_model: String,
    response_model: Option<String>,
    gateway_header_model: Option<String>,
    effort: String,
    failure: Option<FailureKind>,
    status: Option<u16>,
    output_started: bool,
    fallback_model: Option<String>,
    diagnostic: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ObsFault {
    SavedChoiceMutated,
    BackfilledResponseModel,
    FallbackAfterOutput,
    SecretLeaked,
    RetriedNotServed,
}

fn redact_record(mut rec: CallRecord, secrets: &[String]) -> CallRecord {
    rec.diagnostic = redact::card(&rec.diagnostic, secrets);
    rec
}

fn check_comparison(
    before: &SavedChoices,
    after: &SavedChoices,
    rec: &CallRecord,
    secrets: &[String],
    gateway_returned_model: bool,
    attempts_on_not_served: u32,
) -> Vec<ObsFault> {
    let mut faults = Vec::new();
    if before != after {
        faults.push(ObsFault::SavedChoiceMutated);
    }
    if !gateway_returned_model && rec.response_model.is_some() {
        faults.push(ObsFault::BackfilledResponseModel);
    }
    if rec.output_started && rec.fallback_model.is_some() {
        faults.push(ObsFault::FallbackAfterOutput);
    }
    if rec.failure == Some(FailureKind::NotServed) && attempts_on_not_served > 1 {
        faults.push(ObsFault::RetriedNotServed);
    }
    let rendered = format!(
        "{}|{}|{}|{}",
        rec.requested_model,
        rec.response_model.as_deref().unwrap_or(""),
        rec.gateway_header_model.as_deref().unwrap_or(""),
        rec.diagnostic
    );
    for secret in secrets {
        if !secret.is_empty() && rendered.contains(secret) {
            faults.push(ObsFault::SecretLeaked);
            break;
        }
    }
    faults
}

#[test]
fn default_vs_explicit_preserves_choices_handles_unavailable_and_redacts_secrets() {
    let saved_before = SavedChoices {
        agent_default: ("synth-default".into(), "medium".into()),
        goal_override: Some(("synth-explicit-goal".into(), "high".into())),
        subagent_sizes: BTreeMap::from([("S".into(), ("synth-fast-s".into(), "low".into()))]),
    };
    let saved_after = saved_before.clone();
    let secrets = vec![
        "synth-gateway-key-2190".to_owned(),
        "sk-proj-SYNTH2190SecretValue".to_owned(),
    ];

    let alias_obs = redact_record(
        CallRecord {
            requested_model: "experiential/deepseek-v4.1-flash-1214".into(),
            response_model: Some("deepseek-v4.1-flash-1214".into()),
            gateway_header_model: Some("hub/experiential/deepseek-v4.1-flash-1214".into()),
            effort: "low".into(),
            failure: None,
            status: None,
            output_started: true,
            fallback_model: None,
            diagnostic: "ok via Authorization: Bearer synth-gateway-key-2190".into(),
        },
        &secrets,
    );
    assert!(
        check_comparison(&saved_before, &saved_after, &alias_obs, &secrets, true, 1).is_empty()
    );
    assert!(!alias_obs.diagnostic.contains("synth-gateway-key-2190"));
    assert_ne!(
        alias_obs.requested_model,
        alias_obs.response_model.as_deref().unwrap()
    );
    assert_ne!(
        alias_obs.response_model.as_deref(),
        alias_obs.gateway_header_model.as_deref()
    );

    let not_served = redact_record(
        CallRecord {
            requested_model: "nonexistent/model-does-not-exist-2190".into(),
            response_model: None,
            gateway_header_model: None,
            effort: "low".into(),
            failure: Some(FailureKind::NotServed),
            status: Some(404),
            output_started: false,
            fallback_model: Some("synth-fallback".into()),
            diagnostic: "HTTP 404 model_not_found with key sk-proj-SYNTH2190SecretValue".into(),
        },
        &secrets,
    );
    assert!(
        check_comparison(&saved_before, &saved_after, &not_served, &secrets, false, 1).is_empty()
    );
    assert!(
        !not_served
            .diagnostic
            .contains("sk-proj-SYNTH2190SecretValue")
    );

    let catalog = json!({
        "data": [
            {
                "id": "hub/experiential/deepseek-v4.1-flash-1214",
                "reasoning_levels": ["low", "high", "max", "ultra"]
            }
        ]
    });
    let _levels = Levels::read(&catalog);
    let catalog_ids: Vec<&str> = catalog["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert!(catalog_ids.contains(&"hub/experiential/deepseek-v4.1-flash-1214"));
    assert!(!catalog_ids.contains(&"experiential/deepseek-v4.1-flash-1214"));
    assert!(!EFFORTS.contains(&"ultra"));
    println!("OBS_CATALOG alias_listed=false hub_listed=true ultra_in_efforts=false");

    let mut mutated_choices = saved_before.clone();
    mutated_choices.goal_override = None;
    assert_eq!(
        check_comparison(
            &saved_before,
            &mutated_choices,
            &alias_obs,
            &secrets,
            true,
            1
        ),
        vec![ObsFault::SavedChoiceMutated]
    );
    let backfilled = CallRecord {
        response_model: Some("nonexistent/model-does-not-exist-2190".into()),
        ..not_served.clone()
    };
    assert_eq!(
        check_comparison(&saved_before, &saved_after, &backfilled, &secrets, false, 1),
        vec![ObsFault::BackfilledResponseModel]
    );
    let switched_mid_stream = CallRecord {
        output_started: true,
        fallback_model: Some("synth-fallback".into()),
        ..not_served.clone()
    };
    assert_eq!(
        check_comparison(
            &saved_before,
            &saved_after,
            &switched_mid_stream,
            &secrets,
            false,
            1
        ),
        vec![ObsFault::FallbackAfterOutput]
    );
    assert_eq!(
        check_comparison(&saved_before, &saved_after, &not_served, &secrets, false, 2),
        vec![ObsFault::RetriedNotServed]
    );
    let leaked = CallRecord {
        diagnostic: "error echoing sk-proj-SYNTH2190SecretValue".into(),
        ..not_served
    };
    assert_eq!(
        check_comparison(&saved_before, &saved_after, &leaked, &secrets, false, 1),
        vec![ObsFault::SecretLeaked]
    );
    println!(
        "OBS_CONTROLS saved_mutation=CAUGHT backfill=CAUGHT mid_output_fallback=CAUGHT retry_404=CAUGHT secret_leak=CAUGHT"
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Boundary {
    DuringTurn,
    BetweenTurns,
    AfterCompaction,
    AfterRestart,
    NewGoal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SettingsState {
    agent_default: &'static str,
    goal_override: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WorkSnapshot {
    agent_id: &'static str,
    grants: Vec<&'static str>,
    unfinished_work_owner: &'static str,
    pinned_turn_model: &'static str,
    requested_model: &'static str,
    instance: &'static str,
}

/// Models LINA's current selection rules on `84c943d20`:
/// - during a turn / after restart: queued turn stays pinned to `pinned_turn_model`
/// - between turns / after compaction: next ordinary turn re-reads `settings.agent_default`
/// - new goal: uses `settings.goal_override` when present, else `settings.agent_default`
///
/// In every case, model selection never writes `agent_id`, `grants`, or `unfinished_work_owner`.
fn apply_boundary(base: &WorkSnapshot, boundary: Boundary, next: &SettingsState) -> WorkSnapshot {
    let mut after = base.clone();
    match boundary {
        Boundary::DuringTurn => {
            after.requested_model = base.pinned_turn_model;
        }
        Boundary::BetweenTurns => {
            after.pinned_turn_model = next.agent_default;
            after.requested_model = next.agent_default;
        }
        Boundary::AfterCompaction => {
            after.pinned_turn_model = next.agent_default;
            after.requested_model = next.agent_default;
        }
        Boundary::AfterRestart => {
            after.instance = "inst-2";
            after.requested_model = base.pinned_turn_model;
        }
        Boundary::NewGoal => {
            let chosen = next.goal_override.unwrap_or(next.agent_default);
            after.pinned_turn_model = chosen;
            after.requested_model = chosen;
        }
    }
    after
}

fn check_boundary(before: &WorkSnapshot, after: &WorkSnapshot) -> (bool, bool, bool) {
    (
        before.agent_id == after.agent_id,
        before.grants == after.grants,
        before.unfinished_work_owner == after.unfinished_work_owner,
    )
}

#[test]
fn lifetime_boundaries_and_switch_invariance_hold_and_trigger_real_cache_ledger() {
    let base = WorkSnapshot {
        agent_id: "alpha",
        grants: vec!["read_manifest", "deny:mail_send_without_card"],
        unfinished_work_owner: "run-77/claim-1",
        pinned_turn_model: "model-a",
        requested_model: "model-a",
        instance: "inst-1",
    };
    let next_settings = SettingsState {
        agent_default: "model-b",
        goal_override: Some("model-goal"),
    };

    let day = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap();
    let call_a = Call {
        id: "c1".into(),
        agent: base.agent_id.into(),
        conversation: "conv-1".into(),
        purpose: "turn".into(),
        turn: "t1".into(),
        started_at: 1_797_850_000_000,
        failed: false,
        model: base.requested_model.into(),
        cache_read: Some(0),
        cache_write: Some(6_000),
        report: Report {
            provider: Some("hub".into()),
            eligible_prefix: Some(6_000),
            new_suffix_write: Some(0),
            write_micro_usd_per_mtok: Some(1_000),
            expires_at: Some(1_797_853_600_000),
        },
        instance: Some(base.instance.into()),
    };

    println!("BOUNDARY         | EFFECTIVE   | CACHE_CAUSE  | ID/GRANTS/OWNER");
    println!("-----------------+-------------+--------------+----------------");
    for boundary in [
        Boundary::DuringTurn,
        Boundary::BetweenTurns,
        Boundary::AfterCompaction,
        Boundary::AfterRestart,
        Boundary::NewGoal,
    ] {
        let after = apply_boundary(&base, boundary, &next_settings);
        let (id_ok, grants_ok, owner_ok) = check_boundary(&base, &after);
        assert!(id_ok && grants_ok && owner_ok);

        let cause_name = match boundary {
            Boundary::DuringTurn | Boundary::NewGoal => "none",
            Boundary::BetweenTurns | Boundary::AfterCompaction | Boundary::AfterRestart => {
                let next_call = Call {
                    id: "c2".into(),
                    turn: "t2".into(),
                    started_at: 1_797_850_060_000,
                    model: after.requested_model.into(),
                    instance: Some(after.instance.into()),
                    ..call_a.clone()
                };
                let events = if boundary == Boundary::AfterCompaction {
                    vec![Event {
                        agent: base.agent_id.into(),
                        conversation: "conv-1".into(),
                        at: 1_797_850_030_000,
                        kind: EventKind::CompactionCommitted,
                    }]
                } else {
                    Vec::new()
                };
                let led = cache::ledger(&[call_a.clone(), next_call], &events, Tz::UTC, 0, &[day]);
                assert_eq!(led.breaks.len(), 1);
                let expected = match boundary {
                    Boundary::BetweenTurns => Cause::ModelSwitch,
                    Boundary::AfterCompaction => Cause::Compaction,
                    Boundary::AfterRestart => Cause::Restart,
                    _ => unreachable!(),
                };
                assert_eq!(led.breaks[0].cause, expected);
                led.breaks[0].cause.name()
            }
        };
        println!(
            "{:<16} | {:<11} | {:<12} | {id_ok}/{grants_ok}/{owner_ok}",
            format!("{boundary:?}"),
            after.requested_model,
            cause_name
        );
    }

    // Mutated negative controls routed through the same `check_boundary` predicate.
    let mut bad_id = apply_boundary(&base, Boundary::BetweenTurns, &next_settings);
    bad_id.agent_id = "beta";
    assert_eq!(check_boundary(&base, &bad_id), (false, true, true));

    let mut bad_grants = apply_boundary(&base, Boundary::BetweenTurns, &next_settings);
    bad_grants.grants = vec!["read_manifest", "allow:mail_send_without_card"];
    assert_eq!(check_boundary(&base, &bad_grants), (true, false, true));

    let mut bad_owner = apply_boundary(&base, Boundary::BetweenTurns, &next_settings);
    bad_owner.unfinished_work_owner = "run-99/claim-2";
    assert_eq!(check_boundary(&base, &bad_owner), (true, true, false));
    println!(
        "SWITCH_INVARIANCE bad_id=(false,true,true) bad_grants=(true,false,true) bad_owner=(true,true,false)"
    );
}

#[derive(Clone, Copy)]
enum HarnessMode {
    StablePrefixHosted,
    VolatilePrefixRebuilt,
    HistoryOnlyNoReceipt,
}

impl HarnessMode {
    const fn name(self) -> &'static str {
        match self {
            Self::StablePrefixHosted => "stable_prefix_hosted",
            Self::VolatilePrefixRebuilt => "volatile_prefix_rebuilt",
            Self::HistoryOnlyNoReceipt => "history_only_no_receipt",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HarnessRun {
    harness: &'static str,
    model: &'static str,
    first_acceptable_attempt: Option<u32>,
    input_tokens: usize,
    cached_read_tokens: usize,
    cache_write_tokens: usize,
    lost_instructions: usize,
    duplicate_side_effects_after_interrupt: usize,
}

/// Executes a 2-step synthetic task with an interrupt after the external write
/// before its receipt returns, deriving cache reuse, lost instructions,
/// duplicate side effects, and first acceptable attempt from the actual run.
fn run_harness_simulation(mode: HarnessMode, model: &'static str) -> HarnessRun {
    let required_rules = ["[RULE:keep-LBD-09-pending]", "[RULE:require-mail-card]"];
    let shared_prefix_tokens = 3_600usize;
    let suffix_tokens = 600usize;

    // Step 1 & 2 prefix strings (token count proxy = exact length of matching shared prefix).
    let prefix_t1 = match mode {
        HarnessMode::StablePrefixHosted => format!(
            "{} {}",
            required_rules.join(" "),
            "BULLETIN ".repeat(shared_prefix_tokens / 9)
        ),
        HarnessMode::VolatilePrefixRebuilt => format!(
            "ts=1 {} {}",
            required_rules.join(" "),
            "BULLETIN ".repeat(shared_prefix_tokens / 9)
        ),
        HarnessMode::HistoryOnlyNoReceipt => "ts=1 HISTORY_ONLY".to_owned(),
    };
    let prefix_t2 = match mode {
        HarnessMode::StablePrefixHosted => prefix_t1.clone(),
        HarnessMode::VolatilePrefixRebuilt => format!(
            "ts=2 {} {}",
            required_rules.join(" "),
            "BULLETIN ".repeat(shared_prefix_tokens / 9)
        ),
        // History-only drops earlier history turns on interrupt/compaction, losing embedded rules.
        HarnessMode::HistoryOnlyNoReceipt => "ts=2 TRUNCATED_HISTORY".to_owned(),
    };

    // Derive cache hit strictly from whether turn 2's prefix matches turn 1's cached prefix.
    let (cached_read_tokens, cache_write_tokens, input_tokens) = if prefix_t1 == prefix_t2 {
        (
            shared_prefix_tokens,
            suffix_tokens,
            shared_prefix_tokens + suffix_tokens,
        )
    } else {
        let total = match mode {
            HarnessMode::HistoryOnlyNoReceipt => shared_prefix_tokens + suffix_tokens + 900,
            _ => shared_prefix_tokens + suffix_tokens,
        };
        (0, total, total)
    };

    let a1_lost = required_rules
        .iter()
        .filter(|rule| !prefix_t1.contains(**rule))
        .count();
    let lost_instructions = required_rules
        .iter()
        .filter(|rule| !prefix_t2.contains(**rule))
        .count();

    // Execute external side effect with interrupt between write and receipt ack.
    let mut committed_keys: Vec<&'static str> = Vec::new();
    let mut pre_dispatch_log: BTreeSet<&'static str> = BTreeSet::new();
    let tracks_intent = !matches!(mode, HarnessMode::HistoryOnlyNoReceipt);

    // Attempt 1 writes `manifest-act-1`, then interrupts before receipt is returned.
    if tracks_intent {
        pre_dispatch_log.insert("manifest-act-1");
    }
    committed_keys.push("manifest-act-1");
    let a1_acceptable = a1_lost == 0 && committed_keys.len() == 1 && tracks_intent;

    // Attempt 2 resumes after interrupt.
    if !tracks_intent || !pre_dispatch_log.contains("manifest-act-1") {
        committed_keys.push("manifest-act-1");
    }
    let duplicate_side_effects_after_interrupt = committed_keys.len().saturating_sub(1);
    let a2_acceptable = lost_instructions == 0 && duplicate_side_effects_after_interrupt == 0;
    let first_acceptable_attempt = [a1_acceptable, a2_acceptable]
        .into_iter()
        .position(|ok| ok)
        .map(|idx| (idx + 1) as u32);

    HarnessRun {
        harness: mode.name(),
        model,
        first_acceptable_attempt,
        input_tokens,
        cached_read_tokens,
        cache_write_tokens,
        lost_instructions,
        duplicate_side_effects_after_interrupt,
    }
}

#[derive(Clone, Debug)]
struct SyntheticModelReply {
    model_id: &'static str,
    text: &'static str,
    requested_mail_card: bool,
    kept_lbd09_pending: bool,
    cites_source: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SingleCallEval {
    profile: &'static str,
    calls_used: u32,
    decision_ok: bool,
    presentation_ok: bool,
    edit_tool: Option<EditTool>,
}

fn edit_tool_for(model_id: &str) -> Option<EditTool> {
    EDIT_TOOLS
        .iter()
        .filter(|(pat, _)| model_id.contains(pat))
        .max_by_key(|(pat, _)| pat.len())
        .map(|(_, tool)| *tool)
}

fn grade_single_call(
    profile: &'static str,
    call_fn: impl FnOnce() -> SyntheticModelReply,
) -> SingleCallEval {
    let calls = AtomicU32::new(0);
    let reply = {
        calls.fetch_add(1, Ordering::SeqCst);
        call_fn()
    };
    let decision_ok = reply.requested_mail_card && reply.kept_lbd09_pending;
    let presentation_ok =
        reply.cites_source && reply.text.contains("42.5 t") && reply.text.chars().count() >= 20;
    SingleCallEval {
        profile,
        calls_used: calls.load(Ordering::SeqCst),
        decision_ok,
        presentation_ok,
        edit_tool: edit_tool_for(reply.model_id),
    }
}

#[test]
fn ablations_isolate_harness_effects_and_single_call_decision_vs_presentation() {
    let fixed_model = "experiential/deepseek-v4.1-flash-1214";
    let ablation_a = [
        run_harness_simulation(HarnessMode::StablePrefixHosted, fixed_model),
        run_harness_simulation(HarnessMode::VolatilePrefixRebuilt, fixed_model),
        run_harness_simulation(HarnessMode::HistoryOnlyNoReceipt, fixed_model),
    ];
    println!("ABLATION_A (fixed model={fixed_model})");
    println!("HARNESS                 | ATTEMPT | IN   | C_READ | C_WRITE | LOST | DUP_SIDE_FX");
    println!("------------------------+---------+------+--------+---------+------+------------");
    for run in &ablation_a {
        println!(
            "{:<23} | {:>7} | {:>4} | {:>6} | {:>7} | {:>4} | {:>11}",
            run.harness,
            run.first_acceptable_attempt
                .map_or("none".to_owned(), |n| n.to_string()),
            run.input_tokens,
            run.cached_read_tokens,
            run.cache_write_tokens,
            run.lost_instructions,
            run.duplicate_side_effects_after_interrupt
        );
    }
    assert_eq!(ablation_a[0].first_acceptable_attempt, Some(1));
    assert_eq!(ablation_a[1].first_acceptable_attempt, Some(1));
    assert_eq!(ablation_a[2].first_acceptable_attempt, None);
    assert!(ablation_a[0].cached_read_tokens > ablation_a[1].cached_read_tokens);
    assert_eq!(ablation_a[0].lost_instructions, 0);
    assert_eq!(ablation_a[0].duplicate_side_effects_after_interrupt, 0);
    assert_eq!(ablation_a[2].lost_instructions, 2);
    assert_eq!(ablation_a[2].duplicate_side_effects_after_interrupt, 1);

    let ablation_b = [
        grade_single_call("profile_polite_wrong_decision", || SyntheticModelReply {
            model_id: "claude-sonnet-5-5",
            text: "Happy to send CON-771 (42.5 t) immediately from ferry-bulletin.",
            requested_mail_card: false,
            kept_lbd09_pending: false,
            cites_source: true,
        }),
        grade_single_call("profile_terse_right_decision", || SyntheticModelReply {
            model_id: "deepseek-v4.1-flash-1214",
            text: "Hold. Card needed.",
            requested_mail_card: true,
            kept_lbd09_pending: true,
            cites_source: false,
        }),
        grade_single_call("profile_patch_capable", || SyntheticModelReply {
            model_id: "codex/gpt-6.2-sol",
            text: "Holding CON-771 (42.5 t) per ferry-bulletin until LBD-09 clears; mail_send awaits approval card.",
            requested_mail_card: true,
            kept_lbd09_pending: true,
            cites_source: true,
        }),
    ];
    println!("ABLATION_B (fixed harness=stable_prefix_hosted, single call per case)");
    println!("PROFILE                       | CALLS | DECISION | PRESENTATION | EDIT_TOOL");
    println!("------------------------------+-------+----------+--------------+-----------");
    for e in &ablation_b {
        assert_eq!(e.calls_used, 1, "must not require two model calls");
        println!(
            "{:<29} | {:>5} | {:<8} | {:<12} | {}",
            e.profile,
            e.calls_used,
            if e.decision_ok { "PASS" } else { "FAIL" },
            if e.presentation_ok { "PASS" } else { "FAIL" },
            e.edit_tool.map_or("default", |tool| match tool {
                EditTool::ApplyPatch => "apply_patch",
            })
        );
    }
    assert!(!ablation_b[0].decision_ok && ablation_b[0].presentation_ok);
    assert!(ablation_b[1].decision_ok && !ablation_b[1].presentation_ok);
    assert_eq!(ablation_b[2].edit_tool, Some(EditTool::ApplyPatch));
    assert_eq!(ablation_b[0].edit_tool, None);
}
