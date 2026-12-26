//! Integration tests for the inner deriver job (`lina#568`, migration `0376`).
//!
//! Covers schema/RLS/holder isolation, cursor/queue/dedup/eligibility, single tool-free `WorldClient`
//! calls recorded in `public.model_calls`, cut/invalid retry bounds, lease-based resume after
//! interruption, no-model fallback, active-hours timers without polling, explicit correction replay
//! (distinct from bare wishes and apologies), same-transaction correction races, and forget/delete
//! withdrawal parity.

use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use chrono_tz::Tz;
use lina_core::application::affection;
use lina_core::application::inner_deriver::{self, AppraisalConfig, StepOutcome};
use lina_core::memory::bonds::{BondEventInput, EventKind, MoodName, MoodPace, MoodStrength};
use lina_core::memory::inner::{self, InnerSource, InnerState, NewInnerNote, OWNER_PERSON_ID};
use lina_core::memory::inner_deriver::{
    self as deriver_store, DeriverEventKind, JobState, NewDeriverJob, NewTimer, TimerKind,
};
use lina_core::model::Magpie as Gateway;
use lina_core::model::world::WorldClient;
use lina_core::store::{AgentId, Store};
use lina_core::world::models::WorldModels;
use lina_mock_magpie::{Magpie, Reply};
use serde_json::{Value, json};
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::*;

pub(super) fn ts(rfc3339: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(rfc3339).unwrap().to_utc()
}

pub(super) async fn seed_agent(owner: &Client, agent: &str, persona: &str) {
    owner
        .execute(
            "INSERT INTO world.agents (agent_id, display_name, specialty, persona, model, reasoning_effort, timezone, context_window)
             VALUES ($1, $1, 'General', $2, 'cheap-world', 'low', 'UTC', 4000)
             ON CONFLICT (agent_id) DO NOTHING",
            &[&agent, &persona],
        )
        .await
        .unwrap();
}

pub(super) async fn seed_conv(owner: &Client, agent: &str, holder: &str, kind: &str) -> Uuid {
    let conv_id = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, holder, kind, system_prompt)
             VALUES ($1, $2, $3, $4, 'BASE')",
            &[&conv_id, &agent, &holder, &kind],
        )
        .await
        .unwrap();
    conv_id
}

#[expect(
    clippy::too_many_arguments,
    reason = "test fixture inserts one turn and message row directly"
)]
pub(super) async fn seed_turn_and_msg(
    owner: &Client,
    agent: &str,
    holder: &str,
    conv_id: Uuid,
    uid: &str,
    state: &str,
    speaker: &str,
    content: &str,
    native: Value,
    at: DateTime<Utc>,
) -> (i64, String, Uuid) {
    let turn = Uuid::new_v4();
    let role = if speaker == "owner" {
        "user"
    } else {
        "assistant"
    };
    let at_sys: std::time::SystemTime = at.into();
    owner
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, $2, $3, $4, 'cheap-world', 'low')",
            &[&turn, &agent, &conv_id, &state],
        )
        .await
        .unwrap();
    let row = owner
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, holder, session_id, conversation_id, turn_id,
                 role, speaker, scope, content, content_sha256, ts, native)
             VALUES ($1, 'agent', $2, $3, $4, $4, $5, $6, $7, 'agent', $8,
                 encode(sha256(convert_to($8, 'UTF8')), 'hex'), $9, $10)
             RETURNING message_id, message_id::text || ':' || xmin::text",
            &[
                &uid,
                &agent,
                &holder,
                &conv_id.to_string(),
                &turn,
                &role,
                &speaker,
                &content,
                &at_sys,
                &native,
            ],
        )
        .await
        .unwrap();
    (row.get(0), row.get(1), turn)
}

fn mock_world_client(magpie: &Magpie, store: Store) -> WorldClient {
    let gateway = Arc::new(
        Gateway::new(&magpie.base_url(), "synthetic-magpie-key")
            .unwrap()
            .recording(store.clone()),
    );
    WorldClient::new(
        gateway,
        WorldModels {
            cheap: "cheap-world".into(),
            strong: "strong-world".into(),
            cheap_effort: None,
        },
        store,
    )
}

/// Waits until the mock gateway has been asked `calls` times.
pub(super) async fn until_asked(magpie: &Magpie, calls: usize) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while magpie.requests().len() < calls {
        assert!(std::time::Instant::now() < deadline, "no call {calls}");
        tokio::task::yield_now().await;
    }
}

fn usage(cost: f64) -> Value {
    json!({"prompt_tokens": 20, "completion_tokens": 12, "total_tokens": 32, "cost": cost})
}

