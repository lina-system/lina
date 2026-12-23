//! Shared World events, per-agent observations, private exchanges, Timeline posts,
//! independent-source counting, withdrawal propagation, and immutable fiction origin (lina#2194).

use std::collections::BTreeMap;

use lina_core::memory::interpretations::{self, NewInterpretation};
use lina_core::store::{AgentId, OwnerStore, Store};
use lina_core::world::context::FictionOrigin;
use lina_core::world::events::{
    self, EventCorrection, EventKind, NewEvent, PrivateExchangeOutcome, TrustGrade,
};
use serde_json::json;
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::*;

struct RegularEvent<'a> {
    occurred_at: &'a str,
    participants: &'a [&'a str],
    cause: &'a str,
    summary: &'a str,
    made_from: &'a [&'a str],
    trust_grade: &'a str,
    views: serde_json::Value,
}

async fn commit_regular_event(owner: &Client, ev: RegularEvent<'_>) -> (Uuid, i32, Vec<Uuid>) {
    let row = owner
        .query_one(
            "SELECT event_id, revision, observation_ids
             FROM world.commit_event(NULL, 'event', $1::text::timestamptz, $2, $3, NULL, $4, NULL, $5, $6, $7)",
            &[
                &ev.occurred_at,
                &ev.participants,
                &ev.cause,
                &ev.summary,
                &ev.made_from,
                &ev.trust_grade,
                &ev.views,
            ],
        )
        .await
        .unwrap();
    (row.get(0), row.get(1), row.get(2))
}

#[tokio::test]
async fn shared_event_is_written_only_by_world_and_keeps_identity_time_participants_cause_revision()
{
    let (db, owner) = open_world("world_events_writer_only").await;
    let alpha = agent(&db, "alpha").await;

    let (event_id, revision, obs_ids) = commit_regular_event(
        &owner,
        RegularEvent {
            occurred_at: "2026-12-01T09:00:00Z",
            participants: &["beta", "alpha", "alpha"],
            cause: "morning_rain",
            summary: "Shared shelter at the lantern cafe.",
            made_from: &[],
            trust_grade: "external",
            views: json!({"alpha": "Met beta under the awning.", "beta": "Met alpha under the awning."}),
        },
    )
    .await;

    check! {
        revision => 1;
        obs_ids.len() => 2;
        q3::<Vec<String>, String, i32>(
            &owner,
            "SELECT participants, cause, revision FROM world.shared_events WHERE event_id = $1",
            &[&event_id],
        ).await => [(vec!["alpha".into(), "beta".into()], "morning_rain".into(), 1)];
        one::<String>(
            &owner,
            "SELECT to_char(occurred_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') FROM world.shared_events WHERE event_id = $1",
            &[&event_id],
        ).await => "2026-12-01T09:00:00Z";
    }

    // Agents have neither direct table access nor execute access to World writer functions.
    refused! { &alpha, SqlState::INSUFFICIENT_PRIVILEGE =>
        "SELECT * FROM world.shared_events";
        "INSERT INTO world.shared_events (occurred_at, participants, cause, summary) VALUES (now(), ARRAY['alpha'], 'fake', 'fake')";
        "UPDATE world.shared_events SET cause = 'tampered'";
        "DELETE FROM world.shared_events";
        "SELECT world.commit_event(NULL, 'event', now(), ARRAY['alpha'], 'fake', NULL, 'fake', NULL, '{}', 'external', '{\"alpha\":\"fake\"}')";
        "SELECT world.withdraw_event('00000000-0000-0000-0000-000000000000', 1, now())";
    }
}

#[tokio::test]
async fn observations_isolate_two_participants_and_absent_agent_with_heard_source() {
    let (db, owner) = open_world("world_events_observations").await;
    let (event_id, _, obs_ids) = commit_regular_event(
        &owner,
        RegularEvent {
            occurred_at: "2026-12-01T10:00:00Z",
            participants: &["alpha", "beta"],
            cause: "secret_event_cause",
            summary: "Private summary with hidden detail",
            made_from: &[],
            trust_grade: "external",
            views: json!({
                "alpha": "Alpha saw a blue umbrella.",
                "beta": "Beta heard footsteps in the lane."
            }),
        },
    )
    .await;

    let alpha = agent(&db, "alpha").await;
    let beta = agent(&db, "beta").await;
    let gamma = agent(&db, "gamma").await;

    check! {
        q3::<String, String, String>(
            &alpha,
            "SELECT how, detail, source_ref FROM world.observations",
            &[],
        ).await => [(
            "witnessed".into(),
            "Alpha saw a blue umbrella.".into(),
            format!("world:event:{event_id}@1"),
        )];
        q3::<String, String, String>(
            &beta,
            "SELECT how, detail, source_ref FROM world.observations",
            &[],
        ).await => [(
            "witnessed".into(),
            "Beta heard footsteps in the lane.".into(),
            format!("world:event:{event_id}@1"),
        )];
        count_of(&gamma, "SELECT count(*) FROM world.observations", &[]).await => 0;
    }

    // Mismatched participant_views (extra absent agent or missing participant) are refused.
    let bad_views = owner
        .execute(
            "SELECT world.commit_event(NULL, 'event', now(), ARRAY['alpha', 'beta'], 'c', NULL, 's', NULL, '{}', 'external', $1)",
            &[&json!({"alpha": "a", "beta": "b", "gamma": "leak"})],
        )
        .await;
    check! { err_code(bad_views) => SqlState::CHECK_VIOLATION; }

    // Alpha relays only a limited detail to absent agent gamma.
    let alpha_obs = obs_ids[0];
    let heard_id: Uuid = one(
        &owner,
        "SELECT world.record_heard_observation_from_obs(NULL, 'gamma', $1, 'Alpha mentioned a wet lane.', '2026-12-01T11:00:00Z')",
        &[&alpha_obs],
    )
    .await;
    let heard_row = gamma
        .query_one(
            "SELECT observation_id, how, heard_from_agent, heard_from_observation_id, source_ref, detail
             FROM world.observations",
            &[],
        )
        .await
        .unwrap();
    check! {
        heard_row.get::<_, Uuid>(0) => heard_id;
        heard_row.get::<_, String>(1) => "heard";
        heard_row.get::<_, String>(2) => "alpha";
        heard_row.get::<_, Uuid>(3) => alpha_obs;
        heard_row.get::<_, String>(4) => format!("obs:{alpha_obs}");
        heard_row.get::<_, String>(5) => "Alpha mentioned a wet lane.";
    }
    let gamma_detail: String = heard_row.get(5);
    assert!(!gamma_detail.contains("blue umbrella"));
    assert!(!gamma_detail.contains("secret_event_cause"));
    assert!(!gamma_detail.contains("hidden detail"));
    assert!(!gamma_detail.contains("footsteps"));

    refused! { &alpha, SqlState::INSUFFICIENT_PRIVILEGE =>
        "INSERT INTO world.observations (event_id, event_revision, agent_id, how, source_ref, detail) VALUES (gen_random_uuid(), 1, 'alpha', 'witnessed', 'fake', 'fake')";
        "UPDATE world.observations SET detail = 'tampered'";
        "DELETE FROM world.observations";
    }
}

