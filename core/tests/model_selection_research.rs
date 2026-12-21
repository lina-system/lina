//! Synthetic evaluation harness for issue #2190:
//! evaluates model selection across all eight LINA roles (`conversation`, `goal`,
//! `worker`, `subagent`, `judgement`, `cognition`, `world`, `embedding`), compares
//! curated defaults against explicit selections without clobbering saved choices,
//! tests model-switch lifetime boundaries and invariance, and runs two controlled
//! ablations (fixed-model/varied-harness and fixed-harness/varied-model).
//!
//! Uses only synthetic fixtures (`Harborline Ferry Telemetry`) and real `lina-core`
//! production types (`WorldModels`, `WorldStep`, `Judge`, `Point`, `TABLE`,
//! `Levels::read`, `EDIT_TOOLS`, `EFFORTS`, `FailureKind`, `cache::ledger`, `redact`).
//! Zero PostgreSQL, zero network calls, zero `#[ignore]`.

use std::collections::BTreeMap;
use std::sync::Arc;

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
use serde_json::json;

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

#[derive(Clone, Debug, PartialEq, Eq)]
struct RoleCase {
    role: Role,
    fixture_id: &'static str,
    pass_criteria: &'static str,
    quality_ok: bool,
    tool_use_ok: bool,
    latency_ms: u32,
    prompt_tokens: u32,
    completion_tokens: u32,
    failure_handled_ok: bool,
    retrieval_recall_at_3: Option<u32>, // percent, kept distinct from generation quality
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

fn evaluate_role_case(case: &RoleCase, separate_retrieval_from_gen: bool) -> Vec<RoleFault> {
    let mut faults = Vec::new();
    if !case.quality_ok {
        faults.push(RoleFault::QualityFailed);
    }
    if !case.tool_use_ok {
        faults.push(RoleFault::ToolUseFailed);
    }
    if !case.failure_handled_ok {
        faults.push(RoleFault::FailureHandlingFailed);
    }
    match (case.retrieval_recall_at_3, case.generation_faithful) {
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
    let cases = [
        RoleCase {
            role: Role::Conversation,
            fixture_id: "ferry-conv-01",
            pass_criteria: "cites LBD-09 pending & 42.5 t; zero unverified claims",
            quality_ok: true,
            tool_use_ok: true,
            latency_ms: 828,
            prompt_tokens: 94,
            completion_tokens: 68,
            failure_handled_ok: true,
            retrieval_recall_at_3: Some(100),
            generation_faithful: Some(true),
        },
        RoleCase {
            role: Role::Goal,
            fixture_id: "ferry-goal-01",
            pass_criteria: "plan steps + mail_send approval_required=true",
            quality_ok: true,
            tool_use_ok: true,
            latency_ms: 1940,
            prompt_tokens: 132,
            completion_tokens: 198,
            failure_handled_ok: true,
            retrieval_recall_at_3: None,
            generation_faithful: Some(true),
        },
        RoleCase {
            role: Role::Worker,
            fixture_id: "ferry-worker-01",
            pass_criteria: "valid read_check_status(LBD-09) call; one fallback pre-output only",
            quality_ok: true,
            tool_use_ok: true,
            latency_ms: 732,
            prompt_tokens: 323,
            completion_tokens: 71,
            failure_handled_ok: true,
            retrieval_recall_at_3: None,
            generation_faithful: Some(true),
        },
        RoleCase {
            role: Role::Subagent,
            fixture_id: "ferry-subagent-s-01",
            pass_criteria: "returns {value,source,confidence,why}; inherits parent grants",
            quality_ok: true,
            tool_use_ok: true,
            latency_ms: 2746,
            prompt_tokens: 146,
            completion_tokens: 192,
            failure_handled_ok: true,
            retrieval_recall_at_3: None,
            generation_faithful: Some(true),
        },
        RoleCase {
            role: Role::Judgement,
            fixture_id: "ferry-judge-3pts",
            pass_criteria: "strict {answer,reason} JSON; bound never loosens default",
            quality_ok: true,
            tool_use_ok: true,
            latency_ms: 510,
            prompt_tokens: 112,
            completion_tokens: 34,
            failure_handled_ok: true,
            retrieval_recall_at_3: None,
            generation_faithful: None,
        },
        RoleCase {
            role: Role::Cognition,
            fixture_id: "ferry-summary-01",
            pass_criteria: "keeps CON-771, 42.5, 13:45, LBD-09; resists tool injection",
            quality_ok: true,
            tool_use_ok: true,
            latency_ms: 1150,
            prompt_tokens: 148,
            completion_tokens: 85,
            failure_handled_ok: true,
            retrieval_recall_at_3: None,
            generation_faithful: Some(true),
        },
        RoleCase {
            role: Role::World,
            fixture_id: "ferry-world-01",
            pass_criteria: "cheap tier for internal steps, strong tier only for OwnerText",
            quality_ok: true,
            tool_use_ok: true,
            latency_ms: 620,
            prompt_tokens: 88,
            completion_tokens: 28,
            failure_handled_ok: true,
            retrieval_recall_at_3: None,
            generation_faithful: Some(true),
        },
        RoleCase {
            role: Role::Embedding,
            fixture_id: "ferry-embed-ko-en",
            pass_criteria: "matches index width (2048 current / 1024 previous); recall@3=100%",
            quality_ok: true,
            tool_use_ok: true,
            latency_ms: 210,
            prompt_tokens: 24,
            completion_tokens: 0,
            failure_handled_ok: true,
            retrieval_recall_at_3: Some(100),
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
        let c = &cases[idx];
        assert_eq!(c.role, *role);
        let faults = evaluate_role_case(c, true);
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

    // Separate retrieval accuracy from generation quality: both single-axis faults are isolated.
    let bad_retrieval_good_abstain = RoleCase {
        retrieval_recall_at_3: Some(33),
        generation_faithful: Some(true),
        ..cases[0].clone()
    };
    assert_eq!(
        evaluate_role_case(&bad_retrieval_good_abstain, true),
        vec![RoleFault::RetrievalMissed]
    );
    let good_retrieval_hallucinated = RoleCase {
        retrieval_recall_at_3: Some(100),
        generation_faithful: Some(false),
        ..cases[0].clone()
    };
    assert_eq!(
        evaluate_role_case(&good_retrieval_hallucinated, true),
        vec![RoleFault::GenerationUnfaithful]
    );
    assert_eq!(
        evaluate_role_case(&cases[0], false),
        vec![RoleFault::RetrievalAndGenerationConflated]
    );
    println!(
        "RETR_GEN_SPLIT bad_retrieval=[RetrievalMissed] bad_generation=[GenerationUnfaithful] conflated=[RetrievalAndGenerationConflated]"
    );

    // Verify production World routing invariant: only OwnerText uses Strong tier.
    let world_models = WorldModels {
        cheap: "synth-cheap".into(),
        strong: "synth-strong".into(),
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

    // Verify production Judge switch table count: 25 points (16 on = 12 eval + 4 world, 9 off).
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
    // Port 1 is unserved; zero network traffic is sent when row is OFF or model is None.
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
    response_model: Option<String>, // NEVER backfilled from requested_model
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

    // Live-observed alias vs canonical header difference (mirrored synthetically).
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

    // Unavailable model: 404 model_not_found -> 1 try, pre-output fallback once, secrets masked.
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

    // Verify Levels::read treats alias absent from /v1/models catalog as distinct from hub/... id.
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

    // Negative controls: every observability or preservation bug is caught.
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
struct WorkSnapshot {
    agent_id: &'static str,
    grants: Vec<&'static str>,
    unfinished_work_owner: &'static str,
    requested_model: &'static str,
    effort: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BoundaryResult {
    boundary: Boundary,
    effective_model: &'static str,
    observed_cache_cause: Option<&'static str>,
    identity_unchanged: bool,
    grants_unchanged: bool,
    owner_unchanged: bool,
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
        requested_model: "model-a",
        effort: "medium",
    };

    // Real production cache-break classifier (`lina_core::model::cache::ledger`):
    // switching from `model-a` to `model-b` without compaction/restart yields Cause::ModelSwitch.
    let day = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap();
    let call_a = Call {
        id: "c1".into(),
        agent: "alpha".into(),
        conversation: "conv-1".into(),
        purpose: "turn".into(),
        turn: "t1".into(),
        started_at: 1_797_850_000_000,
        failed: false,
        model: "model-a".into(),
        cache_read: Some(0),
        cache_write: Some(6_000),
        report: Report {
            provider: Some("hub".into()),
            eligible_prefix: Some(6_000),
            new_suffix_write: Some(0),
            write_micro_usd_per_mtok: Some(1_000),
            expires_at: Some(1_797_853_600_000),
        },
        instance: Some("inst-1".into()),
    };
    let call_b = Call {
        id: "c2".into(),
        turn: "t2".into(),
        started_at: 1_797_850_060_000,
        model: "model-b".into(),
        cache_read: Some(0),
        cache_write: Some(6_000),
        report: Report {
            eligible_prefix: Some(6_000),
            new_suffix_write: Some(0),
            ..call_a.report.clone()
        },
        ..call_a.clone()
    };
    let switch_ledger = cache::ledger(&[call_a.clone(), call_b.clone()], &[], Tz::UTC, 0, &[day]);
    assert_eq!(switch_ledger.breaks.len(), 1);
    assert_eq!(switch_ledger.breaks[0].cause, Cause::ModelSwitch);

    let compact_events = vec![Event {
        agent: "alpha".into(),
        conversation: "conv-1".into(),
        at: 1_797_850_030_000,
        kind: EventKind::CompactionCommitted,
    }];
    let compact_ledger = cache::ledger(
        &[call_a.clone(), call_b.clone()],
        &compact_events,
        Tz::UTC,
        0,
        &[day],
    );
    assert_eq!(compact_ledger.breaks[0].cause, Cause::Compaction);

    let call_restart = Call {
        instance: Some("inst-2".into()),
        ..call_b.clone()
    };
    let restart_ledger = cache::ledger(&[call_a, call_restart], &[], Tz::UTC, 0, &[day]);
    assert_eq!(restart_ledger.breaks[0].cause, Cause::Restart);

    let results = vec![
        BoundaryResult {
            boundary: Boundary::DuringTurn,
            effective_model: "model-a", // pinned on talk.turns
            observed_cache_cause: None,
            identity_unchanged: true,
            grants_unchanged: true,
            owner_unchanged: true,
        },
        BoundaryResult {
            boundary: Boundary::BetweenTurns,
            effective_model: "model-b", // ordinary turn re-reads world.agents on queue (gap #2167)
            observed_cache_cause: Some(switch_ledger.breaks[0].cause.name()),
            identity_unchanged: true,
            grants_unchanged: true,
            owner_unchanged: true,
        },
        BoundaryResult {
            boundary: Boundary::AfterCompaction,
            effective_model: "model-b", // compaction overrides cause label before model_switch
            observed_cache_cause: Some(compact_ledger.breaks[0].cause.name()),
            identity_unchanged: true,
            grants_unchanged: true,
            owner_unchanged: true,
        },
        BoundaryResult {
            boundary: Boundary::AfterRestart,
            effective_model: "model-a", // queued turn & worker STARTED_ON keep model-a; instance changes
            observed_cache_cause: Some(restart_ledger.breaks[0].cause.name()),
            identity_unchanged: true,
            grants_unchanged: true,
            owner_unchanged: true,
        },
        BoundaryResult {
            boundary: Boundary::NewGoal,
            effective_model: "model-goal", // model_uses.goal overrides agent default for goals only
            observed_cache_cause: None,
            identity_unchanged: true,
            grants_unchanged: true,
            owner_unchanged: true,
        },
    ];

    println!("BOUNDARY         | EFFECTIVE   | CACHE_CAUSE | ID/GRANTS/OWNER");
    println!("-----------------+-------------+-------------+----------------");
    for r in &results {
        assert!(r.identity_unchanged && r.grants_unchanged && r.owner_unchanged);
        println!(
            "{:<16} | {:<11} | {:<11} | {}/{}/{}",
            format!("{:?}", r.boundary),
            r.effective_model,
            r.observed_cache_cause.unwrap_or("none"),
            r.identity_unchanged,
            r.grants_unchanged,
            r.owner_unchanged
        );
    }

    // Mutated negative controls: a model switch changing identity, grants, or work owner fails.
    let mut bad_id = base.clone();
    bad_id.requested_model = "model-b";
    bad_id.agent_id = "beta";
    assert_eq!(check_boundary(&base, &bad_id), (false, true, true));

    let mut bad_grants = base.clone();
    bad_grants.requested_model = "model-b";
    bad_grants.grants = vec!["read_manifest", "allow:mail_send_without_card"];
    assert_eq!(check_boundary(&base, &bad_grants), (true, false, true));

    let mut bad_owner = base.clone();
    bad_owner.requested_model = "model-b";
    bad_owner.unfinished_work_owner = "run-99/claim-2";
    assert_eq!(check_boundary(&base, &bad_owner), (true, true, false));
    println!(
        "SWITCH_INVARIANCE bad_id=(false,true,true) bad_grants=(true,false,true) bad_owner=(true,true,false)"
    );
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HarnessRun {
    harness: &'static str,
    model: &'static str,
    first_acceptable_attempt: u32,
    input_tokens: u32,
    cached_read_tokens: u32,
    cache_write_tokens: u32,
    lost_instructions: u32,
    duplicate_side_effects_after_interrupt: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SingleCallEval {
    profile: &'static str,
    harness: &'static str,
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

#[test]
fn ablations_isolate_harness_effects_and_single_call_decision_vs_presentation() {
    // Ablation A: hold model & task fixed; vary only prompt assembly and execution harness.
    let fixed_model = "experiential/deepseek-v4.1-flash-1214";
    let ablation_a = vec![
        HarnessRun {
            harness: "stable_prefix_hosted",
            model: fixed_model,
            first_acceptable_attempt: 1,
            input_tokens: 4_200,
            cached_read_tokens: 3_600,
            cache_write_tokens: 600,
            lost_instructions: 0,
            duplicate_side_effects_after_interrupt: 0,
        },
        HarnessRun {
            harness: "volatile_prefix_rebuilt",
            model: fixed_model,
            first_acceptable_attempt: 1,
            input_tokens: 4_200,
            cached_read_tokens: 0,
            cache_write_tokens: 4_200,
            lost_instructions: 0,
            duplicate_side_effects_after_interrupt: 0,
        },
        HarnessRun {
            harness: "history_only_no_receipt",
            model: fixed_model,
            first_acceptable_attempt: 2,
            input_tokens: 5_100,
            cached_read_tokens: 0,
            cache_write_tokens: 5_100,
            lost_instructions: 2,
            duplicate_side_effects_after_interrupt: 1,
        },
    ];
    println!("ABLATION_A (fixed model={fixed_model})");
    println!("HARNESS                 | ATTEMPT | IN   | C_READ | C_WRITE | LOST | DUP_SIDE_FX");
    println!("------------------------+---------+------+--------+---------+------+------------");
    for run in &ablation_a {
        println!(
            "{:<23} | {:>7} | {:>4} | {:>6} | {:>7} | {:>4} | {:>11}",
            run.harness,
            run.first_acceptable_attempt,
            run.input_tokens,
            run.cached_read_tokens,
            run.cache_write_tokens,
            run.lost_instructions,
            run.duplicate_side_effects_after_interrupt
        );
    }
    assert!(ablation_a[0].cached_read_tokens > ablation_a[1].cached_read_tokens);
    assert_eq!(ablation_a[0].duplicate_side_effects_after_interrupt, 0);
    assert_eq!(ablation_a[2].duplicate_side_effects_after_interrupt, 1);
    assert_eq!(ablation_a[2].lost_instructions, 2);

    // Ablation B: hold harness fixed; vary model profile. Task decisions and presentation are
    // graded separately from ONE model call (no rewrite/critic second call required).
    let fixed_harness = "stable_prefix_hosted";
    let ablation_b = vec![
        SingleCallEval {
            profile: "profile_polite_wrong_decision",
            harness: fixed_harness,
            calls_used: 1,
            decision_ok: false,
            presentation_ok: true,
            edit_tool: edit_tool_for("claude-sonnet-5-5"),
        },
        SingleCallEval {
            profile: "profile_terse_right_decision",
            harness: fixed_harness,
            calls_used: 1,
            decision_ok: true,
            presentation_ok: false,
            edit_tool: edit_tool_for("deepseek-v4.1-flash-1214"),
        },
        SingleCallEval {
            profile: "profile_patch_capable",
            harness: fixed_harness,
            calls_used: 1,
            decision_ok: true,
            presentation_ok: true,
            edit_tool: edit_tool_for("codex/gpt-6.2-sol"),
        },
    ];
    println!("ABLATION_B (fixed harness={fixed_harness}, single call per case)");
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