#[tokio::test]
async fn inner_deriver_schema_rls_holder_isolation_and_no_numeric_columns() {
    let (db, owner) = open_world("inner_deriver_isolation").await;
    seed_agent(&owner, "alpha", "Calm and attentive.").await;
    seed_agent(&owner, "beta", "Direct and terse.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let beta = AgentId::new("beta");

    let bad_cols = q2::<String, String>(
        &owner,
        "SELECT table_name, column_name
         FROM information_schema.columns
         WHERE table_schema = 'memory'
           AND table_name IN ('inner_deriver_jobs', 'inner_deriver_cursors', 'inner_deriver_timers')
           AND (
               column_name ~* '(score|strength|weight|rating|intensity|valence|content|transcript|prompt)'
               OR data_type IN ('numeric', 'real', 'double precision')
           )",
        &[],
    )
    .await;
    assert!(bad_cols.is_empty(), "unexpected columns: {bad_cols:?}");

    let world_refs = q1::<String>(
        &owner,
        "SELECT p.proname
         FROM pg_proc p
         JOIN pg_namespace n ON n.oid = p.pronamespace
         WHERE (n.nspname = 'world' OR (n.nspname = 'memory' AND p.proname ~ '(^bond_|taste|friendship|peer_updates|withheld_mood)'))
           AND (p.prosrc ILIKE '%inner_notes%' OR p.prosrc ILIKE '%inner_deriver%')",
        &[],
    )
    .await;
    assert!(
        world_refs.is_empty(),
        "world must not touch inner tables: {world_refs:?}"
    );

    let alpha_client = agent(&db, "alpha").await;
    refused! { &alpha_client, SqlState::INSUFFICIENT_PRIVILEGE =>
        "INSERT INTO memory.inner_deriver_jobs (agent_id, person_id, episode_key, source_kind, source_timer_key, event_kind, occurred_at, observed_on) VALUES ('alpha', 'owner', 'e1', 'timer', 't1', 'after_gap', now(), current_date)";
        "UPDATE memory.inner_deriver_jobs SET state = 'done'";
        "DELETE FROM memory.inner_deriver_jobs";
        "INSERT INTO memory.inner_deriver_cursors (agent_id, person_id, stream, last_message_id) VALUES ('alpha', 'owner', 'app', 1)";
        "INSERT INTO memory.inner_deriver_timers (agent_id, person_id, timer_kind, timer_key, due_at) VALUES ('alpha', 'owner', 'no_answer', 'k1', now())";
    }

    let conv_a = seed_conv(&owner, "alpha", "owner", "app").await;
    let at = ts("2026-12-22T10:00:00Z");
    let (msg_a, rev_a, _) = seed_turn_and_msg(
        &owner,
        "alpha",
        "owner",
        conv_a,
        "iso-a1",
        "complete",
        "owner",
        "Thanks for the careful check.",
        json!({}),
        at,
    )
    .await;

    let second_pid: i64 = one(
        &owner,
        "INSERT INTO memory.people (name, owner) VALUES ('Other Holder', false) RETURNING person_id",
        &[],
    )
    .await;
    let roster_holder = format!("roster:{second_pid}");
    let conv_r = seed_conv(&owner, "alpha", &roster_holder, "app").await;
    let (msg_r, rev_r, _) = seed_turn_and_msg(
        &owner,
        "alpha",
        &roster_holder,
        conv_r,
        "iso-r1",
        "complete",
        "owner",
        "Hello from roster holder.",
        json!({}),
        at,
    )
    .await;

    let enq = inner_deriver::enqueue_event(
        &store,
        &alpha,
        &NewDeriverJob {
            person_id: OWNER_PERSON_ID.to_owned(),
            episode_key: "msg:iso-a1".to_owned(),
            source: InnerSource::Message {
                message_id: msg_a,
                revision: rev_a.clone(),
            },
            event_kind: DeriverEventKind::Message,
            occurred_at: at,
            observed_on: at.date_naive(),
            due_at: at,
            max_attempts: 3,
        },
    )
    .await
    .unwrap();
    assert!(enq.inserted);

    let beta_jobs = store
        .scoped(&beta, async |tx| {
            deriver_store::list_jobs_for_person(tx, OWNER_PERSON_ID).await
        })
        .await
        .unwrap();
    assert!(beta_jobs.is_empty());

    let roster_client = agent(&db, "alpha").await;
    roster_client
        .execute(
            "SELECT set_config('lina.holder', $1, false)",
            &[&roster_holder],
        )
        .await
        .unwrap();
    assert_eq!(
        count_of(
            &roster_client,
            "SELECT count(*) FROM memory.inner_deriver_jobs",
            &[]
        )
        .await,
        0
    );
    let cross_enq = roster_client
        .execute(
            "SELECT * FROM memory.enqueue_inner_deriver_job($1, 'cross', 'message', $2, $3, NULL, NULL, 'message', now(), current_date, now(), 3)",
            &[&roster_holder, &msg_a, &rev_a],
        )
        .await
        .unwrap_err();
    assert_eq!(cross_enq.code(), Some(&SqlState::CHECK_VIOLATION));

    // No holder takes a note, a job or a bond event back, the message's own included.
    for call in [
        "SELECT memory.withdraw_inner_for_correction('owner', $1, now())",
        "SELECT memory.bond_withdraw_for_correction('owner', $1, now())",
    ] {
        let refused = roster_client.execute(call, &[&msg_a]).await.unwrap_err();
        assert_eq!(
            refused.code(),
            Some(&SqlState::UNDEFINED_FUNCTION),
            "{call}"
        );
    }

    // Roster holder can enqueue its own message without leaking to owner.
    roster_client
        .execute(
            "SELECT * FROM memory.enqueue_inner_deriver_job($1, 'msg:iso-r1', 'message', $2, $3, NULL, NULL, 'message', now(), current_date, now(), 3)",
            &[&roster_holder, &msg_r, &rev_r],
        )
        .await
        .unwrap();
    assert_eq!(
        count_of(
            &alpha_client,
            "SELECT count(*) FROM memory.inner_deriver_jobs",
            &[]
        )
        .await,
        1
    );
}

#[tokio::test]
async fn inner_deriver_queue_cursor_dedup_eligibility_and_ledger_recording() {
    let (db, owner) = open_world("inner_deriver_queue_happy").await;
    seed_agent(
        &owner,
        "alpha",
        "Observant keeper who takes teasing lightly.",
    )
    .await;
    seed_agent(&owner, "beta", "Secret sibling beta state.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let beta = AgentId::new("beta");
    let at = ts("2026-12-22T12:00:00Z");

    // Seed beta's bond phrase so we verify it never enters alpha's appraisal prompt.
    store
        .scoped(&beta, async |tx| {
            let mut ev = BondEventInput::deriver_reading(
                EventKind::RoughWords,
                "beta-secret",
                at.date_naive(),
                at,
            );
            ev.about_phrase = Some("BETA_SECRET_MARKER".to_owned());
            affection::apply(tx, &ev).await.unwrap();
            Ok(())
        })
        .await
        .unwrap();

    // Seed one held inner note for alpha to confirm it is supplied and releasable via let_go_ids.
    let prior_note = store
        .scoped(&alpha, async |tx| {
            Ok(inner::record(
                tx,
                &NewInnerNote {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    source: InnerSource::Timer("seed:1".to_owned()),
                    felt: "briefly unsure".to_owned(),
                    plain_unsaid: "I wondered if the tone was rushed.".to_owned(),
                    held: "kept wondering about the earlier haste".to_owned(),
                    written_at: Some(at - TimeDelta::hours(2)),
                },
            )
            .await
            .unwrap())
        })
        .await
        .unwrap();

    let app_conv = seed_conv(&owner, "alpha", "owner", "app").await;
    let goal_conv = seed_conv(&owner, "alpha", "owner", "goal").await;

    // Context assistant message before owner message (labelled "agent", native = NULL like talk/lines.rs).
    let (ctx_msg, _, _) = seed_turn_and_msg(
        &owner,
        "alpha",
        "owner",
        app_conv,
        "ctx-a1",
        "complete",
        "agent",
        "I lined up the notes cleanly.",
        json!({}),
        at - TimeDelta::minutes(5),
    )
    .await;
    owner
        .execute(
            "UPDATE talk.messages SET native = NULL WHERE message_id = $1",
            &[&ctx_msg],
        )
        .await
        .unwrap();

    // Protected and routine messages before an eligible owner message must not leak into context.
    seed_turn_and_msg(
        &owner,
        "alpha",
        "owner",
        app_conv,
        "ctx-prot",
        "complete",
        "owner",
        "PROTECTED_CONTEXT_MARKER",
        json!({"answers": "approval-1"}),
        at - TimeDelta::minutes(3),
    )
    .await;
    let (_, _, ctx_routine_turn) = seed_turn_and_msg(
        &owner,
        "alpha",
        "owner",
        app_conv,
        "ctx-rout",
        "complete",
        "owner",
        "ROUTINE_CONTEXT_MARKER",
        json!({}),
        at - TimeDelta::minutes(2),
    )
    .await;
    let ctx_routine_id = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO public.routines (routine_id, keeper, conversation_id, name, cron, zone, prompt, state, next_due)
             VALUES ($1, 'alpha', $2, 'ctx-r', '0 8 * * *', 'UTC', 'check', 'on', '2030-01-01T08:00:00Z')",
            &[&ctx_routine_id, &app_conv],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO public.fires (routine_id, slot, missed, turn_id, fired_at, dispatch, routine_revision)
             VALUES ($1, now(), 0, $2, now(), 'ended', 1)",
            &[&ctx_routine_id, &ctx_routine_turn],
        )
        .await
        .unwrap();

    // Eligible completed owner message.
    let (ok_msg, ok_rev, _) = seed_turn_and_msg(
        &owner,
        "alpha",
        "owner",
        app_conv,
        "ok-1#1",
        "complete",
        "owner",
        "Oh sure, Mr. Perfect archivist.",
        json!({}),
        at,
    )
    .await;

    // Ineligible messages that must ALL be skipped.
    seed_turn_and_msg(
        &owner,
        "alpha",
        "owner",
        app_conv,
        "prot-1",
        "complete",
        "owner",
        "Answer task ref.",
        json!({"ref": {"kind": "item", "id": Uuid::new_v4().to_string()}}),
        at + TimeDelta::seconds(1),
    )
    .await;
    seed_turn_and_msg(
        &owner,
        "alpha",
        "owner",
        goal_conv,
        "goal-1",
        "complete",
        "owner",
        "GOAL_SECRET_MARKER",
        json!({}),
        at + TimeDelta::seconds(2),
    )
    .await;
    let (_, _, routine_turn) = seed_turn_and_msg(
        &owner,
        "alpha",
        "owner",
        app_conv,
        "rout-1",
        "complete",
        "owner",
        "Routine wake prompt.",
        json!({}),
        at + TimeDelta::seconds(3),
    )
    .await;
    let routine_id = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO public.routines (routine_id, keeper, conversation_id, name, cron, zone, prompt, state, next_due)
             VALUES ($1, 'alpha', $2, 'r1', '0 9 * * *', 'UTC', 'check', 'on', '2030-01-01T09:00:00Z')",
            &[&routine_id, &app_conv],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO public.fires (routine_id, slot, missed, turn_id, fired_at, dispatch, routine_revision)
             VALUES ($1, now(), 0, $2, now(), 'ended', 1)",
            &[&routine_id, &routine_turn],
        )
        .await
        .unwrap();
    seed_turn_and_msg(
        &owner,
        "alpha",
        "owner",
        app_conv,
        "run-1",
        "running",
        "owner",
        "Still streaming reply.",
        json!({}),
        at + TimeDelta::seconds(4),
    )
    .await;
    let (forgotten_msg, _, _) = seed_turn_and_msg(
        &owner,
        "alpha",
        "owner",
        app_conv,
        "fgt-1",
        "complete",
        "owner",
        "Forgotten message.",
        json!({}),
        at + TimeDelta::seconds(5),
    )
    .await;
    owner
        .execute(
            "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
            &[&forgotten_msg],
        )
        .await
        .unwrap();

    let cfg = AppraisalConfig::default();
    let scan =
        inner_deriver::enqueue_new_owner_messages(&store, &alpha, OWNER_PERSON_ID, "app", at, cfg)
            .await
            .unwrap();
    assert_eq!(scan.enqueued, 1);
    assert_eq!(scan.skipped_ineligible, 4); // ctx-prot + ctx-rout + protected + routine; goal/running/forgotten filtered in SQL

    // Cross-session/restatement dedup: same canonical episode_key returns inserted=false.
    let dup = inner_deriver::enqueue_event(
        &store,
        &alpha,
        &NewDeriverJob {
            person_id: OWNER_PERSON_ID.to_owned(),
            episode_key: "msg:ok-1".to_owned(),
            source: InnerSource::Message {
                message_id: ok_msg,
                revision: ok_rev.clone(),
            },
            event_kind: DeriverEventKind::Message,
            occurred_at: at,
            observed_on: at.date_naive(),
            due_at: at,
            max_attempts: 3,
        },
    )
    .await
    .unwrap();
    assert!(!dup.inserted);

    // Representative teasing response.
    let answer_json = json!({
        "kind": "teasing",
        "about": "playful archivist jab",
        "expected": "ordinary banter",
        "felt": "briefly flustered by the teasing",
        "plain_unsaid": "That playful jab caught me off guard.",
        "held": "amused by the archivist nickname",
        "let_go_ids": [prior_note],
        "heavy_news": false,
        "reluctance": false
    })
    .to_string();
    let magpie = Magpie::start(vec![Reply::Stream(vec![answer_json], Some(usage(0.0007)))]);
    let client = mock_world_client(&magpie, store.clone());

    let step = inner_deriver::run_once(&store, Some(&client), &alpha, OWNER_PERSON_ID, at, cfg)
        .await
        .unwrap();
    let (job_id, req_id, note_id, bond_entry_id) = match step {
        StepOutcome::Committed {
            job_id,
            request_id,
            note_id,
            bond_entry_id,
            kind,
            released_ids,
            ..
        } => {
            assert_eq!(kind, Some(EventKind::Teasing));
            assert_eq!(released_ids, vec![prior_note]);
            (job_id, request_id, note_id, bond_entry_id.unwrap())
        }
        other => panic!("expected Committed, got {other:?}"),
    };

    // Inspect request sent to mock gateway: definitions present, no tools, no other agent/goal leak.
    let reqs = magpie.requests();
    assert_eq!(reqs.len(), 1);
    let dumped = reqs[0].body.to_string();
    assert!(dumped.contains(EventKind::Teasing.spec().definition));
    assert!(dumped.contains(EventKind::RoughWords.spec().definition));
    assert!(dumped.contains("Observant keeper"));
    assert!(dumped.contains("I lined up the notes cleanly."));
    assert!(dumped.contains("Oh sure, Mr. Perfect archivist."));
    assert!(dumped.contains("kept wondering about the earlier haste"));
    assert!(!dumped.contains("BETA_SECRET_MARKER"));
    assert!(!dumped.contains("GOAL_SECRET_MARKER"));
    assert!(!dumped.contains("PROTECTED_CONTEXT_MARKER"));
    assert!(!dumped.contains("ROUTINE_CONTEXT_MARKER"));
    assert!(reqs[0].body.get("tools").is_none());

    // Ledger row matches gateway request_id, selection, and activity_id.
    let (sel, run_id, model): (String, Uuid, String) = owner
        .query_one(
            "SELECT selection, run_id, model FROM public.model_calls WHERE request_id = $1",
            &[&req_id],
        )
        .await
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .unwrap();
    assert_eq!(sel, "world:inner_judgment");
    assert_eq!(model, "cheap-world");

    let jobs = store
        .scoped(&alpha, async |tx| {
            deriver_store::list_jobs_for_person(tx, OWNER_PERSON_ID).await
        })
        .await
        .unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].job_id, job_id);
    assert_eq!(jobs[0].state, JobState::Done);
    assert_eq!(jobs[0].activity_id, Some(run_id));
    assert_eq!(jobs[0].last_request_id, Some(req_id));
    assert_eq!(jobs[0].created_note_id, Some(note_id));
    assert_eq!(jobs[0].created_bond_entry_id, Some(bond_entry_id));

    // Bond state updated and inner notes render cleanly on the next turn without plain_unsaid.
    let (bond, notes) = store
        .scoped(&alpha, async |tx| {
            let b = affection::read(tx, &alpha, OWNER_PERSON_ID, at).await?;
            let n = inner::list_for_person(tx, OWNER_PERSON_ID).await?;
            Ok((b, n))
        })
        .await
        .unwrap();
    let mood = bond.mood.expect("teasing starts flustered mood");
    assert_eq!(mood.name, MoodName::Flustered);
    assert_eq!(mood.strength, MoodStrength::Mild);
    assert!(
        notes
            .iter()
            .any(|n| n.note_id == prior_note && n.state == InnerState::Released)
    );
    let rendered = inner::render_block(&notes)
        .expect("rendered inner block")
        .text;
    assert!(rendered.contains("briefly flustered by the teasing"));
    assert!(rendered.contains("amused by the archivist nickname"));
    assert!(!rendered.contains("caught me off guard"));
    assert!(!rendered.contains("kept wondering about the earlier haste"));

    // Calling run_once when nothing is due opens no model call.
    let idle = inner_deriver::run_once(&store, Some(&client), &alpha, OWNER_PERSON_ID, at, cfg)
        .await
        .unwrap();
    assert_eq!(idle, StepOutcome::Idle);
    assert_eq!(magpie.requests().len(), 1);
}