#[tokio::test]
async fn two_agents_keep_distinct_interpretations_without_mutating_event_or_sibling_observation() {
    let (db, owner) = open_world("world_events_interpretations").await;
    let (event_id, _, obs_ids) = commit_regular_event(
        &owner,
        RegularEvent {
            occurred_at: "2026-12-01T12:00:00Z",
            participants: &["alpha", "beta"],
            cause: "late_arrival",
            summary: "Beta arrived ten minutes after noon.",
            made_from: &[],
            trust_grade: "external",
            views: json!({
                "alpha": "Waited ten minutes for beta.",
                "beta": "Arrived ten minutes after noon."
            }),
        },
    )
    .await;
    let (alpha_obs, beta_obs) = (obs_ids[0], obs_ids[1]);

    let event_before: serde_json::Value = one(
        &owner,
        "SELECT to_jsonb(e) FROM world.shared_events AS e WHERE event_id = $1",
        &[&event_id],
    )
    .await;
    let obs_before: serde_json::Value = one(
        &owner,
        "SELECT jsonb_agg(to_jsonb(o) ORDER BY agent_id) FROM world.observations AS o WHERE event_id = $1",
        &[&event_id],
    )
    .await;

    let alpha = agent(&db, "alpha").await;
    let beta = agent(&db, "beta").await;

    alpha
        .query_one(
            "SELECT * FROM memory.record_world_interpretation(NULL, $1, $2, 'Alpha felt brushed off.', 'external', now())",
            &[&format!("event:{event_id}"), &vec![alpha_obs]],
        )
        .await
        .unwrap();
    beta
        .query_one(
            "SELECT * FROM memory.record_world_interpretation(NULL, $1, $2, 'Beta assumed the train was late.', 'external', now())",
            &[&format!("event:{event_id}"), &vec![beta_obs]],
        )
        .await
        .unwrap();

    // Neither agent can read the other's interpretation or cite the other's observation.
    check! {
        query_strs(&alpha, "SELECT text FROM memory.world_interpretations").await => ["Alpha felt brushed off."];
        query_strs(&beta, "SELECT text FROM memory.world_interpretations").await => ["Beta assumed the train was late."];
        err_code(
            alpha
                .query_one(
                    "SELECT * FROM memory.record_world_interpretation(NULL, 'steal', $1, 'Peeked.', 'external', now())",
                    &[&vec![beta_obs]],
                )
                .await,
        ) => SqlState::CHECK_VIOLATION;
    }

    let event_after: serde_json::Value = one(
        &owner,
        "SELECT to_jsonb(e) FROM world.shared_events AS e WHERE event_id = $1",
        &[&event_id],
    )
    .await;
    let obs_after: serde_json::Value = one(
        &owner,
        "SELECT jsonb_agg(to_jsonb(o) ORDER BY agent_id) FROM world.observations AS o WHERE event_id = $1",
        &[&event_id],
    )
    .await;
    check! {
        event_after => event_before;
        obs_after => obs_before;
    }
}

#[tokio::test]
async fn private_exchange_keeps_only_outcome_and_post_points_separately_to_event() {
    let (db, owner) = open_world("world_events_exchange_and_post").await;
    let views = json!({
        "alpha": "Met beta privately; agreed to revisit the plan Friday.",
        "beta": "Met alpha privately; agreed to revisit the plan Friday."
    });

    // Transcript, message, and room keys are rejected.
    for bad in [
        json!({"summary": "Talked.", "transcript": ["a: hi"]}),
        json!({"summary": "Talked.", "messages": [{"text": "hi"}]}),
        json!({"summary": "Talked.", "conversation_id": "conv-1"}),
        json!({"summary": "Talked.", "room_id": "room-1"}),
    ] {
        let res = owner
            .execute(
                "SELECT world.commit_event(NULL, 'private_exchange', '2026-12-01T14:00:00Z', ARRAY['alpha', 'beta'], 'check_in', NULL, 'Private check-in', $1, '{}', 'external', $2)",
                &[&bad, &views],
            )
            .await;
        check! { err_code(res) => SqlState::CHECK_VIOLATION; }
    }

    // Fewer than two participants is rejected for a private exchange.
    let solo = owner
        .execute(
            "SELECT world.commit_event(NULL, 'private_exchange', '2026-12-01T14:00:00Z', ARRAY['alpha'], 'check_in', NULL, 'Solo', $1, '{}', 'external', $2)",
            &[&json!({"alpha": "alone"}), &json!({"alpha": "alone"})],
        )
        .await;
    check! { err_code(solo) => SqlState::CHECK_VIOLATION; }

    let row = owner
        .query_one(
            "SELECT event_id, revision, observation_ids
             FROM world.commit_event(NULL, 'private_exchange', '2026-12-01T14:00:00Z', ARRAY['alpha', 'beta'], 'check_in', NULL, 'Private check-in', $1, '{}', 'external', $2)",
            &[
                &json!({"summary": "Agreed to revisit Friday.", "agreement": "friday", "mood_shift": "calmer", "tags": ["plan"]}),
                &views,
            ],
        )
        .await
        .unwrap();
    let event_id: Uuid = row.get(0);

    // Absent agent cannot publish a post about an event it never observed.
    let unauthorized_post = owner
        .execute(
            "SELECT world.publish_post(NULL, $1, 1, 'gamma', 'I was totally there.', '2026-12-02T08:00:00Z')",
            &[&event_id],
        )
        .await;
    check! { err_code(unauthorized_post) => SqlState::INSUFFICIENT_PRIVILEGE; }

    let post_id: Uuid = one(
        &owner,
        "SELECT world.publish_post(NULL, $1, 1, 'alpha', 'Good catch-up this week.', '2026-12-02T08:00:00Z')",
        &[&event_id],
    )
    .await;

    let gamma = agent(&db, "gamma").await;
    // Direct table read does not expose another agent's post.
    check! { count_of(&gamma, "SELECT count(*) FROM world.posts", &[]).await => 0; }
    // Published-post read interface exposes only the published record and distinct publish time.
    let pub_row = gamma
        .query_one(
            "SELECT post_id, author_agent_id, event_id, event_revision, body, origin,
                    to_char(published_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')
             FROM world.read_published_post($1)",
            &[&post_id],
        )
        .await
        .unwrap();
    check! {
        pub_row.get::<_, Uuid>(0) => post_id;
        pub_row.get::<_, String>(1) => "alpha";
        pub_row.get::<_, Uuid>(2) => event_id;
        pub_row.get::<_, i32>(3) => 1;
        pub_row.get::<_, String>(4) => "Good catch-up this week.";
        pub_row.get::<_, String>(5) => "world";
        pub_row.get::<_, String>(6) => "2026-12-02T08:00:00Z";
    }

    let post_cols = query_strs(
        &owner,
        "SELECT column_name::text FROM information_schema.columns
         WHERE table_schema = 'world' AND table_name = 'shared_events'
           AND column_name IN ('transcript', 'conversation_id', 'room_id')",
    )
    .await;
    check! { post_cols.is_empty() => true; }
}

#[tokio::test]
async fn retelling_the_same_event_or_shared_original_counts_as_one_source() {
    let (db, owner) = open_world("world_events_retelling").await;
    let (e1, _, obs1) = commit_regular_event(
        &owner,
        RegularEvent {
            occurred_at: "2026-12-01T15:00:00Z",
            participants: &["alpha", "beta"],
            cause: "rumor",
            summary: "The bakery changed its closing hour.",
            made_from: &[],
            trust_grade: "external",
            views: json!({"alpha": "Bakery closed early.", "beta": "Bakery closed early."}),
        },
    )
    .await;
    let p1: Uuid = one(
        &owner,
        "SELECT world.publish_post(NULL, $1, 1, 'alpha', 'Bakery closed early today.', '2026-12-01T16:00:00Z')",
        &[&e1],
    )
    .await;
    let g_from_alpha: Uuid = one(
        &owner,
        "SELECT world.record_heard_observation_from_obs(NULL, 'gamma', $1, 'Alpha said bakery closed early.', '2026-12-01T16:10:00Z')",
        &[&obs1[0]],
    )
    .await;
    let g_from_beta: Uuid = one(
        &owner,
        "SELECT world.record_heard_observation_from_obs(NULL, 'gamma', $1, 'Beta said bakery closed early.', '2026-12-01T16:20:00Z')",
        &[&obs1[1]],
    )
    .await;
    let g_from_post: Uuid = one(
        &owner,
        "SELECT world.record_heard_observation_from_post(NULL, 'gamma', $1, '2026-12-01T16:30:00Z')",
        &[&p1],
    )
    .await;
    // A separate event retelling E1@1 still resolves to E1's single canonical root source.
    let e1_ref = format!("world:event:{e1}");
    let e1_src = events::event_source_ref(e1, 1);
    let (_, _, obs_retell) = commit_regular_event(
        &owner,
        RegularEvent {
            occurred_at: "2026-12-01T17:00:00Z",
            participants: &["gamma"],
            cause: "retelling",
            summary: "Gamma retold the bakery story.",
            made_from: &[e1_src.as_str()],
            trust_grade: "external",
            views: json!({"gamma": "Retold the bakery story."}),
        },
    )
    .await;

    let gamma = agent(&db, "gamma").await;
    let row = gamma
        .query_one(
            "SELECT source_keys, independent_source_count
             FROM memory.record_world_interpretation(NULL, 'bakery_hours', $1, 'Maybe it closes early.', 'external', now())",
            &[&vec![g_from_alpha, g_from_beta, g_from_post, obs_retell[0]]],
        )
        .await
        .unwrap();
    check! {
        row.get::<_, Vec<String>>(0) => vec![e1_ref.clone()];
        row.get::<_, i32>(1) => 1;
    }

    // Two distinct events derived from the same upstream original still count as one source.
    let (_, _, obs_orig_a) = commit_regular_event(
        &owner,
        RegularEvent {
            occurred_at: "2026-12-01T18:00:00Z",
            participants: &["gamma"],
            cause: "from_msg_a",
            summary: "First note from msg 42.",
            made_from: &["msg:42:42:100"],
            trust_grade: "external",
            views: json!({"gamma": "First note from msg 42."}),
        },
    )
    .await;
    let (_, _, obs_orig_b) = commit_regular_event(
        &owner,
        RegularEvent {
            occurred_at: "2026-12-01T18:05:00Z",
            participants: &["gamma"],
            cause: "from_msg_b",
            summary: "Second note from msg 42.",
            made_from: &["msg:42:42:100"],
            trust_grade: "external",
            views: json!({"gamma": "Second note from msg 42."}),
        },
    )
    .await;
    let shared_row = gamma
        .query_one(
            "SELECT source_keys, independent_source_count
             FROM memory.record_world_interpretation(NULL, 'shared_orig', $1, 'Still one original.', 'external', now())",
            &[&vec![obs_orig_a[0], obs_orig_b[0]]],
        )
        .await
        .unwrap();
    check! {
        shared_row.get::<_, Vec<String>>(0) => vec!["msg:42:42:100".to_owned()];
        shared_row.get::<_, i32>(1) => 1;
    }

    // Adding an unrelated event raises the independent source count to 2.
    let (e_indep, _, obs_indep) = commit_regular_event(
        &owner,
        RegularEvent {
            occurred_at: "2026-12-01T19:00:00Z",
            participants: &["gamma"],
            cause: "separate_visit",
            summary: "Gamma walked past a shuttered door.",
            made_from: &[],
            trust_grade: "external",
            views: json!({"gamma": "Saw the door shuttered."}),
        },
    )
    .await;
    let two_row = gamma
        .query_one(
            "SELECT source_keys, independent_source_count
             FROM memory.record_world_interpretation(NULL, 'bakery_confirmed', $1, 'Two distinct sources.', 'external', now())",
            &[&vec![g_from_alpha, obs_indep[0]]],
        )
        .await
        .unwrap();
    let mut want = vec![e1_ref, format!("world:event:{e_indep}")];
    want.sort();
    check! {
        two_row.get::<_, Vec<String>>(0) => want;
        two_row.get::<_, i32>(1) => 2;
    }
}

#[tokio::test]
async fn correction_and_withdrawal_propagate_to_observations_posts_derived_events_and_recompute_interpretations()
 {
    let (db, _owner) = open_world("world_events_propagation").await;
    let owner_cfg: tokio_postgres::Config = db.owner_dsn().parse().unwrap();
    let owner_store = OwnerStore::connect(owner_cfg, 2).await.unwrap();
    let app_store = Store::connect(&db.app_dsn(), 4).await.unwrap();

    // Commit E1 (participants alpha, beta), E2 derived from E1, E3 independent, and post P1 on E1.
    let mut oc = owner_store.client().await.unwrap();
    let otx = oc.transaction().await.unwrap();
    let e1 = events::commit_event(
        &otx,
        &NewEvent {
            event_id: None,
            kind: EventKind::Event,
            occurred_at_rfc3339: "2026-12-01T09:00:00Z".into(),
            participants: vec!["alpha".into(), "beta".into()],
            cause: "mistaken_note".into(),
            caused_by_event_id: None,
            summary: "Alpha and beta misread the chalkboard.".into(),
            outcome: None,
            made_from: Vec::new(),
            trust_grade: TrustGrade::External,
            participant_views: BTreeMap::from([
                ("alpha".into(), "Saw closed sign.".into()),
                ("beta".into(), "Heard closed sign.".into()),
            ]),
        },
    )
    .await
    .unwrap();
    let alpha_obs_e1 = e1.observation_ids[0];
    let gamma_obs_e1 = events::record_heard_from_observation(
        &otx,
        None,
        "gamma",
        alpha_obs_e1,
        "Alpha mentioned a closed sign.",
        Some("2026-12-01T09:10:00Z"),
    )
    .await
    .unwrap();
    let e2 = events::commit_event(
        &otx,
        &NewEvent {
            event_id: None,
            kind: EventKind::Event,
            occurred_at_rfc3339: "2026-12-01T09:20:00Z".into(),
            participants: vec!["alpha".into()],
            cause: "derived_note".into(),
            caused_by_event_id: Some(e1.event_id),
            summary: "Alpha repeated the closed sign.".into(),
            outcome: None,
            made_from: vec![events::event_source_ref(e1.event_id, e1.revision)],
            trust_grade: TrustGrade::External,
            participant_views: BTreeMap::from([("alpha".into(), "Repeated closed sign.".into())]),
        },
    )
    .await
    .unwrap();
    let e3 = events::commit_event(
        &otx,
        &NewEvent {
            event_id: None,
            kind: EventKind::Event,
            occurred_at_rfc3339: "2026-12-01T10:00:00Z".into(),
            participants: vec!["alpha".into()],
            cause: "park_walk".into(),
            caused_by_event_id: None,
            summary: "Alpha walked past the quiet pond.".into(),
            outcome: None,
            made_from: Vec::new(),
            trust_grade: TrustGrade::External,
            participant_views: BTreeMap::from([("alpha".into(), "Walked by the pond.".into())]),
        },
    )
    .await
    .unwrap();
    let alpha_obs_e3 = e3.observation_ids[0];
    let p1 = events::publish_post(
        &otx,
        None,
        e1.event_id,
        e1.revision,
        "alpha",
        "The shop looked closed.",
        Some("2026-12-01T09:30:00Z"),
    )
    .await
    .unwrap();
    otx.commit().await.unwrap();

    // Alpha records one interpretation built only on E1 and one mixed across E1 + E3.
    let (i_only_e1, i_mixed) = app_store
        .scoped(&AgentId::new("alpha"), async |tx| {
            let only = interpretations::record(
                tx,
                &NewInterpretation {
                    interpretation_id: None,
                    subject_key: "only_e1".into(),
                    observation_ids: vec![alpha_obs_e1],
                    text: "Shop is definitely closed.".into(),
                    trust_grade: "external".into(),
                    at_rfc3339: None,
                },
            )
            .await?;
            let mixed = interpretations::record(
                tx,
                &NewInterpretation {
                    interpretation_id: None,
                    subject_key: "mixed".into(),
                    observation_ids: vec![alpha_obs_e1, alpha_obs_e3],
                    text: "Closed sign and a quiet pond.".into(),
                    trust_grade: "external".into(),
                    at_rfc3339: None,
                },
            )
            .await?;
            Ok((only.interpretation_id, mixed.interpretation_id))
        })
        .await
        .unwrap();
    let i_gamma = app_store
        .scoped(&AgentId::new("gamma"), async |tx| {
            Ok(interpretations::record(
                tx,
                &NewInterpretation {
                    interpretation_id: None,
                    subject_key: "heard_e1".into(),
                    observation_ids: vec![gamma_obs_e1],
                    text: "Gamma heard it closed.".into(),
                    trust_grade: "external".into(),
                    at_rfc3339: None,
                },
            )
            .await?
            .interpretation_id)
        })
        .await
        .unwrap();

    // Withdraw E1: E1, derived E2, all observations (including gamma's heard obs), and P1 withdraw.
    let otx = oc.transaction().await.unwrap();
    let withdrawn =
        events::withdraw_event(&otx, e1.event_id, Some(1), Some("2026-12-01T11:00:00Z"))
            .await
            .unwrap();
    otx.commit().await.unwrap();
    assert!(withdrawn.withdrawn_event_ids.contains(&e1.event_id));
    assert!(withdrawn.withdrawn_event_ids.contains(&e2.event_id));
    assert!(withdrawn.withdrawn_observation_ids.contains(&gamma_obs_e1));
    assert_eq!(withdrawn.withdrawn_post_ids, vec![p1]);

    // Post is no longer readable, and repeating withdrawal is idempotent.
    let otx = oc.transaction().await.unwrap();
    check! {
        events::read_published_post(&otx, p1).await.unwrap() => None;
        events::withdraw_event(&otx, e1.event_id, None, Some("2026-12-01T11:05:00Z"))
            .await
            .unwrap()
            .withdrawn_event_ids
            .is_empty() => true;
    }
    otx.commit().await.unwrap();

    // Gamma's interpretation is withdrawn and scrubbed; alpha's mixed interpretation is stale
    // with only E3 surviving and stale text scrubbed.
    let gamma_rows = app_store
        .scoped(&AgentId::new("gamma"), async |tx| {
            interpretations::list_for_agent(tx).await
        })
        .await
        .unwrap();
    check! {
        gamma_rows[0].interpretation_id => i_gamma;
        gamma_rows[0].state => "withdrawn";
        gamma_rows[0].text => "";
        gamma_rows[0].independent_source_count => 0;
    }

    let alpha_rows = app_store
        .scoped(&AgentId::new("alpha"), async |tx| {
            interpretations::list_for_agent(tx).await
        })
        .await
        .unwrap();
    let only_row = alpha_rows
        .iter()
        .find(|r| r.interpretation_id == i_only_e1)
        .unwrap();
    let mixed_row = alpha_rows
        .iter()
        .find(|r| r.interpretation_id == i_mixed)
        .unwrap();
    check! {
        only_row.state => "withdrawn";
        only_row.text => "";
        mixed_row.state => "stale";
        mixed_row.text => "";
        mixed_row.event_ids => vec![e3.event_id];
        mixed_row.observation_ids => vec![alpha_obs_e3];
        mixed_row.independent_source_count => 1;
    }

    // Stale pre-withdrawal revision is rejected; current stale revision recomputes cleanly.
    let (stale_ok, fresh_ok) = app_store
        .scoped(&AgentId::new("alpha"), async |tx| {
            let stale = interpretations::recompute(tx, i_mixed, 1, "Stale write.", None).await?;
            let fresh = interpretations::recompute(
                tx,
                i_mixed,
                mixed_row.revision,
                "Only the quiet pond remains.",
                Some("2026-12-01T11:10:00Z"),
            )
            .await?;
            Ok((stale, fresh))
        })
        .await
        .unwrap();
    check! {
        stale_ok => false;
        fresh_ok => true;
    }

    // Now test correction rev 1 -> rev 2 on a fresh event, removing participant beta.
    let otx = oc.transaction().await.unwrap();
    let e4 = events::commit_event(
        &otx,
        &NewEvent {
            event_id: None,
            kind: EventKind::PrivateExchange,
            occurred_at_rfc3339: "2026-12-02T09:00:00Z".into(),
            participants: vec!["alpha".into(), "beta".into()],
            cause: "schedule_mixup".into(),
            caused_by_event_id: None,
            summary: "Alpha met beta and gamma.".into(),
            outcome: Some(PrivateExchangeOutcome {
                summary: "Tentative Friday plan.".into(),
                agreement: Some("friday".into()),
                mood_shift: None,
                tags: vec!["plan".into()],
            }),
            made_from: Vec::new(),
            trust_grade: TrustGrade::External,
            participant_views: BTreeMap::from([
                ("alpha".into(), "Met beta at 9.".into()),
                ("beta".into(), "Met alpha at 9.".into()),
            ]),
        },
    )
    .await
    .unwrap();
    let p4 = events::publish_post(
        &otx,
        None,
        e4.event_id,
        e4.revision,
        "alpha",
        "Plans moved to Friday.",
        Some("2026-12-02T09:15:00Z"),
    )
    .await
    .unwrap();
    let corrected = events::correct_event(
        &otx,
        &EventCorrection {
            event_id: e4.event_id,
            expected_revision: 1,
            occurred_at_rfc3339: "2026-12-02T09:00:00Z".into(),
            participants: vec!["alpha".into(), "gamma".into()],
            cause: "corrected_attendees".into(),
            summary: "Alpha met gamma, not beta.".into(),
            outcome: Some(PrivateExchangeOutcome {
                summary: "Confirmed Saturday plan.".into(),
                agreement: Some("saturday".into()),
                mood_shift: None,
                tags: vec!["plan".into()],
            }),
            made_from: Vec::new(),
            trust_grade: TrustGrade::External,
            participant_views: BTreeMap::from([
                ("alpha".into(), "Met gamma at 9.".into()),
                ("gamma".into(), "Met alpha at 9.".into()),
            ]),
            corrected_at_rfc3339: Some("2026-12-02T10:00:00Z".into()),
        },
    )
    .await
    .unwrap();
    otx.commit().await.unwrap();

    check! {
        corrected.new_revision => 2;
        corrected.superseded_observation_ids.len() => 2;
        corrected.withdrawn_post_ids => vec![p4];
    }

    let beta_active = app_store
        .scoped(&AgentId::new("beta"), async |tx| {
            events::list_active_observations(tx).await
        })
        .await
        .unwrap();
    check! { beta_active.is_empty() => true; }

    let gamma_active = app_store
        .scoped(&AgentId::new("gamma"), async |tx| {
            events::list_active_observations(tx).await
        })
        .await
        .unwrap();
    check! {
        gamma_active.len() => 1;
        gamma_active[0].event_revision => 2;
        gamma_active[0].detail => "Met alpha at 9.";
        gamma_active[0].origin => FictionOrigin::World;
    }

    let otx = oc.transaction().await.unwrap();
    check! { events::read_published_post(&otx, p4).await.unwrap() => None; }
    otx.commit().await.unwrap();
}

#[tokio::test]
async fn server_sets_fiction_origin_separate_from_trust_grade_and_blocks_marking_real() {
    let (db, owner) = open_world("world_events_origin_immutable").await;
    let (event_id, _, obs_ids) = commit_regular_event(
        &owner,
        RegularEvent {
            occurred_at: "2026-12-01T20:00:00Z",
            participants: &["alpha"],
            cause: "owner_cited_story",
            summary: "A fictional scene built near an owner grade.",
            made_from: &[],
            trust_grade: "owner",
            views: json!({"alpha": "Fictional walk with owner trust grade."}),
        },
    )
    .await;
    let post_id: Uuid = one(
        &owner,
        "SELECT world.publish_post(NULL, $1, 1, 'alpha', 'Fictional post.', '2026-12-01T21:00:00Z')",
        &[&event_id],
    )
    .await;
    let alpha = agent(&db, "alpha").await;
    let interp_id: Uuid = one(
        &alpha,
        "SELECT interpretation_id
         FROM memory.record_world_interpretation(NULL, 'fiction', $1, 'Fictional reading.', 'owner', now())",
        &[&vec![obs_ids[0]]],
    )
    .await;

    // Trust grade is separate from fiction origin: even trust_grade = 'owner' stays origin = 'world'.
    check! {
        r2::<String, String>(&owner, "SELECT origin, trust_grade FROM world.shared_events WHERE event_id = $1", &[&event_id]).await
            => ("world".into(), "owner".into());
        r2::<String, String>(&owner, "SELECT origin, trust_grade FROM world.observations WHERE observation_id = $1", &[&obs_ids[0]]).await
            => ("world".into(), "owner".into());
        r2::<String, String>(&owner, "SELECT origin, trust_grade FROM world.posts WHERE post_id = $1", &[&post_id]).await
            => ("world".into(), "owner".into());
        r2::<String, String>(&alpha, "SELECT origin, trust_grade FROM memory.world_interpretations WHERE interpretation_id = $1", &[&interp_id]).await
            => ("world".into(), "owner".into());
    }

    // Even the table owner cannot mark any World record real or insert with a non-world origin.
    refused! { &owner, SqlState::CHECK_VIOLATION =>
        "UPDATE world.shared_events SET origin = 'real'";
        "UPDATE world.observations SET origin = 'real'";
        "UPDATE world.posts SET origin = 'real'";
        "UPDATE memory.world_interpretations SET origin = 'real'";
        "INSERT INTO world.shared_events (occurred_at, participants, cause, summary, origin) VALUES (now(), ARRAY['alpha'], 'c', 's', 'real')";
        "INSERT INTO memory.world_interpretations (agent_id, subject_key, event_ids, observation_ids, source_keys, independent_source_count, text, origin) VALUES ('alpha', 's', ARRAY[gen_random_uuid()], ARRAY[gen_random_uuid()], ARRAY['k'], 1, 't', 'real')";
    }
}

async fn wait_until_lock_waiting(observer: &Client, backend_pid: i32) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let waiting: bool = one(
            observer,
            "SELECT coalesce((SELECT wait_event_type = 'Lock' FROM pg_stat_activity WHERE pid = $1), false)",
            &[&backend_pid],
        )
        .await;
        if waiting {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "backend {backend_pid} never waited on a lock"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn concurrent_interpretation_write_serializes_with_event_withdrawal_and_correction() {
    let (db, owner) = open_world("world_events_concurrent_withdraw").await;

    // Interleaving 1: alpha records an interpretation and holds its transaction open;
    // owner starts withdrawal, waits on alpha's source lock, then alpha commits and owner
    // must withdraw the newly committed interpretation instead of leaving it active.
    let (e1, _, obs1) = commit_regular_event(
        &owner,
        RegularEvent {
            occurred_at: "2026-12-01T09:00:00Z",
            participants: &["alpha"],
            cause: "rain",
            summary: "Walk in the rain.",
            made_from: &[],
            trust_grade: "external",
            views: json!({"alpha": "Got caught in the rain."}),
        },
    )
    .await;

    let mut alpha = agent(&db, "alpha").await;
    let mut withdrawer = connect(&db.owner_dsn()).await;
    let withdrawer_pid: i32 = one(&withdrawer, "SELECT pg_backend_pid()", &[]).await;

    let alpha_tx = alpha.transaction().await.unwrap();
    let interp_id: Uuid = alpha_tx
        .query_one(
            "SELECT interpretation_id
             FROM memory.record_world_interpretation(NULL, 'rain', $1, 'Will dry off soon.', 'external', now())",
            &[&vec![obs1[0]]],
        )
        .await
        .unwrap()
        .get(0);

    let withdraw_task = tokio::spawn(async move {
        let tx = withdrawer.transaction().await.unwrap();
        let row = tx
            .query_one(
                "SELECT withdrawn_event_ids FROM world.withdraw_event($1, 1, '2026-12-01T10:00:00Z')",
                &[&e1],
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        row.get::<_, Vec<Uuid>>(0)
    });

    wait_until_lock_waiting(&owner, withdrawer_pid).await;
    alpha_tx.commit().await.unwrap();
    let withdrawn_events = withdraw_task.await.unwrap();
    check! {
        withdrawn_events => vec![e1];
        r2::<String, String>(
            &alpha,
            "SELECT state, text FROM memory.world_interpretations WHERE interpretation_id = $1",
            &[&interp_id],
        ).await => ("withdrawn".into(), "".into());
    }

    // Interleaving 2: owner corrects E2 without committing; alpha tries to record an
    // interpretation from the rev 1 observation and waits on owner's event lock; once owner
    // commits rev 2, alpha's insert must fail rather than creating an active stale row.
    let (e2, _, obs2) = commit_regular_event(
        &owner,
        RegularEvent {
            occurred_at: "2026-12-02T09:00:00Z",
            participants: &["alpha"],
            cause: "typo",
            summary: "Original summary.",
            made_from: &[],
            trust_grade: "external",
            views: json!({"alpha": "Original view."}),
        },
    )
    .await;

    let mut corrector = connect(&db.owner_dsn()).await;
    let mut alpha2 = agent(&db, "alpha").await;
    let alpha2_pid: i32 = one(&alpha2, "SELECT pg_backend_pid()", &[]).await;

    let correct_tx = corrector.transaction().await.unwrap();
    correct_tx
        .query_one(
            "SELECT new_revision FROM world.correct_event(
                $1, 1, '2026-12-02T09:00:00Z', ARRAY['alpha'], 'fixed',
                'Corrected summary.', NULL, '{}', 'external', '{\"alpha\":\"Corrected view.\"}',
                '2026-12-02T09:30:00Z'
            )",
            &[&e2],
        )
        .await
        .unwrap();

    let insert_task = tokio::spawn(async move {
        let tx = alpha2.transaction().await.unwrap();
        let res = tx
            .query_one(
                "SELECT interpretation_id
                 FROM memory.record_world_interpretation(NULL, 'typo', $1, 'Stale read.', 'external', now())",
                &[&vec![obs2[0]]],
            )
            .await;
        if res.is_ok() {
            tx.commit().await.unwrap();
        }
        res
    });

    wait_until_lock_waiting(&owner, alpha2_pid).await;
    correct_tx.commit().await.unwrap();
    check! {
        err_code(insert_task.await.unwrap()) => SqlState::CHECK_VIOLATION;
        count_of(
            &alpha,
            "SELECT count(*) FROM memory.world_interpretations WHERE state = 'active'",
            &[],
        ).await => 0;
    }

    // Interleaving 3: alpha recomputes a stale mixed interpretation while owner withdraws its
    // surviving event; owner waits on alpha's source lock, then withdraws the recomputed row.
    let (e3, _, obs3) = commit_regular_event(
        &owner,
        RegularEvent {
            occurred_at: "2026-12-03T09:00:00Z",
            participants: &["alpha"],
            cause: "first",
            summary: "First event.",
            made_from: &[],
            trust_grade: "external",
            views: json!({"alpha": "First view."}),
        },
    )
    .await;
    let (e4, _, obs4) = commit_regular_event(
        &owner,
        RegularEvent {
            occurred_at: "2026-12-03T10:00:00Z",
            participants: &["alpha"],
            cause: "second",
            summary: "Second event.",
            made_from: &[],
            trust_grade: "external",
            views: json!({"alpha": "Second view."}),
        },
    )
    .await;
    let mixed_id: Uuid = one(
        &alpha,
        "SELECT interpretation_id
         FROM memory.record_world_interpretation(NULL, 'mixed', $1, 'Both events.', 'external', now())",
        &[&vec![obs3[0], obs4[0]]],
    )
    .await;
    owner
        .query_one(
            "SELECT * FROM world.withdraw_event($1, 1, '2026-12-03T11:00:00Z')",
            &[&e3],
        )
        .await
        .unwrap();
    let stale_rev: i32 = one(
        &alpha,
        "SELECT revision FROM memory.world_interpretations WHERE interpretation_id = $1",
        &[&mixed_id],
    )
    .await;

    let mut withdrawer2 = connect(&db.owner_dsn()).await;
    let withdrawer2_pid: i32 = one(&withdrawer2, "SELECT pg_backend_pid()", &[]).await;
    let alpha_recompute_tx = alpha.transaction().await.unwrap();
    let recomputed: bool = alpha_recompute_tx
        .query_one(
            "SELECT memory.recompute_world_interpretation($1, $2, 'Only second remains.', now())",
            &[&mixed_id, &stale_rev],
        )
        .await
        .unwrap()
        .get(0);
    assert!(recomputed);

    let withdraw2_task = tokio::spawn(async move {
        let tx = withdrawer2.transaction().await.unwrap();
        let row = tx
            .query_one(
                "SELECT withdrawn_event_ids FROM world.withdraw_event($1, 1, '2026-12-03T12:00:00Z')",
                &[&e4],
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        row.get::<_, Vec<Uuid>>(0)
    });

    wait_until_lock_waiting(&owner, withdrawer2_pid).await;
    alpha_recompute_tx.commit().await.unwrap();
    let withdrawn_e4 = withdraw2_task.await.unwrap();
    check! {
        withdrawn_e4 => vec![e4];
        r2::<String, String>(
            &alpha,
            "SELECT state, text FROM memory.world_interpretations WHERE interpretation_id = $1",
            &[&mixed_id],
        ).await => ("withdrawn".into(), "".into());
    }
}

#[tokio::test]
async fn concurrent_derived_commit_serializes_with_parent_withdrawal_and_correction() {
    let (db, owner) = open_world("world_events_concurrent_derived").await;
    let alpha = agent(&db, "alpha").await;

    // Interleaving 1: tx1 commits a child derived from E1 without committing yet; tx2 calls
    // world.withdraw_event(E1), waits on the graph lock, then after tx1 commits must discover
    // and withdraw the child event and its observation too.
    let (e1, _, _) = commit_regular_event(
        &owner,
        RegularEvent {
            occurred_at: "2026-12-04T09:00:00Z",
            participants: &["alpha"],
            cause: "origin",
            summary: "Original note.",
            made_from: &[],
            trust_grade: "external",
            views: json!({"alpha": "Original view."}),
        },
    )
    .await;

    let mut deriver = connect(&db.owner_dsn()).await;
    let mut withdrawer = connect(&db.owner_dsn()).await;
    let withdrawer_pid: i32 = one(&withdrawer, "SELECT pg_backend_pid()", &[]).await;

    let derive_tx = deriver.transaction().await.unwrap();
    let e1_ref = events::event_source_ref(e1, 1);
    let child1_row = derive_tx
        .query_one(
            "SELECT event_id, observation_ids
             FROM world.commit_event(NULL, 'event', '2026-12-04T09:10:00Z', ARRAY['alpha'], 'retell', $1, 'Child note.', NULL, $2, 'external', '{\"alpha\":\"Child view.\"}')",
            &[&e1, &vec![e1_ref.as_str()]],
        )
        .await
        .unwrap();
    let child1: Uuid = child1_row.get(0);
    let child1_obs: Vec<Uuid> = child1_row.get(1);

    let withdraw_task = tokio::spawn(async move {
        let tx = withdrawer.transaction().await.unwrap();
        let row = tx
            .query_one(
                "SELECT withdrawn_event_ids, withdrawn_observation_ids
                 FROM world.withdraw_event($1, 1, '2026-12-04T10:00:00Z')",
                &[&e1],
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        (row.get::<_, Vec<Uuid>>(0), row.get::<_, Vec<Uuid>>(1))
    });

    wait_until_lock_waiting(&owner, withdrawer_pid).await;
    derive_tx.commit().await.unwrap();
    let (withdrawn_events, withdrawn_obs) = withdraw_task.await.unwrap();
    assert!(withdrawn_events.contains(&e1));
    assert!(withdrawn_events.contains(&child1));
    assert!(withdrawn_obs.contains(&child1_obs[0]));
    check! {
        one::<String>(&owner, "SELECT state FROM world.shared_events WHERE event_id = $1", &[&child1]).await
            => "withdrawn";
        count_of(&alpha, "SELECT count(*) FROM world.observations WHERE state = 'active'", &[]).await
            => 0;
    }

    // Interleaving 2: tx1 commits a child derived from E2 without committing yet; tx2 calls
    // world.correct_event(E2), waits on the graph lock, then after tx1 commits must discover
    // and withdraw the child event rather than leaving it active against rev 1.
    let (e2, _, _) = commit_regular_event(
        &owner,
        RegularEvent {
            occurred_at: "2026-12-05T09:00:00Z",
            participants: &["alpha"],
            cause: "origin",
            summary: "Draft note.",
            made_from: &[],
            trust_grade: "external",
            views: json!({"alpha": "Draft view."}),
        },
    )
    .await;

    let mut deriver2 = connect(&db.owner_dsn()).await;
    let mut corrector = connect(&db.owner_dsn()).await;
    let corrector_pid: i32 = one(&corrector, "SELECT pg_backend_pid()", &[]).await;

    let derive2_tx = deriver2.transaction().await.unwrap();
    let e2_ref = events::event_source_ref(e2, 1);
    let child2: Uuid = derive2_tx
        .query_one(
            "SELECT event_id
             FROM world.commit_event(NULL, 'event', '2026-12-05T09:10:00Z', ARRAY['alpha'], 'retell', $1, 'Derived draft.', NULL, $2, 'external', '{\"alpha\":\"Derived view.\"}')",
            &[&e2, &vec![e2_ref.as_str()]],
        )
        .await
        .unwrap()
        .get(0);

    let correct_task = tokio::spawn(async move {
        let tx = corrector.transaction().await.unwrap();
        let row = tx
            .query_one(
                "SELECT new_revision, withdrawn_event_ids
                 FROM world.correct_event(
                     $1, 1, '2026-12-05T09:00:00Z', ARRAY['alpha'], 'fixed',
                     'Corrected note.', NULL, '{}', 'external', '{\"alpha\":\"Corrected view.\"}',
                     '2026-12-05T10:00:00Z'
                 )",
                &[&e2],
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        (row.get::<_, i32>(0), row.get::<_, Vec<Uuid>>(1))
    });

    wait_until_lock_waiting(&owner, corrector_pid).await;
    derive2_tx.commit().await.unwrap();
    let (new_rev, withdrawn_children) = correct_task.await.unwrap();
    check! {
        new_rev => 2;
        withdrawn_children => vec![child2];
        one::<String>(&owner, "SELECT state FROM world.shared_events WHERE event_id = $1", &[&child2]).await
            => "withdrawn";
    }
}

#[tokio::test]
async fn derived_events_require_current_parent_revision_and_deduplicate_diamond_provenance() {
    let (_db, owner) = open_world("world_events_source_rev_and_diamond").await;

    let (parent, _, _) = commit_regular_event(
        &owner,
        RegularEvent {
            occurred_at: "2026-12-06T09:00:00Z",
            participants: &["alpha"],
            cause: "root",
            summary: "Original revision.",
            made_from: &[],
            trust_grade: "external",
            views: json!({"alpha": "Original view."}),
        },
    )
    .await;

    // Bare unversioned world:event:<id> references are refused.
    let unversioned = format!("world:event:{parent}");
    let bad_unversioned = owner
        .execute(
            "SELECT world.commit_event(NULL, 'event', '2026-12-06T09:05:00Z', ARRAY['alpha'], 'retell', $1, 'Child', NULL, $2, 'external', '{\"alpha\":\"Child view.\"}')",
            &[&parent, &vec![unversioned.as_str()]],
        )
        .await;
    check! { err_code(bad_unversioned) => SqlState::CHECK_VIOLATION; }

    // Advance parent to revision 2; submitting a derivation referencing revision 1 must fail.
    owner
        .query_one(
            "SELECT new_revision FROM world.correct_event(
                $1, 1, '2026-12-06T09:00:00Z', ARRAY['alpha'], 'fixed',
                'Revised summary.', NULL, '{}', 'external', '{\"alpha\":\"Revised view.\"}',
                '2026-12-06T09:10:00Z'
            )",
            &[&parent],
        )
        .await
        .unwrap();

    let stale_ref = events::event_source_ref(parent, 1);
    let current_ref = events::event_source_ref(parent, 2);
    let stale_commit = owner
        .execute(
            "SELECT world.commit_event(NULL, 'event', '2026-12-06T09:15:00Z', ARRAY['alpha'], 'late', $1, 'Stale child', NULL, $2, 'external', '{\"alpha\":\"Stale view.\"}')",
            &[&parent, &vec![stale_ref.as_str()]],
        )
        .await;
    check! { err_code(stale_commit) => SqlState::CHECK_VIOLATION; }

    let (other, _, _) = commit_regular_event(
        &owner,
        RegularEvent {
            occurred_at: "2026-12-06T09:16:00Z",
            participants: &["alpha"],
            cause: "other",
            summary: "Other event.",
            made_from: &[],
            trust_grade: "external",
            views: json!({"alpha": "Other view."}),
        },
    )
    .await;
    let stale_correct = owner
        .execute(
            "SELECT world.correct_event(
                $1, 1, '2026-12-06T09:16:00Z', ARRAY['alpha'], 'other',
                'Retarget stale.', NULL, $2, 'external', '{\"alpha\":\"Retarget stale.\"}',
                '2026-12-06T09:17:00Z'
            )",
            &[&other, &vec![stale_ref.as_str()]],
        )
        .await;
    check! { err_code(stale_correct) => SqlState::CHECK_VIOLATION; }

    // Publishing a post generated from revision 1 after parent advanced to revision 2 must fail.
    let stale_post = owner
        .execute(
            "SELECT world.publish_post(NULL, $1, 1, 'alpha', 'Stale post body.', '2026-12-06T09:18:00Z')",
            &[&parent],
        )
        .await;
    check! { err_code(stale_post) => SqlState::T_R_SERIALIZATION_FAILURE; }
    let current_post: Uuid = one(
        &owner,
        "SELECT world.publish_post(NULL, $1, 2, 'alpha', 'Revised post body.', '2026-12-06T09:19:00Z')",
        &[&parent],
    )
    .await;
    check! {
        one::<i32>(
            &owner,
            "SELECT event_revision FROM world.posts WHERE post_id = $1",
            &[&current_post],
        )
        .await => 2;
    }

    // Current revision 2 succeeds.
    let (child, _, _) = commit_regular_event(
        &owner,
        RegularEvent {
            occurred_at: "2026-12-06T09:20:00Z",
            participants: &["alpha"],
            cause: "current_retell",
            summary: "Current child.",
            made_from: &[current_ref.as_str()],
            trust_grade: "external",
            views: json!({"alpha": "Current child view."}),
        },
    )
    .await;
    check! {
        one::<Vec<String>>(&owner, "SELECT world.root_sources(ARRAY[$1::uuid])", &[&child]).await
            => vec![format!("world:event:{parent}")];
    }

    // 20-layer diamond provenance graph (42 events, >1M distinct paths) deduplicates cleanly.
    let (root, _, _) = commit_regular_event(
        &owner,
        RegularEvent {
            occurred_at: "2026-12-07T00:00:00Z",
            participants: &["alpha"],
            cause: "diamond_root",
            summary: "Root.",
            made_from: &[],
            trust_grade: "external",
            views: json!({"alpha": "Root."}),
        },
    )
    .await;
    let mut prev_layer = vec![events::event_source_ref(root, 1)];
    for layer in 0..20 {
        let mut next_layer = Vec::with_capacity(2);
        for branch in 0..2 {
            let (ev, _, _) = commit_regular_event(
                &owner,
                RegularEvent {
                    occurred_at: "2026-12-07T00:00:00Z",
                    participants: &["alpha"],
                    cause: "diamond_mid",
                    summary: "Mid.",
                    made_from: &prev_layer.iter().map(String::as_str).collect::<Vec<_>>(),
                    trust_grade: "external",
                    views: json!({"alpha": format!("L{layer}B{branch}")}),
                },
            )
            .await;
            next_layer.push(events::event_source_ref(ev, 1));
        }
        prev_layer = next_layer;
    }
    let (sink, _, _) = commit_regular_event(
        &owner,
        RegularEvent {
            occurred_at: "2026-12-07T00:00:00Z",
            participants: &["alpha"],
            cause: "diamond_sink",
            summary: "Sink.",
            made_from: &prev_layer.iter().map(String::as_str).collect::<Vec<_>>(),
            trust_grade: "external",
            views: json!({"alpha": "Sink."}),
        },
    )
    .await;
    check! {
        one::<Vec<String>>(&owner, "SELECT world.root_sources(ARRAY[$1::uuid])", &[&sink]).await
            => vec![format!("world:event:{root}")];
        one::<Vec<Uuid>>(&owner, "SELECT world.dependent_events($1)", &[&root]).await.len() => 42;
    }
}