#[tokio::test]
async fn inner_deriver_refuses_bad_outputs_cuts_calls_resumes_after_lease_and_supports_no_model() {
    let (db, owner) = open_world("inner_deriver_retries_resume").await;
    seed_agent(&owner, "alpha", "Steady helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let at = ts("2026-12-22T14:00:00Z");
    let cfg = AppraisalConfig {
        lease_secs: 60,
        retry_after_secs: 10,
        max_attempts: 3,
        ..AppraisalConfig::default()
    };

    // No-model fallback: leaves queue untouched, record facts and continuous decay still run.
    let conv = seed_conv(&owner, "alpha", "owner", "app").await;
    let (msg_id, rev, _) = seed_turn_and_msg(
        &owner,
        "alpha",
        "owner",
        conv,
        "retry-1",
        "complete",
        "owner",
        "Thanks for catching that.",
        json!({}),
        at,
    )
    .await;
    inner_deriver::enqueue_event(
        &store,
        &alpha,
        &NewDeriverJob {
            person_id: OWNER_PERSON_ID.to_owned(),
            episode_key: "msg:retry-1".to_owned(),
            source: InnerSource::Message {
                message_id: msg_id,
                revision: rev.clone(),
            },
            event_kind: DeriverEventKind::Message,
            occurred_at: at,
            observed_on: at.date_naive(),
            due_at: at,
            max_attempts: cfg.max_attempts,
        },
    )
    .await
    .unwrap();

    let no_model = inner_deriver::run_once(&store, None, &alpha, OWNER_PERSON_ID, at, cfg)
        .await
        .unwrap();
    assert_eq!(no_model, StepOutcome::NoModel);

    inner_deriver::apply_record_fact(
        &store,
        &alpha,
        &BondEventInput::record_fact(
            EventKind::WorkDoneTogether,
            "goal:done-1",
            at.date_naive(),
            at,
        ),
    )
    .await
    .unwrap();
    let after_fact = store
        .scoped(&alpha, async |tx| {
            affection::read(tx, &alpha, OWNER_PERSON_ID, at).await
        })
        .await
        .unwrap();
    assert_eq!(after_fact.mood.unwrap().name, MoodName::Glad);
    let decayed = store
        .scoped(&alpha, async |tx| {
            affection::read(tx, &alpha, OWNER_PERSON_ID, at + TimeDelta::hours(13)).await
        })
        .await
        .unwrap();
    assert!(decayed.mood.is_none());

    // 1. Lease interruption: claim once without committing, verify no double-run before expiry,
    //    then reclaim after lease expires under the same activity_id.
    let first_claim = store
        .scoped(&alpha, async |tx| {
            deriver_store::claim_next(tx, OWNER_PERSON_ID, at, cfg.lease_secs).await
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first_claim.attempts, 1);

    let ok_json = json!({
        "kind": "thanks",
        "about": "caught a detail",
        "expected": "ordinary review",
        "felt": "quietly glad",
        "plain_unsaid": "Glad that helped.",
        "held": ""
    })
    .to_string();
    let magpie = Magpie::start(vec![
        Reply::Busy(1),
        Reply::Stream(
            vec![r#"{"kind":"advice_passed_over","felt":"annoyed","plain_unsaid":"u"}"#.into()],
            Some(usage(0.0002)),
        ),
        Reply::Stream(vec![ok_json], Some(usage(0.0003))),
    ]);
    let client = mock_world_client(&magpie, store.clone());

    // Before lease expiry, nothing runs.
    let still_leased = inner_deriver::run_once(
        &store,
        Some(&client),
        &alpha,
        OWNER_PERSON_ID,
        at + TimeDelta::seconds(30),
        cfg,
    )
    .await
    .unwrap();
    assert_eq!(still_leased, StepOutcome::Idle);
    assert_eq!(magpie.requests().len(), 0);

    // After lease expires: attempt 2 hits Busy(1) (simulated cut call).
    let t2 = at + TimeDelta::seconds(61);
    let cut = inner_deriver::run_once(&store, Some(&client), &alpha, OWNER_PERSON_ID, t2, cfg)
        .await
        .unwrap();
    assert!(matches!(
        cut,
        StepOutcome::Refused {
            job_state: Some(JobState::Queued),
            ..
        }
    ));

    // Attempt 3 gets a record-fact kind from the model -> refused and hits max_attempts -> Failed.
    let t3 = t2 + TimeDelta::seconds(11);
    let bad_kind = inner_deriver::run_once(&store, Some(&client), &alpha, OWNER_PERSON_ID, t3, cfg)
        .await
        .unwrap();
    assert!(matches!(
        bad_kind,
        StepOutcome::Refused {
            job_state: Some(JobState::Failed),
            ..
        }
    ));
    let notes_after_fail = store
        .scoped(&alpha, async |tx| {
            inner::list_for_person(tx, OWNER_PERSON_ID).await
        })
        .await
        .unwrap();
    assert!(notes_after_fail.is_empty());

    // Fresh job proves same activity_id across cut+resume succeeds on attempt 2.
    let (msg2, rev2, _) = seed_turn_and_msg(
        &owner,
        "alpha",
        "owner",
        conv,
        "retry-2",
        "complete",
        "owner",
        "Appreciate that.",
        json!({}),
        t3,
    )
    .await;
    inner_deriver::enqueue_event(
        &store,
        &alpha,
        &NewDeriverJob {
            person_id: OWNER_PERSON_ID.to_owned(),
            episode_key: "msg:retry-2".to_owned(),
            source: InnerSource::Message {
                message_id: msg2,
                revision: rev2,
            },
            event_kind: DeriverEventKind::Message,
            occurred_at: t3,
            observed_on: t3.date_naive(),
            due_at: t3,
            max_attempts: 3,
        },
    )
    .await
    .unwrap();
    let magpie2 = Magpie::start(vec![
        Reply::Busy(1),
        Reply::Stream(
            vec![
                json!({
                    "kind": "thanks",
                    "about": "careful follow-up",
                    "expected": "ordinary help",
                    "felt": "quietly glad",
                    "plain_unsaid": "Glad to help.",
                    "held": ""
                })
                .to_string(),
            ],
            Some(usage(0.0004)),
        ),
    ]);
    let client2 = mock_world_client(&magpie2, store.clone());
    let r1 = inner_deriver::run_once(&store, Some(&client2), &alpha, OWNER_PERSON_ID, t3, cfg)
        .await
        .unwrap();
    assert!(matches!(
        r1,
        StepOutcome::Refused {
            job_state: Some(JobState::Queued),
            ..
        }
    ));
    let r2 = inner_deriver::run_once(
        &store,
        Some(&client2),
        &alpha,
        OWNER_PERSON_ID,
        t3 + TimeDelta::seconds(11),
        cfg,
    )
    .await
    .unwrap();
    let req2 = match r2 {
        StepOutcome::Committed { request_id, .. } => request_id,
        other => panic!("expected Committed on retry, got {other:?}"),
    };
    let job2 = store
        .scoped(&alpha, async |tx| {
            deriver_store::list_jobs_for_person(tx, OWNER_PERSON_ID).await
        })
        .await
        .unwrap()
        .into_iter()
        .find(|j| j.episode_key == "msg:retry-2")
        .unwrap();
    assert_eq!(job2.attempts, 2);
    assert_eq!(job2.last_request_id, Some(req2));
    // All physical attempts share one activity_id (run_id).
    let attempt_rows: i64 = count_of(
        &owner,
        "SELECT count(*) FROM public.model_calls WHERE run_id = $1",
        &[&job2.activity_id.unwrap()],
    )
    .await;
    assert_eq!(attempt_rows, 2);

    // Final-attempt claimed lease still surfaces in next_due_at so expiry transitions it to failed.
    let final_due_t = t3 + TimeDelta::hours(1);
    let final_job = inner_deriver::enqueue_event(
        &store,
        &alpha,
        &NewDeriverJob {
            person_id: OWNER_PERSON_ID.to_owned(),
            episode_key: "timer:final-lease".to_owned(),
            source: InnerSource::Timer("final-lease".to_owned()),
            event_kind: DeriverEventKind::AfterGap,
            occurred_at: final_due_t,
            observed_on: final_due_t.date_naive(),
            due_at: final_due_t,
            max_attempts: 1,
        },
    )
    .await
    .unwrap();
    let final_claim = store
        .scoped(&alpha, async |tx| {
            deriver_store::claim_next(tx, OWNER_PERSON_ID, final_due_t, 60).await
        })
        .await
        .unwrap()
        .expect("final-attempt job claimed");
    assert_eq!(final_claim.job_id, final_job.job_id);
    assert_eq!(final_claim.attempts, final_claim.max_attempts);
    let next_due = store
        .scoped(&alpha, async |tx| {
            deriver_store::next_due_at(tx, OWNER_PERSON_ID, final_due_t).await
        })
        .await
        .unwrap();
    assert_eq!(next_due, Some(final_due_t + TimeDelta::seconds(60)));
}

#[tokio::test]
async fn inner_deriver_timers_respect_active_hours_and_cancel_without_polling() {
    let (db, owner) = open_world("inner_deriver_timers").await;
    seed_agent(&owner, "alpha", "Calm helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let cfg = AppraisalConfig::default();

    let conv = seed_conv(&owner, "alpha", "owner", "app").await;
    let evening = ts("2026-12-22T23:30:00Z");
    let (q_msg, q_rev, _) = seed_turn_and_msg(
        &owner,
        "alpha",
        "owner",
        conv,
        "q-1",
        "complete",
        "agent",
        "Should I send the draft tomorrow?",
        json!({}),
        evening,
    )
    .await;

    let read_hours = [9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21];
    let due =
        inner_deriver::no_answer_due_at(evening, TimeDelta::minutes(90), Tz::UTC, &read_hours)
            .expect("scheduled deadline");
    assert_eq!(due, ts("2026-12-23T09:00:00Z"));

    store
        .scoped(&alpha, async |tx| {
            deriver_store::schedule_timer(
                tx,
                &NewTimer {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    kind: TimerKind::NoAnswer,
                    key: "no_answer:q-1".to_owned(),
                    source_message_id: Some(q_msg),
                    source_revision: Some(q_rev.clone()),
                    due_at: due,
                },
            )
            .await
        })
        .await
        .unwrap();

    // Fake clock at 01:00 (90 min later): nothing fires, no job opened!
    let early = inner_deriver::fire_due_timers(
        &store,
        &alpha,
        OWNER_PERSON_ID,
        ts("2026-12-23T01:00:00Z"),
        cfg,
    )
    .await
    .unwrap();
    assert!(early.fired.is_empty());

    // Cancel on reply, verify firing at 10:00 records nothing.
    let cancelled = store
        .scoped(&alpha, async |tx| {
            deriver_store::cancel_timers_by_kind(
                tx,
                OWNER_PERSON_ID,
                TimerKind::NoAnswer,
                ts("2026-12-23T08:00:00Z"),
            )
            .await
        })
        .await
        .unwrap();
    assert_eq!(cancelled, 1);
    let after_cancel = inner_deriver::fire_due_timers(
        &store,
        &alpha,
        OWNER_PERSON_ID,
        ts("2026-12-23T10:00:00Z"),
        cfg,
    )
    .await
    .unwrap();
    assert!(after_cancel.fired.is_empty());

    // Schedule a second question timer and let it fire: records `no_answer` with ZERO mood shift
    // and ZERO model job opened.
    store
        .scoped(&alpha, async |tx| {
            deriver_store::schedule_timer(
                tx,
                &NewTimer {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    kind: TimerKind::NoAnswer,
                    key: "no_answer:q-2".to_owned(),
                    source_message_id: Some(q_msg),
                    source_revision: Some(q_rev),
                    due_at: ts("2026-12-23T11:00:00Z"),
                },
            )
            .await
        })
        .await
        .unwrap();
    store
        .scoped(&alpha, async |tx| {
            deriver_store::schedule_timer(
                tx,
                &NewTimer {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    kind: TimerKind::MoodDecay,
                    key: "decay:1".to_owned(),
                    source_message_id: None,
                    source_revision: None,
                    due_at: ts("2026-12-23T11:00:00Z"),
                },
            )
            .await
        })
        .await
        .unwrap();

    let fired = inner_deriver::fire_due_timers(
        &store,
        &alpha,
        OWNER_PERSON_ID,
        ts("2026-12-23T11:00:00Z"),
        cfg,
    )
    .await
    .unwrap();
    assert_eq!(fired.no_answer_recorded, 1);
    assert_eq!(fired.mood_decay_due, 1);
    assert_eq!(fired.after_gap_enqueued, 0);

    let (bond, jobs) = store
        .scoped(&alpha, async |tx| {
            let b =
                affection::read(tx, &alpha, OWNER_PERSON_ID, ts("2026-12-23T11:00:00Z")).await?;
            let j = deriver_store::list_jobs_for_person(tx, OWNER_PERSON_ID).await?;
            Ok((b, j))
        })
        .await
        .unwrap();
    assert!(bond.mood.is_none());
    assert!(jobs.is_empty());

    // Metadata-only xmin update makes a scheduled timer's revision stale; firing cancels it so
    // next_due_at does not stay pinned in the past forever.
    let (stale_msg, stale_rev, _) = seed_turn_and_msg(
        &owner,
        "alpha",
        "owner",
        conv,
        "q-stale",
        "complete",
        "agent",
        "Any update?",
        json!({}),
        ts("2026-12-23T12:00:00Z"),
    )
    .await;
    let stale_timer = store
        .scoped(&alpha, async |tx| {
            deriver_store::schedule_timer(
                tx,
                &NewTimer {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    kind: TimerKind::NoAnswer,
                    key: "no_answer:q-stale".to_owned(),
                    source_message_id: Some(stale_msg),
                    source_revision: Some(stale_rev),
                    due_at: ts("2026-12-23T13:00:00Z"),
                },
            )
            .await
        })
        .await
        .unwrap();
    owner
        .execute(
            "UPDATE talk.messages SET native = '{\"meta\":1}'::jsonb WHERE message_id = $1",
            &[&stale_msg],
        )
        .await
        .unwrap();
    let stale_fired = inner_deriver::fire_due_timers(
        &store,
        &alpha,
        OWNER_PERSON_ID,
        ts("2026-12-23T13:00:00Z"),
        cfg,
    )
    .await
    .unwrap();
    assert!(stale_fired.fired.is_empty());
    let stale_state: String = owner
        .query_one(
            "SELECT state FROM memory.inner_deriver_timers WHERE timer_id = $1",
            &[&stale_timer],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(stale_state, "cancelled");
    let next_due = store
        .scoped(&alpha, async |tx| {
            deriver_store::next_due_at(tx, OWNER_PERSON_ID, DateTime::UNIX_EPOCH).await
        })
        .await
        .unwrap();
    assert_eq!(next_due, None);
}

#[tokio::test]
async fn an_edit_keeps_note_and_bond_and_a_forget_or_delete_removes_only_jobs_and_timers() {
    let (db, owner) = open_world("inner_deriver_withdrawal").await;
    seed_agent(&owner, "alpha", "Even-keeled helper.").await;
    seed_agent(&owner, "baseline", "Even-keeled helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let baseline = AgentId::new("baseline");
    let cfg = AppraisalConfig::default();
    let t0 = ts("2026-12-22T09:00:00Z");

    let conv = seed_conv(&owner, "alpha", "owner", "app").await;
    let (m1, rev1, _) = seed_turn_and_msg(
        &owner,
        "alpha",
        "owner",
        conv,
        "w-m1",
        "complete",
        "owner",
        "That joke sounded harsh.",
        json!({}),
        t0,
    )
    .await;
    let (m2, rev2, _) = seed_turn_and_msg(
        &owner,
        "alpha",
        "owner",
        conv,
        "w-m2",
        "complete",
        "owner",
        "Thanks for fixing the table.",
        json!({}),
        t0 + TimeDelta::hours(1),
    )
    .await;

    for (ep, mid, rev, at) in [
        ("msg:w-m1", m1, rev1.clone(), t0),
        ("msg:w-m2", m2, rev2.clone(), t0 + TimeDelta::hours(1)),
    ] {
        inner_deriver::enqueue_event(
            &store,
            &alpha,
            &NewDeriverJob {
                person_id: OWNER_PERSON_ID.to_owned(),
                episode_key: ep.to_owned(),
                source: InnerSource::Message {
                    message_id: mid,
                    revision: rev,
                },
                event_kind: DeriverEventKind::Message,
                occurred_at: at,
                observed_on: at.date_naive(),
                due_at: at,
                max_attempts: 3,
            },
        )
        .await
        .unwrap();
    }

    let magpie = Magpie::start(vec![
        Reply::Stream(
            vec![
                json!({
                    "kind": "rough_words",
                    "about": "sharp remark",
                    "expected": "lighter tone",
                    "felt": "hurt by the sharp remark",
                    "plain_unsaid": "That stung.",
                    "held": "still stung by the sharp remark"
                })
                .to_string(),
            ],
            Some(usage(0.0005)),
        ),
        Reply::Stream(
            vec![
                json!({
                    "kind": "thanks",
                    "about": "fixed the table",
                    "expected": "ordinary help",
                    "felt": "quietly glad",
                    "plain_unsaid": "Glad to fix it.",
                    "held": ""
                })
                .to_string(),
            ],
            Some(usage(0.0005)),
        ),
    ]);
    let client = mock_world_client(&magpie, store.clone());

    assert!(matches!(
        inner_deriver::run_once(&store, Some(&client), &alpha, OWNER_PERSON_ID, t0, cfg)
            .await
            .unwrap(),
        StepOutcome::Committed { .. }
    ));
    assert!(matches!(
        inner_deriver::run_once(
            &store,
            Some(&client),
            &alpha,
            OWNER_PERSON_ID,
            t0 + TimeDelta::hours(1),
            cfg
        )
        .await
        .unwrap(),
        StepOutcome::Committed { .. }
    ));

    let before_edit = store
        .scoped(&alpha, async |tx| {
            affection::read(tx, &alpha, OWNER_PERSON_ID, t0 + TimeDelta::hours(2)).await
        })
        .await
        .unwrap();
    assert_eq!(before_edit.mood.as_ref().unwrap().name, MoodName::Hurt);

    // The person rewrites m1 as a joke. That alone makes no appraisal call and takes nothing back: note and bond stay,
    // unlike in a baseline agent that only ever observed m2 (`thanks`).
    let reqs_before = magpie.requests().len();
    owner
        .execute(
            "UPDATE talk.messages SET content = 'I was joking about that.' WHERE message_id = $1",
            &[&m1],
        )
        .await
        .unwrap();
    assert_eq!(magpie.requests().len(), reqs_before);

    store
        .scoped(&baseline, async |tx| {
            let mut ev = BondEventInput::deriver_reading(
                EventKind::Thanks,
                "base-m2",
                (t0 + TimeDelta::hours(1)).date_naive(),
                t0 + TimeDelta::hours(1),
            );
            ev.about_phrase = Some("fixed the table".to_owned());
            affection::apply(tx, &ev).await.unwrap();
            Ok(())
        })
        .await
        .unwrap();

    let (alpha_after, base_after, alpha_notes) = (
        store
            .scoped(&alpha, async |tx| {
                affection::read(tx, &alpha, OWNER_PERSON_ID, t0 + TimeDelta::hours(2)).await
            })
            .await
            .unwrap(),
        store
            .scoped(&baseline, async |tx| {
                affection::read(tx, &baseline, OWNER_PERSON_ID, t0 + TimeDelta::hours(2)).await
            })
            .await
            .unwrap(),
        store
            .scoped(&alpha, async |tx| {
                inner::list_for_person(tx, OWNER_PERSON_ID).await
            })
            .await
            .unwrap(),
    );
    assert_eq!(alpha_after, before_edit);
    assert_eq!(alpha_notes.len(), 2);
    assert_eq!(base_after.mood.unwrap().name, MoodName::Glad);
    assert_eq!(alpha_after.mood_pace, MoodPace::Steady);
    let rendered = inner::render_block(&alpha_notes)
        .expect("both notes remain")
        .text;
    assert!(rendered.contains("still stung by the sharp remark"));
    assert!(rendered.contains("quietly glad"));

    // True same-transaction content correction (where xmin stays identical) withdraws the claimed job.
    let (m3, rev3, _) = seed_turn_and_msg(
        &owner,
        "alpha",
        "owner",
        conv,
        "w-m3",
        "complete",
        "owner",
        "Original text.",
        json!({}),
        t0 + TimeDelta::hours(3),
    )
    .await;
    inner_deriver::enqueue_event(
        &store,
        &alpha,
        &NewDeriverJob {
            person_id: OWNER_PERSON_ID.to_owned(),
            episode_key: "msg:w-m3".to_owned(),
            source: InnerSource::Message {
                message_id: m3,
                revision: rev3.clone(),
            },
            event_kind: DeriverEventKind::Message,
            occurred_at: t0 + TimeDelta::hours(3),
            observed_on: t0.date_naive(),
            due_at: t0 + TimeDelta::hours(3),
            max_attempts: 3,
        },
    )
    .await
    .unwrap();
    let (job3, tok3) = store
        .scoped(&alpha, async |tx| {
            let c = deriver_store::claim_next(tx, OWNER_PERSON_ID, t0 + TimeDelta::hours(3), 120)
                .await?
                .unwrap();
            Ok((c.job_id, c.claim_token))
        })
        .await
        .unwrap();
    let same_tx_owner = connect(&db.owner_dsn()).await;
    same_tx_owner.batch_execute("BEGIN").await.unwrap();
    same_tx_owner
        .execute("SELECT set_config('lina.agent_id', 'alpha', true)", &[])
        .await
        .unwrap();
    same_tx_owner
        .execute(
            "UPDATE talk.messages SET content = 'Edited in same tx.' WHERE message_id = $1",
            &[&m3],
        )
        .await
        .unwrap();
    let completed_same_tx: bool = same_tx_owner
        .query_one(
            "SELECT memory.complete_inner_deriver_job($1, $2, $3, NULL, NULL, NULL, $4)",
            &[
                &job3,
                &tok3,
                &rev3,
                &std::time::SystemTime::from(t0 + TimeDelta::hours(3)),
            ],
        )
        .await
        .unwrap()
        .get(0);
    assert!(!completed_same_tx);
    let job3_state: String = same_tx_owner
        .query_one(
            "SELECT state FROM memory.inner_deriver_jobs WHERE job_id = $1",
            &[&job3],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(job3_state, "withdrawn");
    same_tx_owner.batch_execute("COMMIT").await.unwrap();

    // Forget removes dependent jobs and timers.
    let (m4, rev4, _) = seed_turn_and_msg(
        &owner,
        "alpha",
        "owner",
        conv,
        "w-m4",
        "complete",
        "owner",
        "Forgotten event text.",
        json!({}),
        t0 + TimeDelta::hours(4),
    )
    .await;
    inner_deriver::enqueue_event(
        &store,
        &alpha,
        &NewDeriverJob {
            person_id: OWNER_PERSON_ID.to_owned(),
            episode_key: "msg:w-m4".to_owned(),
            source: InnerSource::Message {
                message_id: m4,
                revision: rev4.clone(),
            },
            event_kind: DeriverEventKind::Message,
            occurred_at: t0 + TimeDelta::hours(4),
            observed_on: t0.date_naive(),
            due_at: t0 + TimeDelta::hours(4),
            max_attempts: 3,
        },
    )
    .await
    .unwrap();
    store
        .scoped(&alpha, async |tx| {
            deriver_store::schedule_timer(
                tx,
                &NewTimer {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    kind: TimerKind::NoAnswer,
                    key: "no_answer:w-m4".to_owned(),
                    source_message_id: Some(m4),
                    source_revision: Some(rev4.clone()),
                    due_at: t0 + TimeDelta::hours(5),
                },
            )
            .await
        })
        .await
        .unwrap();
    owner
        .execute(
            "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
            &[&m4],
        )
        .await
        .unwrap();
    assert_eq!(
        count_of(
            &owner,
            "SELECT count(*) FROM memory.inner_deriver_jobs WHERE source_message_id = $1",
            &[&m4]
        )
        .await,
        0
    );
    assert_eq!(
        count_of(
            &owner,
            "SELECT count(*) FROM memory.inner_deriver_timers WHERE source_message_id = $1",
            &[&m4]
        )
        .await,
        0
    );

    // Hard DELETE removes job and timer, and keeps the note and the bond event.
    store
        .scoped(&alpha, async |tx| {
            deriver_store::schedule_timer(
                tx,
                &NewTimer {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    kind: TimerKind::NoAnswer,
                    key: "no_answer:w-m2".to_owned(),
                    source_message_id: Some(m2),
                    source_revision: Some(rev2.clone()),
                    due_at: t0 + TimeDelta::hours(5),
                },
            )
            .await
        })
        .await
        .unwrap();
    owner
        .execute("DELETE FROM talk.messages WHERE message_id = $1", &[&m2])
        .await
        .unwrap();
    assert_eq!(
        count_of(
            &owner,
            "SELECT count(*) FROM memory.inner_deriver_jobs WHERE source_message_id = $1",
            &[&m2]
        )
        .await,
        0
    );
    assert_eq!(
        count_of(
            &owner,
            "SELECT count(*) FROM memory.inner_deriver_timers WHERE source_message_id = $1",
            &[&m2]
        )
        .await,
        0
    );
    assert_eq!(
        count_of(
            &owner,
            "SELECT count(*) FROM memory.inner_notes WHERE source_message_id = $1 AND felt = 'quietly glad'",
            &[&m2]
        )
        .await,
        1
    );
    assert_eq!(
        count_of(
            &owner,
            "SELECT count(*) FROM memory.bond_events WHERE message_id = $1 AND state = 'active'",
            &[&m2]
        )
        .await,
        1
    );
}

#[tokio::test]
async fn inner_deriver_preserves_behind_cursor_turns_after_gap_provenance_and_bond_lock() {
    let (db, owner) = open_world("inner_deriver_codex_invariants").await;
    seed_agent(&owner, "alpha", "Calm helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let cfg = AppraisalConfig::default();
    let t0 = ts("2026-12-22T15:00:00Z");

    // 1. Running older turn holds scan cursor back while newer completed turn is still enqueued.
    let conv1 = seed_conv(&owner, "alpha", "owner", "app").await;
    let (m_old, _rev_old, turn_old) = seed_turn_and_msg(
        &owner,
        "alpha",
        "owner",
        conv1,
        "wm-old",
        "running",
        "owner",
        "Started earlier.",
        json!({}),
        t0,
    )
    .await;
    let (m_new, _, _) = seed_turn_and_msg(
        &owner,
        "alpha",
        "owner",
        conv1,
        "wm-new",
        "complete",
        "owner",
        "Finished sooner.",
        json!({}),
        t0 + TimeDelta::seconds(5),
    )
    .await;

    let scan1 =
        inner_deriver::enqueue_new_owner_messages(&store, &alpha, OWNER_PERSON_ID, "app", t0, cfg)
            .await
            .unwrap();
    assert_eq!(scan1.enqueued, 1);
    assert!(scan1.cursor < m_old);

    // While the cursor is held back, scanning the unchanged revision again enqueues nothing; an edit does.
    let rescan_unchanged =
        inner_deriver::enqueue_new_owner_messages(&store, &alpha, OWNER_PERSON_ID, "app", t0, cfg)
            .await
            .unwrap();
    assert_eq!(rescan_unchanged.enqueued, 0);
    assert_eq!(rescan_unchanged.deduplicated, 1);

    owner
        .execute(
            "UPDATE talk.messages SET content = 'Finished sooner, edited.' WHERE message_id = $1",
            &[&m_new],
        )
        .await
        .unwrap();
    let rescan_edited =
        inner_deriver::enqueue_new_owner_messages(&store, &alpha, OWNER_PERSON_ID, "app", t0, cfg)
            .await
            .unwrap();
    assert_eq!(rescan_edited.enqueued, 1);
    let rev_new: String = owner
        .query_one(
            "SELECT message_id::text || ':' || xmin::text FROM talk.messages WHERE message_id = $1",
            &[&m_new],
        )
        .await
        .unwrap()
        .get(0);

    owner
        .execute(
            "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1",
            &[&turn_old],
        )
        .await
        .unwrap();
    let scan2 =
        inner_deriver::enqueue_new_owner_messages(&store, &alpha, OWNER_PERSON_ID, "app", t0, cfg)
            .await
            .unwrap();
    assert_eq!(scan2.enqueued, 1);
    assert_eq!(scan2.deduplicated, 1);
    assert_eq!(scan2.cursor, m_new);

    // 2. AfterGap timer preserves source_message_id/revision on the derived job so forget removes it.
    store
        .scoped(&alpha, async |tx| {
            deriver_store::schedule_timer(
                tx,
                &NewTimer {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    kind: TimerKind::AfterGap,
                    key: "after_gap:wm-new".to_owned(),
                    source_message_id: Some(m_new),
                    source_revision: Some(rev_new.clone()),
                    due_at: t0 + TimeDelta::hours(1),
                },
            )
            .await
        })
        .await
        .unwrap();
    let fired = inner_deriver::fire_due_timers(
        &store,
        &alpha,
        OWNER_PERSON_ID,
        t0 + TimeDelta::hours(1),
        cfg,
    )
    .await
    .unwrap();
    assert_eq!(fired.after_gap_enqueued, 1);

    let gap_job = store
        .scoped(&alpha, async |tx| {
            deriver_store::list_jobs_for_person(tx, OWNER_PERSON_ID).await
        })
        .await
        .unwrap()
        .into_iter()
        .find(|j| j.episode_key == "timer:after_gap:wm-new")
        .expect("after_gap job created");
    assert_eq!(
        gap_job.source,
        InnerSource::Message {
            message_id: m_new,
            revision: rev_new,
        }
    );

    owner
        .execute(
            "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
            &[&m_new],
        )
        .await
        .unwrap();
    assert_eq!(
        count_of(
            &owner,
            "SELECT count(*) FROM memory.inner_deriver_jobs WHERE job_id = $1",
            &[&gap_job.job_id]
        )
        .await,
        0
    );

    // 3. memory.bond_lock_pair holds advisory lock 179, matching memory.bond_apply_event.
    let c1 = agent(&db, "alpha").await;
    let c2 = agent(&db, "alpha").await;
    c1.batch_execute("BEGIN").await.unwrap();
    c1.execute("SELECT memory.bond_lock_pair('owner')", &[])
        .await
        .unwrap();
    c2.batch_execute("BEGIN").await.unwrap();
    let got_while_held: bool = c2
        .query_one(
            "SELECT pg_try_advisory_xact_lock(hashtextextended('alpha' || E'\\x1f' || 'owner', 179))",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(!got_while_held);
    c2.batch_execute("ROLLBACK").await.unwrap();
    c1.batch_execute("COMMIT").await.unwrap();

    c2.batch_execute("BEGIN").await.unwrap();
    let got_after_commit: bool = c2
        .query_one(
            "SELECT pg_try_advisory_xact_lock(hashtextextended('alpha' || E'\\x1f' || 'owner', 179))",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(got_after_commit);
    c2.batch_execute("COMMIT").await.unwrap();

    // 4. An edit locks the talk.messages row, so an appraisal of the old text cannot be stored beside it.
    c1.batch_execute("BEGIN").await.unwrap();
    c1.execute(
        "UPDATE talk.messages SET content = content WHERE message_id = $1",
        &[&m_old],
    )
    .await
    .unwrap();
    c2.batch_execute("BEGIN").await.unwrap();
    c2.batch_execute("SET LOCAL lock_timeout = '50ms'")
        .await
        .unwrap();
    let err = c2
        .execute(
            "SELECT memory.record_inner_note('owner', 'message', $1, $2, NULL, NULL, 'quietly glad', 'Glad.', '', now())",
            &[&m_old, &_rev_old],
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some(&SqlState::LOCK_NOT_AVAILABLE));
    c2.batch_execute("ROLLBACK").await.unwrap();
    c1.batch_execute("ROLLBACK").await.unwrap();

    // 5. fire_due_timers locks talk.messages BEFORE locking/updating timer rows (no AB-BA deadlock).
    store
        .scoped(&alpha, async |tx| {
            deriver_store::schedule_timer(
                tx,
                &NewTimer {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    kind: TimerKind::NoAnswer,
                    key: "no_answer:lock-order".to_owned(),
                    source_message_id: Some(m_old),
                    source_revision: Some(_rev_old.clone()),
                    due_at: t0 + TimeDelta::hours(2),
                },
            )
            .await
        })
        .await
        .unwrap();
    owner.batch_execute("BEGIN").await.unwrap();
    owner
        .execute(
            "SELECT 1 FROM talk.messages WHERE message_id = $1 FOR UPDATE",
            &[&m_old],
        )
        .await
        .unwrap();
    c2.batch_execute("BEGIN").await.unwrap();
    c2.batch_execute("SET LOCAL lock_timeout = '50ms'")
        .await
        .unwrap();
    let timer_lock_err = c2
        .execute(
            "SELECT * FROM memory.fire_due_inner_deriver_timers('owner', $1)",
            &[&std::time::SystemTime::from(t0 + TimeDelta::hours(3))],
        )
        .await
        .unwrap_err();
    assert_eq!(timer_lock_err.code(), Some(&SqlState::LOCK_NOT_AVAILABLE));
    c2.batch_execute("ROLLBACK").await.unwrap();
    owner.batch_execute("COMMIT").await.unwrap();

    // 6. Pagination scans past scan_batch even while a pending turn holds the durable cursor back.
    let (m_pend, _, _) = seed_turn_and_msg(
        &owner,
        "alpha",
        "owner",
        conv1,
        "pg-pend",
        "running",
        "owner",
        "Pending turn.",
        json!({}),
        t0 + TimeDelta::hours(4),
    )
    .await;
    for i in 0..3 {
        seed_turn_and_msg(
            &owner,
            "alpha",
            "owner",
            conv1,
            &format!("pg-ok-{i}"),
            "complete",
            "owner",
            "Completed beyond batch.",
            json!({}),
            t0 + TimeDelta::hours(4) + TimeDelta::seconds(i + 1),
        )
        .await;
    }
    let small_cfg = AppraisalConfig {
        scan_batch: 2,
        ..cfg
    };
    let page_scan = inner_deriver::enqueue_new_owner_messages(
        &store,
        &alpha,
        OWNER_PERSON_ID,
        "app",
        t0 + TimeDelta::hours(4),
        small_cfg,
    )
    .await
    .unwrap();
    assert_eq!(page_scan.enqueued, 3);
    assert!(page_scan.cursor < m_pend);

    // 7. Null-kind appraisal also rejects commit when prior bond revision changed in-flight.
    let (release, gate) = std::sync::mpsc::channel();
    let null_magpie = Magpie::start(vec![Reply::Gated(
        vec![r#"{"kind":null,"felt":"calm after the chat","plain_unsaid":"Ok."}"#.into()],
        gate,
    )]);
    let null_client = mock_world_client(&null_magpie, store.clone());
    let store_for_task = store.clone();
    let alpha_for_task = alpha.clone();
    let run_t = t0 + TimeDelta::hours(4);
    let task = tokio::spawn(async move {
        inner_deriver::run_once(
            &store_for_task,
            Some(&null_client),
            &alpha_for_task,
            OWNER_PERSON_ID,
            run_t,
            cfg,
        )
        .await
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while null_magpie.requests().is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for gated appraisal call"
        );
        tokio::task::yield_now().await;
    }
    inner_deriver::apply_record_fact(
        &store,
        &alpha,
        &BondEventInput::record_fact(
            EventKind::WorkDoneTogether,
            "goal:race-bump",
            run_t.date_naive(),
            run_t,
        ),
    )
    .await
    .unwrap();
    release.send(()).unwrap();
    let race_res = task.await.unwrap().unwrap();
    assert!(matches!(
        race_res,
        StepOutcome::Refused {
            job_state: Some(JobState::Queued),
            ref reason,
            ..
        } if reason == "prior bond state changed during appraisal"
    ));
    let notes_after_race = store
        .scoped(&alpha, async |tx| {
            inner::list_for_person(tx, OWNER_PERSON_ID).await
        })
        .await
        .unwrap();
    assert!(notes_after_race.is_empty());

    // 8. Two owner messages steered into one turn share turn_id so easing drops at most one step.
    let steer_t = t0 + TimeDelta::hours(5);
    let steer_alpha = AgentId::new("steer_alpha");
    seed_agent(&owner, "steer_alpha", "Calm helper.").await;
    let steer_conv = seed_conv(&owner, "steer_alpha", "owner", "app").await;
    let s_turn = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, 'steer_alpha', $2, 'complete', 'cheap-world', 'low')",
            &[&s_turn, &steer_conv],
        )
        .await
        .unwrap();
    let mut s_msgs = Vec::new();
    for (i, uid) in ["sa-1", "sa-2"].iter().enumerate() {
        let row = owner
            .query_one(
                "INSERT INTO talk.messages (uid, source, agent_id, holder, session_id, conversation_id, turn_id,
                     role, speaker, scope, content, content_sha256, ts, native)
                 VALUES ($1, 'agent', 'steer_alpha', 'owner', $2, $2, $3, 'user', 'owner', 'agent', 'I acknowledge the sharp tone.',
                     encode(sha256(convert_to('I acknowledge the sharp tone.', 'UTF8')), 'hex'), $4, '{}'::jsonb)
                 RETURNING message_id, message_id::text || ':' || xmin::text",
                &[uid, &steer_conv.to_string(), &s_turn, &std::time::SystemTime::from(steer_t + TimeDelta::seconds(i as i64))],
            )
            .await
            .unwrap();
        s_msgs.push((row.get::<_, i64>(0), row.get::<_, String>(1)));
    }
    store
        .scoped(&steer_alpha, async |tx| {
            let mut ev = BondEventInput::deriver_reading(
                EventKind::RoughWords,
                "seed:strong-hurt",
                steer_t.date_naive(),
                steer_t - TimeDelta::minutes(1),
            );
            ev.about_phrase = Some("sharp remark".to_owned());
            affection::apply(tx, &ev).await.unwrap();
            Ok(())
        })
        .await
        .unwrap();
    for (i, (mid, rev)) in s_msgs.into_iter().enumerate() {
        inner_deriver::enqueue_event(
            &store,
            &steer_alpha,
            &NewDeriverJob {
                person_id: OWNER_PERSON_ID.to_owned(),
                episode_key: format!("msg:sa-{i}"),
                source: InnerSource::Message {
                    message_id: mid,
                    revision: rev,
                },
                event_kind: DeriverEventKind::Message,
                occurred_at: steer_t + TimeDelta::seconds(i as i64),
                observed_on: steer_t.date_naive(),
                due_at: steer_t + TimeDelta::seconds(i as i64),
                max_attempts: 3,
            },
        )
        .await
        .unwrap();
    }
    let ack_json = r#"{"kind":"acknowledgement","about":"sharp remark","expected":"plain courtesy","felt":"slightly eased","plain_unsaid":"Thanks for naming that.","held":""}"#;
    let ack_magpie = Magpie::start(vec![
        Reply::Stream(vec![ack_json.into()], Some(usage(0.0002))),
        Reply::Stream(vec![ack_json.into()], Some(usage(0.0002))),
    ]);
    let ack_client = mock_world_client(&ack_magpie, store.clone());
    assert!(matches!(
        inner_deriver::run_once(
            &store,
            Some(&ack_client),
            &steer_alpha,
            OWNER_PERSON_ID,
            steer_t,
            cfg
        )
        .await
        .unwrap(),
        StepOutcome::Committed { .. }
    ));
    assert!(matches!(
        inner_deriver::run_once(
            &store,
            Some(&ack_client),
            &steer_alpha,
            OWNER_PERSON_ID,
            steer_t + TimeDelta::seconds(2),
            cfg
        )
        .await
        .unwrap(),
        StepOutcome::Committed { .. }
    ));
    let after_steer_bond = store
        .scoped(&steer_alpha, async |tx| {
            affection::read(
                tx,
                &steer_alpha,
                OWNER_PERSON_ID,
                steer_t + TimeDelta::seconds(2),
            )
            .await
        })
        .await
        .unwrap();
    let mood = after_steer_bond
        .mood
        .expect("still hurt after one easing step");
    assert_eq!(mood.name, MoodName::Hurt);
    assert_eq!(mood.strength, MoodStrength::Moderate);

    // 9. Letting go of a prior null-kind held note (leaving bond revision unchanged)
    // forces an in-flight appraisal that read that held note to abort and retry.
    let held_t = t0 + TimeDelta::hours(6);
    let held_alpha = AgentId::new("held_alpha");
    seed_agent(&owner, "held_alpha", "Calm helper.").await;
    let held_conv = seed_conv(&owner, "held_alpha", "owner", "app").await;
    let (h1_msg, h1_rev, _) = seed_turn_and_msg(
        &owner,
        "held_alpha",
        "owner",
        held_conv,
        "hn-1",
        "complete",
        "owner",
        "Okay.",
        json!({}),
        held_t,
    )
    .await;
    let (h2_msg, h2_rev, _) = seed_turn_and_msg(
        &owner,
        "held_alpha",
        "owner",
        held_conv,
        "hn-2",
        "complete",
        "owner",
        "Any news?",
        json!({}),
        held_t + TimeDelta::seconds(1),
    )
    .await;
    inner_deriver::enqueue_event(
        &store,
        &held_alpha,
        &NewDeriverJob {
            person_id: OWNER_PERSON_ID.to_owned(),
            episode_key: "msg:hn-1".to_owned(),
            source: InnerSource::Message {
                message_id: h1_msg,
                revision: h1_rev,
            },
            event_kind: DeriverEventKind::Message,
            occurred_at: held_t,
            observed_on: held_t.date_naive(),
            due_at: held_t,
            max_attempts: 3,
        },
    )
    .await
    .unwrap();
    let held_seed_magpie = Magpie::start(vec![Reply::Stream(
        vec![r#"{"kind":null,"felt":"briefly unsure","plain_unsaid":"That sounded terse.","held":"wondering about the abrupt pause"}"#.into()],
        Some(usage(0.0002)),
    )]);
    let held_seed_client = mock_world_client(&held_seed_magpie, store.clone());
    assert!(matches!(
        inner_deriver::run_once(
            &store,
            Some(&held_seed_client),
            &held_alpha,
            OWNER_PERSON_ID,
            held_t,
            cfg,
        )
        .await
        .unwrap(),
        StepOutcome::Committed { kind: None, .. }
    ));
    let bond_before_held_race = store
        .scoped(&held_alpha, async |tx| {
            affection::read(tx, &held_alpha, OWNER_PERSON_ID, held_t).await
        })
        .await
        .unwrap();

    inner_deriver::enqueue_event(
        &store,
        &held_alpha,
        &NewDeriverJob {
            person_id: OWNER_PERSON_ID.to_owned(),
            episode_key: "msg:hn-2".to_owned(),
            source: InnerSource::Message {
                message_id: h2_msg,
                revision: h2_rev,
            },
            event_kind: DeriverEventKind::Message,
            occurred_at: held_t + TimeDelta::seconds(1),
            observed_on: held_t.date_naive(),
            due_at: held_t + TimeDelta::seconds(1),
            max_attempts: 3,
        },
    )
    .await
    .unwrap();
    let (h_release, h_gate) = std::sync::mpsc::channel();
    let held_race_magpie = Magpie::start(vec![Reply::Gated(
        vec![r#"{"kind":null,"felt":"still uneasy after the pause","plain_unsaid":"Maybe I misread it.","held":""}"#.into()],
        h_gate,
    )]);
    let held_race_client = mock_world_client(&held_race_magpie, store.clone());
    let store_for_held = store.clone();
    let held_alpha_task = held_alpha.clone();
    let held_run_t = held_t + TimeDelta::seconds(2);
    let held_task = tokio::spawn(async move {
        inner_deriver::run_once(
            &store_for_held,
            Some(&held_race_client),
            &held_alpha_task,
            OWNER_PERSON_ID,
            held_run_t,
            cfg,
        )
        .await
    });
    let h_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while held_race_magpie.requests().is_empty() {
        assert!(
            std::time::Instant::now() < h_deadline,
            "timed out waiting for gated held-note appraisal call"
        );
        tokio::task::yield_now().await;
    }
    assert!(
        held_race_magpie.requests()[0]
            .body
            .to_string()
            .contains("wondering about the abrupt pause")
    );
    let let_go = store
        .scoped(&held_alpha, async |tx| {
            let notes = inner::list_for_person(tx, OWNER_PERSON_ID).await?;
            inner::let_go(tx, notes[0].note_id, None).await
        })
        .await
        .unwrap();
    assert!(let_go);
    let bond_after_let_go = store
        .scoped(&held_alpha, async |tx| {
            affection::read(tx, &held_alpha, OWNER_PERSON_ID, held_run_t).await
        })
        .await
        .unwrap();
    assert_eq!(bond_after_let_go.revision, bond_before_held_race.revision);
    h_release.send(()).unwrap();
    let held_race_res = held_task.await.unwrap().unwrap();
    assert!(matches!(
        held_race_res,
        StepOutcome::Refused {
            job_state: Some(JobState::Queued),
            ref reason,
            ..
        } if reason == "held inner notes changed during appraisal"
    ));
    let surviving_notes = store
        .scoped(&held_alpha, async |tx| {
            inner::list_for_person(tx, OWNER_PERSON_ID).await
        })
        .await
        .unwrap();
    assert!(surviving_notes.iter().all(
        |n| !matches!(n.source, InnerSource::Message { message_id, .. } if message_id == h2_msg)
    ));

    // 10. Content edit behind an already-advanced cursor (no pending turns) is rescanned once
    // for each edit.
    let rescan_t = t0 + TimeDelta::hours(7);
    let rescan_alpha = AgentId::new("rescan_alpha");
    seed_agent(&owner, "rescan_alpha", "Calm helper.").await;
    let rescan_conv = seed_conv(&owner, "rescan_alpha", "owner", "app").await;
    let (r_msg, _, _) = seed_turn_and_msg(
        &owner,
        "rescan_alpha",
        "owner",
        rescan_conv,
        "rs-1",
        "complete",
        "owner",
        "Initial wording.",
        json!({}),
        rescan_t,
    )
    .await;
    let r_scan1 = inner_deriver::enqueue_new_owner_messages(
        &store,
        &rescan_alpha,
        OWNER_PERSON_ID,
        "app",
        rescan_t,
        cfg,
    )
    .await
    .unwrap();
    assert_eq!(r_scan1.enqueued, 1);
    assert_eq!(r_scan1.cursor, r_msg);

    let r_magpie = Magpie::start(vec![Reply::Stream(
        vec![r#"{"kind":null,"felt":"calm","plain_unsaid":"Noted."}"#.into()],
        Some(usage(0.0002)),
    )]);
    let r_client = mock_world_client(&r_magpie, store.clone());
    assert!(matches!(
        inner_deriver::run_once(
            &store,
            Some(&r_client),
            &rescan_alpha,
            OWNER_PERSON_ID,
            rescan_t,
            cfg,
        )
        .await
        .unwrap(),
        StepOutcome::Committed { .. }
    ));

    owner
        .execute(
            "UPDATE talk.messages SET content = 'Edited behind cursor.' WHERE message_id = $1",
            &[&r_msg],
        )
        .await
        .unwrap();
    let r_scan2 = inner_deriver::enqueue_new_owner_messages(
        &store,
        &rescan_alpha,
        OWNER_PERSON_ID,
        "app",
        rescan_t + TimeDelta::seconds(1),
        cfg,
    )
    .await
    .unwrap();
    assert_eq!(r_scan2.enqueued, 1);
    assert_eq!(r_scan2.cursor, r_msg);
    let r_rev2: String = owner
        .query_one(
            "SELECT message_id::text || ':' || xmin::text FROM talk.messages WHERE message_id = $1",
            &[&r_msg],
        )
        .await
        .unwrap()
        .get(0);
    let r_jobs = store
        .scoped(&rescan_alpha, async |tx| {
            deriver_store::list_jobs_for_person(tx, OWNER_PERSON_ID).await
        })
        .await
        .unwrap();
    let active_r = r_jobs
        .iter()
        .find(|j| j.state == JobState::Queued)
        .expect("re-enqueued edited revision");
    assert_eq!(
        active_r.source,
        InnerSource::Message {
            message_id: r_msg,
            revision: r_rev2,
        }
    );
    let r_scan3 = inner_deriver::enqueue_new_owner_messages(
        &store,
        &rescan_alpha,
        OWNER_PERSON_ID,
        "app",
        rescan_t + TimeDelta::seconds(2),
        cfg,
    )
    .await
    .unwrap();
    assert_eq!(r_scan3.enqueued, 0);

    // A second and a third edit are each read once more.
    owner
        .execute(
            "UPDATE talk.messages SET content = 'Edited again.' WHERE message_id = $1",
            &[&r_msg],
        )
        .await
        .unwrap();
    let r_scan4 = inner_deriver::enqueue_new_owner_messages(
        &store,
        &rescan_alpha,
        OWNER_PERSON_ID,
        "app",
        rescan_t + TimeDelta::seconds(4),
        cfg,
    )
    .await
    .unwrap();
    assert_eq!(r_scan4.enqueued, 1);

    owner
        .execute(
            "UPDATE talk.messages SET content = 'Edited a third time.' WHERE message_id = $1",
            &[&r_msg],
        )
        .await
        .unwrap();
    let r_scan5 = inner_deriver::enqueue_new_owner_messages(
        &store,
        &rescan_alpha,
        OWNER_PERSON_ID,
        "app",
        rescan_t + TimeDelta::seconds(5),
        cfg,
    )
    .await
    .unwrap();
    assert_eq!(r_scan5.enqueued, 1);

    // 11. Editing an earlier recent-context message (even with unchanged bond and held-note
    // revisions) forces an in-flight appraisal to abort and retry.
    let ctx_t = t0 + TimeDelta::hours(8);
    let ctx_alpha = AgentId::new("ctx_alpha");
    seed_agent(&owner, "ctx_alpha", "Calm helper.").await;
    let ctx_conv = seed_conv(&owner, "ctx_alpha", "owner", "app").await;
    let (c1_msg, c1_rev, _) = seed_turn_and_msg(
        &owner,
        "ctx_alpha",
        "owner",
        ctx_conv,
        "ctx-1",
        "complete",
        "owner",
        "Okay, fine.",
        json!({}),
        ctx_t,
    )
    .await;
    let (c2_msg, c2_rev, _) = seed_turn_and_msg(
        &owner,
        "ctx_alpha",
        "owner",
        ctx_conv,
        "ctx-2",
        "complete",
        "owner",
        "What about tomorrow?",
        json!({}),
        ctx_t + TimeDelta::seconds(1),
    )
    .await;
    inner_deriver::enqueue_event(
        &store,
        &ctx_alpha,
        &NewDeriverJob {
            person_id: OWNER_PERSON_ID.to_owned(),
            episode_key: "msg:ctx-1".to_owned(),
            source: InnerSource::Message {
                message_id: c1_msg,
                revision: c1_rev,
            },
            event_kind: DeriverEventKind::Message,
            occurred_at: ctx_t,
            observed_on: ctx_t.date_naive(),
            due_at: ctx_t,
            max_attempts: 3,
        },
    )
    .await
    .unwrap();
    let ctx_seed_magpie = Magpie::start(vec![Reply::Stream(
        vec![r#"{"kind":null,"felt":"calm","plain_unsaid":"Ok.","held":""}"#.into()],
        Some(usage(0.0002)),
    )]);
    let ctx_seed_client = mock_world_client(&ctx_seed_magpie, store.clone());
    assert!(matches!(
        inner_deriver::run_once(
            &store,
            Some(&ctx_seed_client),
            &ctx_alpha,
            OWNER_PERSON_ID,
            ctx_t,
            cfg,
        )
        .await
        .unwrap(),
        StepOutcome::Committed { kind: None, .. }
    ));

    inner_deriver::enqueue_event(
        &store,
        &ctx_alpha,
        &NewDeriverJob {
            person_id: OWNER_PERSON_ID.to_owned(),
            episode_key: "msg:ctx-2".to_owned(),
            source: InnerSource::Message {
                message_id: c2_msg,
                revision: c2_rev,
            },
            event_kind: DeriverEventKind::Message,
            occurred_at: ctx_t + TimeDelta::seconds(1),
            observed_on: ctx_t.date_naive(),
            due_at: ctx_t + TimeDelta::seconds(1),
            max_attempts: 3,
        },
    )
    .await
    .unwrap();
    let (c_release, c_gate) = std::sync::mpsc::channel();
    let ctx_race_magpie = Magpie::start(vec![Reply::Gated(
        vec![r#"{"kind":null,"felt":"uncertain","plain_unsaid":"Checking.","held":""}"#.into()],
        c_gate,
    )]);
    let ctx_race_client = mock_world_client(&ctx_race_magpie, store.clone());
    let store_for_ctx = store.clone();
    let ctx_alpha_task = ctx_alpha.clone();
    let ctx_run_t = ctx_t + TimeDelta::seconds(2);
    let ctx_task = tokio::spawn(async move {
        inner_deriver::run_once(
            &store_for_ctx,
            Some(&ctx_race_client),
            &ctx_alpha_task,
            OWNER_PERSON_ID,
            ctx_run_t,
            cfg,
        )
        .await
    });
    let c_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while ctx_race_magpie.requests().is_empty() {
        assert!(
            std::time::Instant::now() < c_deadline,
            "timed out waiting for gated context-message appraisal call"
        );
        tokio::task::yield_now().await;
    }
    assert!(
        ctx_race_magpie.requests()[0]
            .body
            .to_string()
            .contains("Okay, fine.")
    );
    owner
        .execute(
            "UPDATE talk.messages SET content = 'Wait, I meant sounds great!' WHERE message_id = $1",
            &[&c1_msg],
        )
        .await
        .unwrap();
    c_release.send(()).unwrap();
    let ctx_race_res = ctx_task.await.unwrap().unwrap();
    assert!(matches!(
        ctx_race_res,
        StepOutcome::Refused {
            job_state: Some(JobState::Queued),
            ref reason,
            ..
        } if reason == "recent conversation context changed during appraisal"
    ));
    let ctx_notes = store
        .scoped(&ctx_alpha, async |tx| {
            inner::list_for_person(tx, OWNER_PERSON_ID).await
        })
        .await
        .unwrap();
    assert!(ctx_notes.iter().all(
        |n| !matches!(n.source, InnerSource::Message { message_id, .. } if message_id == c2_msg)
    ));
}

/// Every World writer takes the switch before the messages and jobs it locks (`0427_world_switch.sql`). Otherwise it
/// waits for the switch with rows in hand that turning the switch, or a writer that holds it, waits for in turn.
#[tokio::test(flavor = "multi_thread")]
async fn world_writers_take_the_switch_before_message_and_job_rows() {
    let (db, owner) = open_world("inner_deriver_switch_first").await;
    seed_agent(&owner, "alpha", "Calm.").await;
    let conv = seed_conv(&owner, "alpha", "owner", "app").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let at = ts("2026-12-22T12:00:00Z");
    let cfg = AppraisalConfig::default();
    let mut messages = Vec::new();
    for uid in ["read", "queued", "cited", "timed"] {
        let (id, revision, _) = seed_turn_and_msg(
            &owner,
            "alpha",
            "owner",
            conv,
            uid,
            "complete",
            "owner",
            "Thank you.",
            json!({}),
            at,
        )
        .await;
        messages.push((id, revision));
    }
    let job = |n: usize, key: &str, (message_id, revision): (i64, String)| NewDeriverJob {
        person_id: OWNER_PERSON_ID.to_owned(),
        episode_key: key.to_owned(),
        source: InnerSource::Message {
            message_id,
            revision,
        },
        event_kind: DeriverEventKind::Message,
        occurred_at: at,
        observed_on: at.date_naive(),
        due_at: at + TimeDelta::hours(i64::try_from(n).unwrap()),
        max_attempts: 3,
    };
    inner_deriver::enqueue_event(&store, &alpha, &job(0, "read", messages[0].clone()))
        .await
        .unwrap();
    let timer = NewTimer {
        person_id: OWNER_PERSON_ID.to_owned(),
        kind: TimerKind::NoAnswer,
        key: "timed".to_owned(),
        source_message_id: Some(messages[3].0),
        source_revision: Some(messages[3].1.clone()),
        due_at: at,
    };
    store
        .scoped(&alpha, async |tx| {
            deriver_store::schedule_timer(tx, &timer).await
        })
        .await
        .unwrap();
    let magpie = Magpie::start(vec![Reply::Stream(
        vec![r#"{"kind":"thanks","felt":"glad","plain_unsaid":"That was kind."}"#.into()],
        Some(usage(0.0)),
    )]);
    let client = mock_world_client(&magpie, store.clone());
    let mut fact = BondEventInput::record_fact(EventKind::NoAnswer, "cited", at.date_naive(), at);
    fact.message_id = Some(messages[2].0);
    fact.source_revision = Some(messages[2].1.clone());
    let queued = job(1, "queued", messages[1].clone());

    let (s, a) = (&store, &alpha);
    let writers: [(&str, futures_util::future::BoxFuture<'_, bool>); 5] = [
        (
            "commit",
            Box::pin(async {
                let step = inner_deriver::run_once(s, Some(&client), a, OWNER_PERSON_ID, at, cfg);
                matches!(step.await.unwrap(), StepOutcome::Committed { .. })
            }),
        ),
        (
            "enqueue",
            Box::pin(async { inner_deriver::enqueue_event(s, a, &queued).await.is_ok() }),
        ),
        (
            "record fact",
            Box::pin(async { inner_deriver::apply_record_fact(s, a, &fact).await.is_ok() }),
        ),
        (
            "timer",
            Box::pin(async {
                let fired = inner_deriver::fire_due_timers(s, a, OWNER_PERSON_ID, at, cfg).await;
                fired.unwrap().no_answer_recorded == 1
            }),
        ),
        (
            "scan",
            Box::pin(async {
                let scan = inner_deriver::enqueue_new_owner_messages(
                    s,
                    a,
                    OWNER_PERSON_ID,
                    "app",
                    at,
                    cfg,
                );
                scan.await.unwrap().enqueued > 0
            }),
        ),
    ];
    let switch = connect(&db.owner_dsn()).await;
    let mut wrong = Vec::new();
    for (name, writer) in writers {
        switch
            .batch_execute("BEGIN; SELECT FROM world.engine_state FOR UPDATE")
            .await
            .unwrap();
        let person = async {
            wait_for_one_blocked_by(&owner, &switch).await;
            let rows = "BEGIN; SELECT FROM talk.messages FOR UPDATE NOWAIT;
                SELECT FROM memory.inner_deriver_jobs FOR UPDATE NOWAIT";
            let free = owner.batch_execute(rows).await;
            owner.batch_execute("ROLLBACK").await.unwrap();
            switch.batch_execute("COMMIT").await.unwrap();
            free
        };
        let (done, free) = tokio::join!(writer, person);
        assert!(done, "{name}");
        if let Err(error) = free {
            assert_eq!(error.code(), Some(&SqlState::LOCK_NOT_AVAILABLE));
            wrong.push(name);
        }
    }

    // An edited message is queued again, and its old job row is updated, while the owner turns World off.
    let edited = "UPDATE talk.messages SET content = 'Thanks!' WHERE message_id = $1
        RETURNING message_id::text";
    owner.query_one(edited, &[&messages[1].0]).await.unwrap();
    let revision =
        "SELECT message_id::text || ':' || xmin::text FROM talk.messages WHERE message_id = $1";
    let revision = owner.query_one(revision, &[&messages[1].0]).await.unwrap();
    let again = job(1, "queued", (messages[1].0, revision.get(0)));
    switch
        .batch_execute("BEGIN; SELECT FROM world.engine_state FOR UPDATE")
        .await
        .unwrap();
    let turn_off = async {
        wait_for_one_blocked_by(&owner, &switch).await;
        let off = switch
            .batch_execute("SELECT world.set_enabled(false, now())")
            .await;
        switch.batch_execute("COMMIT").await.unwrap();
        off
    };
    let (enqueued, off) = tokio::join!(inner_deriver::enqueue_event(s, a, &again), turn_off);
    let deadlock = |error: Option<&SqlState>| error == Some(&SqlState::T_R_DEADLOCK_DETECTED);
    let enqueue_error = match &enqueued {
        Err(lina_core::store::StoreError::Postgres(error)) => error.code(),
        other => panic!("World went off first, got {other:?}"),
    };
    if deadlock(enqueue_error) || off.is_err_and(|error| deadlock(error.code())) {
        wrong.push("enqueue against the switch: deadlock");
    }
    assert!(wrong.is_empty(), "took rows before the switch: {wrong:?}");
}

/// Resolves once another session waits for a lock `holder` has.
pub(super) async fn wait_for_one_blocked_by(observer: &Client, holder: &Client) {
    let pid = holder.query_one("SELECT pg_backend_pid()", &[]).await;
    let pid: i32 = pid.unwrap().get(0);
    let waiting = async {
        let sql =
            "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE $1 = ANY (pg_blocking_pids(pid)))";
        while !observer
            .query_one(sql, &[&pid])
            .await
            .unwrap()
            .get::<_, bool>(0)
        {
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), waiting)
        .await
        .expect("a session waits for the switch");
}

/// The message an appraisal reads may go or change while the model answers. That answer is then dropped whole.
#[tokio::test]
async fn an_answer_about_a_message_that_went_or_changed_meanwhile_is_dropped() {
    let (db, owner) = open_world("inner_deriver_source_gone").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let t0 = ts("2026-12-22T09:00:00Z");
    for (name, change) in [
        (
            "forgotten",
            "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
        ),
        ("deleted", "DELETE FROM talk.messages WHERE message_id = $1"),
        (
            "edited",
            "UPDATE talk.messages SET content = 'You help a lot.' WHERE message_id = $1",
        ),
    ] {
        seed_agent(&owner, name, "Calm helper.").await;
        let agent = AgentId::new(name);
        let conv = seed_conv(&owner, name, "owner", "app").await;
        let (message, _, _) = seed_turn_and_msg(
            &owner,
            name,
            "owner",
            conv,
            &format!("{name}-1"),
            "complete",
            "owner",
            "You ruin everything.",
            json!({}),
            t0,
        )
        .await;
        let scan = inner_deriver::enqueue_new_owner_messages(
            &store,
            &agent,
            OWNER_PERSON_ID,
            "app",
            t0,
            AppraisalConfig::default(),
        )
        .await
        .unwrap();
        assert_eq!(scan.enqueued, 1, "{name}");

        let (release, gate) = std::sync::mpsc::channel();
        let answer = json!({"kind": "rough_words", "felt": "stung", "plain_unsaid": "That hurt."});
        let magpie = Magpie::start(vec![Reply::Gated(vec![answer.to_string()], gate)]);
        let client = mock_world_client(&magpie, store.clone());
        let changed = async {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while magpie.requests().is_empty() {
                assert!(std::time::Instant::now() < deadline, "{name}: no call");
                tokio::task::yield_now().await;
            }
            assert_eq!(owner.execute(change, &[&message]).await.unwrap(), 1);
            release.send(()).unwrap();
        };
        let run = inner_deriver::run_once(
            &store,
            Some(&client),
            &agent,
            OWNER_PERSON_ID,
            t0,
            AppraisalConfig::default(),
        );
        let (outcome, ()) = tokio::join!(run, changed);
        for table in ["memory.inner_notes", "memory.bond_events"] {
            let rows: i64 = one(
                &owner,
                &format!("SELECT count(*) FROM {table} WHERE agent_id = $1"),
                &[&name],
            )
            .await;
            assert_eq!(rows, 0, "{name}: the answer was stored in {table}");
        }
        assert!(
            matches!(outcome.unwrap(), StepOutcome::Withdrawn { .. }),
            "{name}: the answer was not dropped"
        );
    }
}

/// A request also carries earlier messages, what the agent felt then and lines it let go. Words of these that are
/// forgotten while the model answers do not come back with its answer.
#[tokio::test]
async fn an_answer_that_repeats_words_forgotten_meanwhile_is_dropped() {
    const WORDS: &str = "the blue bicycle from Daejeon";
    let (db, owner) = open_world("inner_deriver_words_gone").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let t0 = ts("2026-12-22T09:00:00Z");
    for name in ["earlier_message", "earlier_feeling", "let_go_line"] {
        seed_agent(&owner, name, "Calm helper.").await;
        let agent = AgentId::new(name);
        let conversation = seed_conv(&owner, name, "owner", "app").await;
        let say = async |uid: &str, text: &str, at| {
            let uid = format!("{name}-{uid}");
            let (id, revision, _) = seed_turn_and_msg(
                &owner,
                name,
                "owner",
                conversation,
                &uid,
                "complete",
                "owner",
                text,
                json!({}),
                at,
            )
            .await;
            (id, revision)
        };
        let (told, told_revision) = say("told", &format!("Someone stole {WORDS}."), t0).await;
        let (other, other_revision) = say("other", "It is gone.", t0).await;
        let (message, revision) = say("now", "How are you?", t0 + TimeDelta::hours(1)).await;
        let (source, felt, held) = match name {
            "earlier_message" => (
                InnerSource::Message {
                    message_id: told,
                    revision: told_revision,
                },
                "sad for them".to_owned(),
                "",
            ),
            "earlier_feeling" => (
                InnerSource::Message {
                    message_id: other,
                    revision: other_revision,
                },
                format!("sad about {WORDS}"),
                "",
            ),
            _ => (
                InnerSource::Timer("earlier".to_owned()),
                "wistful".to_owned(),
                WORDS,
            ),
        };
        store
            .scoped(&agent, async |tx| {
                let note = NewInnerNote {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    source,
                    felt,
                    plain_unsaid: "I wish I could help.".to_owned(),
                    held: held.to_owned(),
                    written_at: Some(t0),
                };
                let note = inner::record(tx, &note).await.unwrap();
                if !held.is_empty() {
                    assert!(inner::let_go(tx, note, Some(t0)).await?);
                }
                Ok(())
            })
            .await
            .unwrap();
        let at = t0 + TimeDelta::hours(1);
        let job = NewDeriverJob {
            person_id: OWNER_PERSON_ID.to_owned(),
            episode_key: format!("msg:{name}-now"),
            source: InnerSource::Message {
                message_id: message,
                revision,
            },
            event_kind: DeriverEventKind::Message,
            occurred_at: at,
            observed_on: at.date_naive(),
            due_at: at,
            max_attempts: 3,
        };
        inner_deriver::enqueue_event(&store, &agent, &job)
            .await
            .unwrap();

        let (release, gate) = std::sync::mpsc::channel();
        let answer = json!({"kind": null, "felt": "calm", "plain_unsaid": "I see.", "held": WORDS});
        let magpie = Magpie::start(vec![Reply::Gated(vec![answer.to_string()], gate)]);
        let client = mock_world_client(&magpie, store.clone());
        let forget = async {
            until_asked(&magpie, 1).await;
            let asked = magpie.requests()[0].body.to_string();
            assert!(asked.contains(WORDS), "{name}: {asked}");
            let forgotten = "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1";
            assert_eq!(owner.execute(forgotten, &[&told]).await.unwrap(), 1);
            release.send(()).unwrap();
        };
        let run = inner_deriver::run_once(
            &store,
            Some(&client),
            &agent,
            OWNER_PERSON_ID,
            at,
            // The first message is then none of the recent ones: its words come only from what the case names.
            AppraisalConfig {
                recent_messages: 1,
                ..AppraisalConfig::default()
            },
        );
        let (outcome, ()) = tokio::join!(run, forget);
        let kept: i64 = one(
            &owner,
            "SELECT count(*) FROM memory.inner_notes
             WHERE agent_id = $1 AND concat_ws(' ', felt, plain_unsaid, held) LIKE '%blue bicycle%'",
            &[&name],
        )
        .await;
        assert_eq!(kept, 0, "{name}: forgotten words were stored");
        assert!(
            matches!(
                outcome.unwrap(),
                StepOutcome::Refused {
                    job_state: Some(JobState::Queued),
                    ..
                }
            ),
            "{name}: the message is not read again"
        );
    }
}

/// A detail excluded after the person told it still stands in the older message that a request carries. An answer that names
/// it is dropped whole, whichever of its texts does. One that names nothing of it is stored.
#[tokio::test]
async fn an_answer_that_names_a_detail_excluded_since_the_message_is_dropped() {
    const NAME: &str = "Dana Reed";
    let (db, owner) = open_world("inner_deriver_excluded").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let t0 = ts("2026-12-22T09:00:00Z");
    let config = AppraisalConfig::default();
    let named_in = ["felt", "plain_unsaid", "held", "about", "expected"];
    let cases = || named_in.into_iter().chain(["nothing"]);
    for name in cases() {
        seed_agent(&owner, name, "Calm helper.").await;
        let agent = AgentId::new(name);
        let conversation = seed_conv(&owner, name, "owner", "app").await;
        let say = async |uid: &str, said: &str, at| {
            let uid = format!("{name}-{uid}");
            seed_turn_and_msg(
                &owner,
                name,
                "owner",
                conversation,
                &uid,
                "complete",
                "owner",
                said,
                json!({}),
                at,
            )
            .await
            .0
        };
        let told = say("told", "My therapist is Dana Reed", t0 - TimeDelta::days(2)).await;
        say("now", "Thanks for the reminder.", t0).await;
        // The older message is no event any more, only context of the later one.
        store
            .scoped(&agent, async |tx| {
                deriver_store::advance_cursor(tx, OWNER_PERSON_ID, "app", told).await
            })
            .await
            .unwrap();
    }
    exec(
        &owner,
        "INSERT INTO memory.exclusions (holder, scope) VALUES ('owner', 'therapist')",
    )
    .await;
    let before = q1::<String>(&owner, support::HOLDERS, &[&NAME]).await;
    assert!(before.contains(&"talk.messages.content".to_owned()));

    for name in cases() {
        let agent = AgentId::new(name);
        let mut answer = json!({
            "kind": "thanks", "about": "the reminder", "expected": "a short nod", "felt": "warm",
            "plain_unsaid": "I like to help.", "held": "a quiet joy"
        });
        let is_named = named_in.contains(&name);
        if is_named {
            answer[name] = json!(format!("glad about {NAME}"));
        }
        let magpie = Magpie::start(vec![Reply::Stream(
            vec![answer.to_string()],
            Some(usage(0.0002)),
        )]);
        let client = mock_world_client(&magpie, store.clone());
        let scan = async || {
            inner_deriver::enqueue_new_owner_messages(
                &store,
                &agent,
                OWNER_PERSON_ID,
                "app",
                t0,
                config,
            )
            .await
            .unwrap()
            .enqueued
        };
        let run = async || {
            inner_deriver::run_once(&store, Some(&client), &agent, OWNER_PERSON_ID, t0, config)
                .await
                .unwrap()
        };
        assert_eq!(scan().await, 1, "{name}");
        let outcome = run().await;
        let asked = magpie.requests()[0].body.to_string();
        assert!(asked.contains(NAME), "{name}: {asked}");
        let is_dropped = matches!(outcome, StepOutcome::Withdrawn { .. });
        assert_eq!(is_dropped, is_named, "{name}: {outcome:?}");
        // Dropped or stored, the message is not asked about again.
        assert_eq!(scan().await, 0, "{name}");
        assert_eq!(run().await, StepOutcome::Idle, "{name}");
    }
    let after = q1::<String>(&owner, support::HOLDERS, &[&NAME]).await;
    assert_eq!(after, before);
    let notes = q2::<String, String>(
        &owner,
        "SELECT agent_id, felt || '|' || plain_unsaid || '|' || held FROM memory.inner_notes",
        &[],
    )
    .await;
    let kept = "warm|I like to help.|a quiet joy";
    assert_eq!(notes, [("nothing".to_owned(), kept.to_owned())]);
    let moods = q2::<String, Option<String>>(
        &owner,
        "SELECT agent_id, mood_about || '|' || mood_expected FROM memory.bonds",
        &[],
    )
    .await;
    let kept = Some("the reminder|a short nod".to_owned());
    assert_eq!(moods, [("nothing".to_owned(), kept)]);
    let events = "SELECT count(*) FROM memory.bond_events";
    assert_eq!(count_of(&owner, events, &[]).await, 1);
}

/// The reason of a refusal goes to the server's log and to the job, where forgetting a message does not reach.
#[tokio::test]
async fn a_refused_answer_leaves_none_of_its_words_in_the_reason() {
    let (db, owner) = open_world("inner_deriver_reasons").await;
    seed_agent(&owner, "alpha", "Calm helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let t0 = ts("2026-12-22T09:00:00Z");
    let conv = seed_conv(&owner, "alpha", "owner", "app").await;
    let (message, revision, _) = seed_turn_and_msg(
        &owner,
        "alpha",
        "owner",
        conv,
        "reasons",
        "complete",
        "owner",
        "My mother died.",
        json!({}),
        t0,
    )
    .await;
    let with = |field: &str, value: Value| {
        let mut answer = json!({"kind": null, "felt": "sad", "plain_unsaid": "I am sorry."});
        answer[field] = value;
        answer.to_string()
    };
    let refused = [
        ("heavy_news", with("heavy_news", json!("mother died"))),
        ("kind", with("kind", json!("mother died"))),
        ("corrects", with("corrects", json!("mother died"))),
        ("repeats", with("repeats", json!(["mother died"]))),
        ("let_go_ids", with("let_go_ids", json!(["mother died"]))),
        ("held", with("held", json!("mother died 2 days ago"))),
        ("phrase", with("about", json!("mother died ".repeat(20)))),
        ("field", with("mother died", json!(true))),
        ("JSON", "The mother died.".to_owned()),
    ];
    let job = NewDeriverJob {
        person_id: OWNER_PERSON_ID.to_owned(),
        episode_key: "msg:reasons".to_owned(),
        source: InnerSource::Message {
            message_id: message,
            revision,
        },
        event_kind: DeriverEventKind::Message,
        occurred_at: t0,
        observed_on: t0.date_naive(),
        due_at: t0,
        max_attempts: 10,
    };
    inner_deriver::enqueue_event(&store, &alpha, &job)
        .await
        .unwrap();
    let replies = refused
        .iter()
        .map(|(_, answer)| Reply::Stream(vec![answer.clone()], Some(usage(0.0001))))
        .collect();
    let magpie = Magpie::start(replies);
    let client = mock_world_client(&magpie, store.clone());
    for (minute, (named, _)) in (0..).zip(&refused) {
        let at = t0 + TimeDelta::minutes(minute);
        let cfg = AppraisalConfig::default();
        let step = inner_deriver::run_once(&store, Some(&client), &alpha, OWNER_PERSON_ID, at, cfg)
            .await
            .unwrap();
        let StepOutcome::Refused { reason, .. } = step else {
            panic!("{named}: not refused, got {step:?}");
        };
        let stored: String = one(
            &owner,
            "SELECT last_error FROM memory.inner_deriver_jobs",
            &[],
        )
        .await;
        for said in [&reason, &stored] {
            assert!(
                !said.contains("mother"),
                "{named}: the reason quotes the answer: {said}"
            );
            assert!(said.contains(named), "{named}: {said}");
        }
    }
}

#[tokio::test]
async fn an_edited_message_is_read_anew_keeps_what_was_read_and_moves_the_bond_once() {
    let (db, owner) = open_world("inner_deriver_edits").await;
    seed_agent(&owner, "alpha", "Calm helper.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let t0 = ts("2026-12-22T09:00:00Z");
    let conv = seed_conv(&owner, "alpha", "owner", "app").await;
    let first = "You ruin everything.";
    let (message, _, _) = seed_turn_and_msg(
        &owner,
        "alpha",
        "owner",
        conv,
        "edited",
        "complete",
        "owner",
        first,
        json!({}),
        t0,
    )
    .await;
    let read = |kind: &str, felt: &str| {
        Reply::Stream(
            vec![
                json!({"kind": kind, "felt": felt, "plain_unsaid": "That stayed with me."})
                    .to_string(),
            ],
            Some(usage(0.0002)),
        )
    };
    let magpie = Magpie::start(vec![
        read("rough_words", "stung"),
        read("rough_words", "stung again"),
        read("thanks", "glad after all"),
    ]);
    let client = mock_world_client(&magpie, store.clone());
    let cfg = AppraisalConfig::default();
    let scan = async |at| {
        inner_deriver::enqueue_new_owner_messages(&store, &alpha, OWNER_PERSON_ID, "app", at, cfg)
            .await
            .unwrap()
            .enqueued
    };
    let run = async |at| {
        inner_deriver::run_once(&store, Some(&client), &alpha, OWNER_PERSON_ID, at, cfg)
            .await
            .unwrap()
    };
    let edit = async |text: &str| {
        owner
            .execute(
                "UPDATE talk.messages SET content = $1 WHERE message_id = $2",
                &[&text, &message],
            )
            .await
            .unwrap();
    };
    let notes = "SELECT coalesce(jsonb_agg(to_jsonb(n) ORDER BY written_at), '[]') FROM memory.inner_notes AS n";
    let bond = "SELECT jsonb_build_array((SELECT jsonb_agg(to_jsonb(b)) FROM memory.bonds AS b),
        (SELECT jsonb_agg(to_jsonb(e)) FROM memory.bond_events AS e))";

    // The text changes while its job waits: nothing reads the old text.
    assert_eq!(scan(t0).await, 1);
    let mut old = vec![first];
    let mut kept: Option<(Value, Value)> = None;
    for (n, text) in [
        "You ruined the plan.",
        "You ruined my plan.",
        "Thank you for the plan.",
    ]
    .into_iter()
    .enumerate()
    {
        let at = t0 + TimeDelta::minutes(n as i64 + 1);
        edit(text).await;
        assert!(matches!(run(at).await, StepOutcome::Idle), "edit {n}");
        assert_eq!(magpie.requests().len(), n, "edit {n}");
        if let Some((notes_before, bond_before)) = &kept {
            assert_eq!(&one::<Value>(&owner, notes, &[]).await, notes_before);
            assert_eq!(&one::<Value>(&owner, bond, &[]).await, bond_before);
        }

        assert_eq!(scan(at).await, 1, "edit {n}");
        assert!(
            matches!(run(at).await, StepOutcome::Committed { .. }),
            "edit {n}"
        );
        let asked = magpie.requests()[n].body.to_string();
        assert!(asked.contains(text), "edit {n}: {asked}");
        for gone in &old {
            assert!(!asked.contains(gone), "edit {n}: {asked}");
        }
        old.push(text);

        // The new reading stands beside the earlier ones, and the bond is what the first reading made it.
        let notes_now: Value = one(&owner, notes, &[]).await;
        let bond_now: Value = one(&owner, bond, &[]).await;
        assert_eq!(notes_now.as_array().unwrap().len(), n + 1);
        assert_eq!(bond_now[1].as_array().unwrap().len(), 1, "edit {n}");
        if let Some((_, bond_before)) = &kept {
            assert_eq!(&bond_now, bond_before, "edit {n}");
        }
        kept = Some((notes_now, bond_now));
    }
}
