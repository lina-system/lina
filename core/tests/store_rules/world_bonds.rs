//! Per-agent relationship bonds, closed event table, continuous quiet-hours decay, habituation,
//! slow affection shifts, persona display rules, state that outlives its source, RLS isolation, and
//! plain-word privacy guarantees (lina#179).

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use lina_core::application::affection;
use lina_core::application::context;
use lina_core::application::context::{BondSlot, PrivateFeeling, RequestKind, Snapshot};
use lina_core::memory::bonds;
use lina_core::memory::bonds::{
    AffectionStep, ApplyOutcome, BondError, BondEventInput, CoverWay, DisplayReveal, DisplayRule,
    DisplayRuleSource, EventKind, KINDS, MoodName, MoodPace, MoodStrength, OWNER_PERSON_ID,
};
use lina_core::store::{AgentId, Store, StoreError};
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::*;

fn ts(rfc3339: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(rfc3339).unwrap().to_utc()
}

fn day(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).unwrap()
}

fn pg_err<T: std::fmt::Debug>(res: Result<T, BondError>) -> tokio_postgres::Error {
    match res.unwrap_err() {
        BondError::Store(StoreError::Postgres(p)) => p,
        other => panic!("expected postgres error, got {other:?}"),
    }
}

async fn seed_agent(owner: &Client, agent_id: &str, persona: &str) {
    owner
        .execute(
            "INSERT INTO world.agents (agent_id, display_name, specialty, persona, model, reasoning_effort, timezone, context_window)
             VALUES ($1, $2, 'General', $3, 'test-model', 'medium', 'UTC', 4000)
             ON CONFLICT (agent_id) DO UPDATE SET persona = EXCLUDED.persona",
            &[&agent_id, &format!("Agent {agent_id}"), &persona],
        )
        .await
        .unwrap();
}

async fn insert_msg(
    owner: &Client,
    agent_id: &str,
    conv: Uuid,
    turn: Uuid,
    uid: &str,
    content: &str,
) -> (i64, String) {
    owner
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, prompt_rules)
             VALUES ($1, $2, 'app', 'sys', '[]'::jsonb)
             ON CONFLICT (conversation_id) DO NOTHING",
            &[&conv, &agent_id],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, $2, $3, 'queued', 'test-model', 'medium')
             ON CONFLICT (turn_id) DO NOTHING",
            &[&turn, &agent_id, &conv],
        )
        .await
        .unwrap();
    let row = owner
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                 role, speaker, scope, content, content_sha256, ts, native)
             VALUES ($1, 'agent', $2, $3, $3, $4, 'user', 'owner', 'agent', $5,
                 encode(sha256(convert_to($5, 'UTF8')), 'hex'), now(), '{}'::jsonb)
             RETURNING message_id, message_id::text || ':' || xmin::text",
            &[&uid, &agent_id, &conv.to_string(), &turn, &content],
        )
        .await
        .unwrap();
    (row.get(0), row.get(1))
}

#[tokio::test]
async fn schema_matches_code_table_has_no_scores_and_enforces_rls_and_dml_gates() {
    let (db, owner) = open_world("world_bonds_schema").await;
    seed_agent(&owner, "alpha", "Alpha stays concise.").await;
    seed_agent(&owner, "beta", "Beta speaks warmly.").await;

    // 1. memory.bond_kinds matches Rust KINDS 1:1 and excludes inadmissible kinds.
    let rows = owner
        .query(
            "SELECT kind, definition, source_origin, direction, initial_mood, initial_strength,
                    habituation_window_days, is_easing, counts_for_affection,
                    sets_acknowledged
             FROM memory.bond_kinds
             ORDER BY kind",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), KINDS.len());
    for row in rows {
        let name: String = row.get(0);
        let spec = KINDS.iter().find(|s| s.name == name).unwrap();
        assert_eq!(row.get::<_, String>(1), spec.definition);
        assert_eq!(row.get::<_, String>(2), spec.source_origin.as_str());
        assert_eq!(row.get::<_, String>(3), spec.direction.as_str());
        assert_eq!(
            row.get::<_, Option<String>>(4).as_deref(),
            spec.initial_mood.map(|m| m.as_str())
        );
        assert_eq!(
            row.get::<_, Option<String>>(5).as_deref(),
            spec.initial_strength.map(|s| s.as_str())
        );
        assert_eq!(row.get::<_, i32>(6), spec.habituation_window_days);
        assert_eq!(row.get::<_, bool>(7), spec.is_easing);
        assert_eq!(row.get::<_, bool>(8), spec.counts_for_affection);
        assert_eq!(row.get::<_, bool>(9), spec.sets_acknowledged);
    }
    let inadmissible: i64 = one(
        &owner,
        "SELECT count(*) FROM memory.bond_kinds WHERE kind IN ('other_agent_post', 'outside_life', 'other_agent')",
        &[],
    )
    .await;
    assert_eq!(inadmissible, 0);

    // 2. Zero numeric score columns on memory.bonds or memory.bond_events.
    let numeric_cols = q2::<String, String>(
        &owner,
        "SELECT table_name, column_name
         FROM information_schema.columns
         WHERE table_schema = 'memory'
           AND table_name IN ('bonds', 'bond_events')
           AND data_type IN ('real', 'double precision', 'numeric', 'smallint')
         ORDER BY 1, 2",
        &[],
    )
    .await;
    assert!(
        numeric_cols.is_empty(),
        "found numeric columns: {numeric_cols:?}"
    );

    // Whole numbers are references and the row's revision, nothing else.
    let whole_numbers = q2::<String, String>(
        &owner,
        "SELECT table_name, column_name
         FROM information_schema.columns
         WHERE table_schema = 'memory'
           AND table_name IN ('bonds', 'bond_events')
           AND data_type IN ('integer', 'bigint')
         ORDER BY 1, 2",
        &[],
    )
    .await;
    assert_eq!(
        whole_numbers,
        [
            ("bond_events", "message_id"),
            ("bond_events", "taste_id"),
            ("bonds", "mood_message_id"),
            ("bonds", "revision"),
        ]
        .map(|(table, column)| (table.to_owned(), column.to_owned()))
    );

    // 3. Direct lina_app DML on memory.bonds, memory.bond_events, and memory.bond_kinds is refused.
    let alpha = agent(&db, "alpha").await;
    refused!(
        &alpha,
        SqlState::INSUFFICIENT_PRIVILEGE =>
            "INSERT INTO memory.bonds (agent_id, person_id) VALUES ('alpha', 'owner');";
            "UPDATE memory.bonds SET affection_step = 'close';";
            "DELETE FROM memory.bonds;";
            "INSERT INTO memory.bond_events (agent_id, person_id, kind, direction, source_origin, episode_key, observed_on, occurred_at) VALUES ('alpha', 'owner', 'thanks', 'up', 'deriver_reading', 'e1', '2026-12-20', now());";
            "DELETE FROM memory.bond_events;";
            "INSERT INTO memory.bond_kinds (kind, definition, source_origin, direction, habituation_window_days, is_easing, counts_for_affection, sets_acknowledged) VALUES ('other_agent_post', 'bad', 'deriver_reading', 'none', 1, false, false, false);";
    );

    // 4. Per-agent RLS isolates alpha's bond and event rows from beta.
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha_id = AgentId::new("alpha");
    let beta_id = AgentId::new("beta");
    let at = ts("2026-12-20T10:00:00Z");
    store
        .scoped(&alpha_id, async |tx| {
            let mut ev = BondEventInput::deriver_reading(
                EventKind::RoughWords,
                "ep-rls-1",
                day(2026, 12, 20),
                at,
            );
            ev.about_phrase = Some("alpha private quarrel".to_owned());
            ev.expected_phrase = Some("calm tone".to_owned());
            affection::apply(tx, &ev).await.unwrap();
            Ok(())
        })
        .await
        .unwrap();

    let beta_state = store
        .scoped(&beta_id, async |tx| {
            affection::read(tx, &beta_id, OWNER_PERSON_ID, at).await
        })
        .await
        .unwrap();
    assert_eq!(beta_state.affection, AffectionStep::Steady);
    assert!(beta_state.mood.is_none());
    assert!(!beta_state.has_shared_history);

    let beta_client = agent(&db, "beta").await;
    assert_eq!(
        count_of(&beta_client, "SELECT count(*) FROM memory.bonds", &[]).await,
        0
    );
    assert_eq!(
        count_of(&beta_client, "SELECT count(*) FROM memory.bond_events", &[]).await,
        0
    );
}

#[tokio::test]
async fn gates_reject_deriver_record_facts_agent_caused_indirect_and_inadmissible_kinds() {
    let (db, owner) = open_world("world_bonds_gates").await;
    seed_agent(&owner, "alpha", "Alpha speaks clearly.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha_id = AgentId::new("alpha");
    let at = ts("2026-12-20T10:00:00Z");
    let at_sys = std::time::SystemTime::from(at);

    let alpha_client = agent(&db, "alpha").await;

    // All 8 record facts refused if submitted as deriver_reading (both Rust and SQL gates).
    for kind in [
        EventKind::AdvicePassedOver,
        EventKind::PromisePutOff,
        EventKind::NoAnswer,
        EventKind::FirstMessageUnanswered,
        EventKind::LongAbsence,
        EventKind::AbsenceAfterFirstMessage,
        EventKind::WorkDoneTogether,
        EventKind::MisreadingCleared,
    ] {
        let err = store
            .scoped(&alpha_id, async |tx| {
                let ev = BondEventInput::deriver_reading(
                    kind,
                    format!("ep-{}", kind.as_str()),
                    day(2026, 12, 20),
                    at,
                );
                Ok(affection::apply(tx, &ev).await)
            })
            .await
            .unwrap();
        assert!(matches!(err, Err(BondError::OriginMismatch { .. })));

        let sql_err = alpha_client
            .query_one(
                "SELECT * FROM memory.bond_apply_event('owner', $1, 'deriver_reading', 'sql-ep', '2026-12-20'::date, $2::timestamptz, NULL, NULL, NULL, NULL, NULL, NULL, NULL, false, false, NULL)",
                &[&kind.as_str(), &at_sys],
            )
            .await;
        assert_eq!(err_code(sql_err), SqlState::CHECK_VIOLATION);
    }

    // Inadmissible kinds refused by SQL gate.
    for bad in ["other_agent_post", "outside_life", "other_agent"] {
        let sql_err = alpha_client
            .query_one(
                "SELECT * FROM memory.bond_apply_event('owner', $1, 'deriver_reading', 'sql-bad', '2026-12-20'::date, $2::timestamptz, NULL, NULL, NULL, NULL, NULL, NULL, NULL, false, false, NULL)",
                &[&bad, &at_sys],
            )
            .await;
        assert_eq!(err_code(sql_err), SqlState::CHECK_VIOLATION);
    }

    // Agent-caused and indirect peer-relayed accounts refused (both Rust and SQL).
    let (ac_res, ind_res) = store
        .scoped(&alpha_id, async |tx| {
            let mut ac =
                BondEventInput::deriver_reading(EventKind::Thanks, "ac", day(2026, 12, 20), at);
            ac.agent_caused = true;
            let mut ind = BondEventInput::deriver_reading(
                EventKind::RoughWords,
                "ind",
                day(2026, 12, 20),
                at,
            );
            ind.indirect = true;
            Ok((
                affection::apply(tx, &ac).await,
                affection::apply(tx, &ind).await,
            ))
        })
        .await
        .unwrap();
    assert!(matches!(ac_res, Err(BondError::AgentCaused)));
    assert!(matches!(ind_res, Err(BondError::IndirectSource)));

    let sql_ac = alpha_client
        .query_one(
            "SELECT * FROM memory.bond_apply_event('owner', 'thanks', 'deriver_reading', 'sql-ac', '2026-12-20'::date, $1::timestamptz, NULL, NULL, NULL, NULL, NULL, NULL, NULL, true, false, NULL)",
            &[&at_sys],
        )
        .await;
    assert_eq!(err_code(sql_ac), SqlState::CHECK_VIOLATION);
    let sql_ind = alpha_client
        .query_one(
            "SELECT * FROM memory.bond_apply_event('owner', 'rough_words', 'deriver_reading', 'sql-ind', '2026-12-20'::date, $1::timestamptz, NULL, NULL, NULL, NULL, NULL, NULL, NULL, false, true, NULL)",
            &[&at_sys],
        )
        .await;
    assert_eq!(err_code(sql_ind), SqlState::CHECK_VIOLATION);

    assert_eq!(
        count_of(
            &alpha_client,
            "SELECT count(*) FROM memory.bond_events",
            &[]
        )
        .await,
        0
    );
}

#[tokio::test]
async fn transitions_enforce_dedupe_warm_cross_easing_decay_habituation_and_slow_affection() {
    let (db, owner) = open_world("world_bonds_transitions").await;
    seed_agent(&owner, "alpha", "Alpha speaks calmly.").await;
    owner
        .execute(
            "UPDATE world.agents SET mood_pace = 'quick' WHERE agent_id = 'alpha'",
            &[],
        )
        .await
        .unwrap();
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");

    // 1. Strong mood + duplicate episode key + warm mood never covers cross + bare apology/topic stop/no_answer.
    let t0 = ts("2026-12-01T23:00:00Z");
    store
        .scoped(&alpha, async |tx| {
            let mut rough = BondEventInput::deriver_reading(
                EventKind::RoughWords,
                "ep-rough-1",
                day(2026, 12, 1),
                t0,
            );
            rough.about_phrase = Some("harsh remark during review".to_owned());
            rough.expected_phrase = Some("direct feedback without insult".to_owned());
            let r1 = affection::apply(tx, &rough).await.unwrap();
            assert_eq!(r1.outcome, ApplyOutcome::Applied);
            assert_eq!(r1.mood_name, Some(MoodName::Hurt));
            assert_eq!(r1.mood_strength, Some(MoodStrength::Strong));

            let dup = affection::apply(tx, &rough).await.unwrap();
            assert_eq!(dup.outcome, ApplyOutcome::Duplicate);
            assert_eq!(dup.mood_strength, Some(MoodStrength::Strong));

            // Warm mood (glad / flustered) never replaces held cross mood.
            let praise = BondEventInput::deriver_reading(
                EventKind::Praise,
                "ep-praise-1",
                day(2026, 12, 1),
                t0 + TimeDelta::minutes(5),
            );
            let r_warm = affection::apply(tx, &praise).await.unwrap();
            assert_eq!(r_warm.mood_name, Some(MoodName::Hurt));
            assert_eq!(r_warm.mood_strength, Some(MoodStrength::Strong));

            let tease = BondEventInput::deriver_reading(
                EventKind::Teasing,
                "ep-tease-1",
                day(2026, 12, 1),
                t0 + TimeDelta::minutes(6),
            );
            let r_tease = affection::apply(tx, &tease).await.unwrap();
            assert_eq!(r_tease.mood_name, Some(MoodName::Hurt));

            // Bare apology, topic stop, and open-design no_answer do not shift mood or affection.
            let bare = BondEventInput::deriver_reading(
                EventKind::BareApology,
                "ep-bare-1",
                day(2026, 12, 1),
                t0 + TimeDelta::minutes(10),
            );
            let stop = BondEventInput::deriver_reading(
                EventKind::TopicStop,
                "ep-stop-1",
                day(2026, 12, 1),
                t0 + TimeDelta::minutes(11),
            );
            let no_ans = BondEventInput::record_fact(
                EventKind::NoAnswer,
                "ep-noans-1",
                day(2026, 12, 1),
                t0 + TimeDelta::minutes(12),
            );
            for ev in [bare, stop, no_ans] {
                let res = affection::apply(tx, &ev).await.unwrap();
                assert_eq!(res.mood_name, Some(MoodName::Hurt));
                assert_eq!(res.mood_strength, Some(MoodStrength::Strong));
                assert_eq!(res.affection, AffectionStep::Steady);
                assert!(!res.mood_acknowledged);
            }

            // Two easing events in the SAME turn lower strength by at most one word.
            let same_turn = Uuid::new_v4();
            let mut ack = BondEventInput::deriver_reading(
                EventKind::Acknowledgement,
                "ep-ack-1",
                day(2026, 12, 1),
                t0 + TimeDelta::minutes(20),
            );
            ack.turn_id = Some(same_turn);
            let mut makeup = BondEventInput::deriver_reading(
                EventKind::MakingUp,
                "ep-mk-1",
                day(2026, 12, 1),
                t0 + TimeDelta::minutes(21),
            );
            makeup.turn_id = Some(same_turn);
            let ra = affection::apply(tx, &ack).await.unwrap();
            assert_eq!(ra.mood_strength, Some(MoodStrength::Moderate));
            assert!(ra.mood_acknowledged);
            let rm = affection::apply(tx, &makeup).await.unwrap();
            assert_eq!(rm.mood_strength, Some(MoodStrength::Moderate));

            // Quiet-hours decay (23:00 -> 08:00, 9h at quick=6h/step) lowers moderate -> mild.
            let morning = ts("2026-12-02T08:00:00Z");
            let state_am = affection::read(tx, &alpha, OWNER_PERSON_ID, morning)
                .await
                .unwrap();
            let mood_am = state_am.mood.unwrap();
            assert_eq!(mood_am.name, MoodName::Hurt);
            assert_eq!(mood_am.strength, MoodStrength::Mild);
            assert_eq!(mood_am.about.as_deref(), Some("harsh remark during review"));
            Ok(())
        })
        .await
        .unwrap();

    // 2. Habituation across every kind with a mood, plus same-mood new-cause replacement,
    //    plus #89 strength cap, plus slow affection rule.
    seed_agent(&owner, "gamma", "Gamma stays measured.").await;
    let gamma = AgentId::new("gamma");
    let d1 = ts("2026-12-01T10:00:00Z");
    store
        .scoped(&gamma, async |tx| {
            // Test habituation on rough_words (strong -> moderate within 5d window, strong again after 6d).
            let mut first = BondEventInput::deriver_reading(
                EventKind::RoughWords,
                "hab-1",
                day(2026, 12, 1),
                d1,
            );
            first.about_phrase = Some("first cause".to_owned());
            let r1 = affection::apply(tx, &first).await.unwrap();
            assert_eq!(r1.mood_strength, Some(MoodStrength::Strong));

            // Ease twice + decay past clearing so fresh repeat shows habituated starting strength.
            let t_repeat = d1 + TimeDelta::days(3);
            let mut second = BondEventInput::deriver_reading(
                EventKind::RoughWords,
                "hab-2",
                day(2026, 12, 4),
                t_repeat,
            );
            second.about_phrase = Some("second cause".to_owned());
            let r2 = affection::apply(tx, &second).await.unwrap();
            assert_eq!(r2.mood_strength, Some(MoodStrength::Moderate));
            assert_eq!(r2.affection, AffectionStep::Steady);
            let st2 = affection::read(tx, &gamma, OWNER_PERSON_ID, t_repeat)
                .await
                .unwrap();
            assert_eq!(st2.mood.unwrap().about.as_deref(), Some("second cause"));

            // After habituation window (6 days >= 5 days) with no repeat, starts at strong again.
            let t_recovered = t_repeat + TimeDelta::days(6);
            let mut third = BondEventInput::deriver_reading(
                EventKind::RoughWords,
                "hab-3",
                day(2026, 12, 10),
                t_recovered,
            );
            third.about_phrase = Some("third cause".to_owned());
            third.strength_cap = Some(MoodStrength::Moderate); // #89 cap applies after habituation!
            let r3 = affection::apply(tx, &third).await.unwrap();
            assert_eq!(r3.mood_strength, Some(MoodStrength::Moderate));

            let t_uncapped = t_recovered + TimeDelta::days(6);
            let mut fourth = BondEventInput::deriver_reading(
                EventKind::RoughWords,
                "hab-4",
                day(2026, 12, 16),
                t_uncapped,
            );
            fourth.about_phrase = Some("fourth cause".to_owned());
            let r4 = affection::apply(tx, &fourth).await.unwrap();
            assert_eq!(r4.mood_strength, Some(MoodStrength::Strong));
            Ok(())
        })
        .await
        .unwrap();

    // Test slow affection rule: 3 same-day up events stay Steady; 2nd day moves to Warm;
    // another 3 across 2 days within 7 days stays Warm; after 7 days moves to Close.
    seed_agent(&owner, "delta", "Delta is patient.").await;
    let delta = AgentId::new("delta");
    store
        .scoped(&delta, async |tx| {
            let b = ts("2026-12-01T09:00:00Z");
            for i in 0..3 {
                let ev = BondEventInput::deriver_reading(
                    EventKind::Thanks,
                    format!("sd-{i}"),
                    day(2026, 12, 1),
                    b + TimeDelta::minutes(i),
                );
                let r = affection::apply(tx, &ev).await.unwrap();
                assert_eq!(r.affection, AffectionStep::Steady);
            }
            let r_day2 = affection::apply(
                tx,
                &BondEventInput::deriver_reading(
                    EventKind::Praise,
                    "d2-0",
                    day(2026, 12, 2),
                    b + TimeDelta::days(1),
                ),
            )
            .await
            .unwrap();
            assert_eq!(r_day2.affection, AffectionStep::Warm);

            // Cooldown: 3 more up events across 2 days inside 7-day window stay Warm.
            for (k, off_d) in [(0, 2), (1, 2), (2, 3)] {
                let r = affection::apply(
                    tx,
                    &BondEventInput::deriver_reading(
                        EventKind::Thanks,
                        format!("cd-{k}"),
                        day(2026, 12, 2) + TimeDelta::days(off_d),
                        b + TimeDelta::days(1 + off_d) + TimeDelta::minutes(k),
                    ),
                )
                .await
                .unwrap();
                assert_eq!(r.affection, AffectionStep::Warm);
            }

            // Once 7 days have elapsed since the shift on Dec 2, the next event promotes to Close.
            let r_close = affection::apply(
                tx,
                &BondEventInput::deriver_reading(
                    EventKind::AttendingToLiking,
                    "cd-after",
                    day(2026, 12, 10),
                    b + TimeDelta::days(9),
                ),
            )
            .await
            .unwrap();
            assert_eq!(r_close.affection, AffectionStep::Close);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn display_rule_fixed_rule_override_kept_state_and_privacy_hold() {
    let (db, owner) = open_world("world_bonds_display_withdraw").await;
    let p_alpha = "Alpha stays terse. When upset, replies shrink to one dry line.";
    let p_beta = "Beta stays warm. When worried, asks twice about details.";
    seed_agent(&owner, "alpha", p_alpha).await;
    seed_agent(&owner, "beta", p_beta).await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let beta = AgentId::new("beta");

    // 1. Reworded slip sentence rejected; verbatim accepted; #89 fixed_rule beats persona and isolates beta.
    store
        .scoped(&alpha, async |tx| {
            let bad = DisplayRule {
                pace: Some(MoodPace::Slow),
                reveal: DisplayReveal::Low,
                covers: vec![CoverWay::Suppress],
                slip_sentence: Some("When upset, answers shrink to a line.".to_owned()),
                source: DisplayRuleSource::Persona,
            };
            assert!(matches!(
                affection::set_display_rule(tx, &bad).await,
                Err(BondError::InvalidSlipSentence)
            ));

            let ok = DisplayRule {
                pace: Some(MoodPace::Slow),
                reveal: DisplayReveal::Low,
                covers: vec![CoverWay::TurnBackToWork],
                slip_sentence: Some("When upset, replies shrink to one dry line.".to_owned()),
                source: DisplayRuleSource::Persona,
            };
            assert!(affection::set_display_rule(tx, &ok).await.unwrap());

            let fixed = DisplayRule {
                pace: Some(MoodPace::Quick),
                reveal: DisplayReveal::High,
                covers: vec![CoverWay::ShowIt],
                slip_sentence: None,
                source: DisplayRuleSource::FixedRule,
            };
            assert!(affection::set_display_rule(tx, &fixed).await.unwrap());
            // Later persona read must NOT overwrite fixed_rule.
            assert!(!affection::set_display_rule(tx, &ok).await.unwrap());
            Ok(())
        })
        .await
        .unwrap();

    let now_sys = std::time::SystemTime::now();
    let (alpha_state, beta_state) = (
        store
            .scoped(&alpha, async |tx| {
                affection::read(tx, &alpha, OWNER_PERSON_ID, DateTime::<Utc>::from(now_sys)).await
            })
            .await
            .unwrap(),
        store
            .scoped(&beta, async |tx| {
                affection::read(tx, &beta, OWNER_PERSON_ID, DateTime::<Utc>::from(now_sys)).await
            })
            .await
            .unwrap(),
    );
    assert_eq!(
        alpha_state.display_rule.as_ref().unwrap().reveal,
        DisplayReveal::High
    );
    assert!(beta_state.display_rule.is_none());

    // 2. Source forgetting and correction keep bond_events, the held mood and its phrases.
    let conv = Uuid::new_v4();
    let turn = Uuid::new_v4();
    let (msg_id, msg_rev) = insert_msg(
        &owner,
        "alpha",
        conv,
        turn,
        "u-bond-msg-1",
        "secret quarrel transcript text that must never be copied into world schema",
    )
    .await;
    let at = ts("2026-12-20T12:00:00Z");
    let at_sys = std::time::SystemTime::from(at);
    let forget_sys = std::time::SystemTime::from(ts("2026-12-20T13:00:00Z"));
    store
        .scoped(&alpha, async |tx| {
            let mut ev = BondEventInput::deriver_reading(
                EventKind::RoughWords,
                "msg-ep-1",
                day(2026, 12, 20),
                at,
            );
            ev.message_id = Some(msg_id);
            ev.source_revision = Some(msg_rev.clone());
            ev.about_phrase = Some("sharp dismissal".to_owned());
            ev.expected_phrase = Some("plain courtesy".to_owned());
            affection::apply(tx, &ev).await.unwrap();
            Ok(())
        })
        .await
        .unwrap();

    // Shared-history flag flips true once an admissible event is recorded (API privacy test lives
    // on the real HTTP route in engine_api.rs).
    let has_history = store
        .scoped(&alpha, async |tx| {
            bonds::has_shared_history(tx, &alpha, OWNER_PERSON_ID).await
        })
        .await
        .unwrap();
    assert!(has_history);

    // Forgetting the source message keeps the event, the mood and both phrases, which quote nothing.
    let hour_later = ts("2026-12-20T13:00:00Z");
    let before_forget = store
        .scoped(&alpha, async |tx| {
            affection::read(tx, &alpha, OWNER_PERSON_ID, hour_later).await
        })
        .await
        .unwrap();
    assert_eq!(before_forget.mood.as_ref().unwrap().name, MoodName::Hurt);
    owner
        .execute(
            "UPDATE talk.messages SET forgotten_at = $2 WHERE message_id = $1",
            &[&msg_id, &forget_sys],
        )
        .await
        .unwrap();
    let after_forget = store
        .scoped(&alpha, async |tx| {
            affection::read(tx, &alpha, OWNER_PERSON_ID, hour_later).await
        })
        .await
        .unwrap();
    assert_eq!(after_forget, before_forget);
    assert!(after_forget.has_shared_history);

    // A correction takes nothing back either.
    let (msg2, rev2) = insert_msg(&owner, "alpha", conv, turn, "u-bond-msg-2", "original").await;
    store
        .scoped(&alpha, async |tx| {
            let mut ev = BondEventInput::deriver_reading(
                EventKind::RoughWords,
                "msg-ep-2",
                day(2026, 12, 20),
                at + TimeDelta::minutes(1),
            );
            ev.message_id = Some(msg2);
            ev.source_revision = Some(rev2.clone());
            ev.about_phrase = Some("asked again".to_owned());
            affection::apply(tx, &ev).await.unwrap();
            Ok(())
        })
        .await
        .unwrap();
    let read_soon = async || {
        store
            .scoped(&alpha, async |tx| {
                affection::read(tx, &alpha, OWNER_PERSON_ID, at + TimeDelta::minutes(2)).await
            })
            .await
            .unwrap()
    };
    let before_correct = read_soon().await;
    assert_eq!(
        before_correct.mood.as_ref().unwrap().about.as_deref(),
        Some("asked again")
    );
    owner
        .execute(
            "UPDATE talk.messages SET content = 'corrected' WHERE message_id = $1",
            &[&msg2],
        )
        .await
        .unwrap();
    assert_eq!(read_soon().await, before_correct);

    // A fresh derivation citing the corrected message revision under the same episode_key does not count
    // a second time and does not overwrite what the agent understood first.
    let corrected_rev: String = owner
        .query_one(
            "SELECT message_id::text || ':' || xmin::text FROM talk.messages WHERE message_id = $1",
            &[&msg2],
        )
        .await
        .unwrap()
        .get(0);
    store
        .scoped(&alpha, async |tx| {
            let mut ev = BondEventInput::deriver_reading(
                EventKind::RoughWords,
                "msg-ep-2",
                day(2026, 12, 20),
                at + TimeDelta::minutes(2),
            );
            ev.message_id = Some(msg2);
            ev.source_revision = Some(corrected_rev.clone());
            ev.about_phrase = Some("corrected cause".to_owned());
            let r_new = affection::apply(tx, &ev).await.unwrap();
            assert_eq!(r_new.outcome, ApplyOutcome::Duplicate);
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(read_soon().await, before_correct);
    let (withdrawn_n, active_n) = r2::<i64, i64>(
        &owner,
        "SELECT count(*) FILTER (WHERE state = 'withdrawn'),
                count(*) FILTER (WHERE state = 'active')
         FROM memory.bond_events
         WHERE agent_id = 'alpha' AND person_id = 'owner' AND episode_key = 'msg-ep-2'",
        &[],
    )
    .await;
    assert_eq!((withdrawn_n, active_n), (0, 1));

    // Late/stale derivation citing the old revision or the forgotten message is rejected.
    let stale_err = store
        .scoped(&alpha, async |tx| {
            let mut ev = BondEventInput::deriver_reading(
                EventKind::RoughWords,
                "stale-rev-ep",
                day(2026, 12, 20),
                at,
            );
            ev.message_id = Some(msg2);
            ev.source_revision = Some("0:0".to_owned());
            Ok(affection::apply(tx, &ev).await)
        })
        .await
        .unwrap();
    assert_eq!(pg_err(stale_err).code(), Some(&SqlState::CHECK_VIOLATION));
    let forgotten_err = store
        .scoped(&alpha, async |tx| {
            let mut ev = BondEventInput::deriver_reading(
                EventKind::RoughWords,
                "forgotten-ep",
                day(2026, 12, 20),
                at,
            );
            ev.message_id = Some(msg_id);
            ev.source_revision = Some(msg_rev.clone());
            Ok(affection::apply(tx, &ev).await)
        })
        .await
        .unwrap();
    assert_eq!(
        pg_err(forgotten_err).code(),
        Some(&SqlState::CHECK_VIOLATION)
    );

    // Cross-agent message source and missing source_revision are rejected.
    let cross_agent_err = store
        .scoped(&beta, async |tx| {
            let mut ev = BondEventInput::deriver_reading(
                EventKind::Thanks,
                "cross-agent-ep",
                day(2026, 12, 20),
                at,
            );
            ev.message_id = Some(msg2);
            ev.source_revision = Some(rev2.clone());
            Ok(affection::apply(tx, &ev).await)
        })
        .await
        .unwrap();
    assert_eq!(
        pg_err(cross_agent_err).code(),
        Some(&SqlState::CHECK_VIOLATION)
    );
    let missing_rev_err = store
        .scoped(&alpha, async |tx| {
            let mut ev = BondEventInput::deriver_reading(
                EventKind::Thanks,
                "missing-rev-ep",
                day(2026, 12, 20),
                at,
            );
            ev.message_id = Some(msg2);
            Ok(affection::apply(tx, &ev).await)
        })
        .await
        .unwrap();
    assert!(matches!(
        missing_rev_err,
        Err(BondError::MissingSourceRevision)
    ));

    // Easing with neither turn_id nor message_id is rejected; three easing events on the same
    // message_id with turn_id = None lower strength by at most one word.
    let (ease_msg_id, ease_msg_rev) = insert_msg(
        &owner,
        "alpha",
        conv,
        turn,
        "u-bond-ease-msg",
        "sorry about the snap",
    )
    .await;
    let ease_missing_err = store
        .scoped(&alpha, async |tx| {
            let ev = BondEventInput::deriver_reading(
                EventKind::Acknowledgement,
                "ease-no-key",
                day(2026, 12, 20),
                at,
            );
            Ok(affection::apply(tx, &ev).await)
        })
        .await
        .unwrap();
    assert!(matches!(ease_missing_err, Err(BondError::MissingEaseKey)));
    store
        .scoped(&alpha, async |tx| {
            let mut rough = BondEventInput::deriver_reading(
                EventKind::RoughWords,
                "ease-setup",
                day(2026, 12, 20),
                at + TimeDelta::minutes(5),
            );
            rough.about_phrase = Some("snap during review".to_owned());
            affection::apply(tx, &rough).await.unwrap();
            for (k, idx) in [
                (EventKind::Acknowledgement, 1),
                (EventKind::MakingUp, 2),
                (EventKind::FairPoint, 3),
            ] {
                let mut ev = BondEventInput::deriver_reading(
                    k,
                    format!("ease-msg-{idx}"),
                    day(2026, 12, 20),
                    at + TimeDelta::minutes(5 + idx),
                );
                ev.message_id = Some(ease_msg_id);
                ev.source_revision = Some(ease_msg_rev.clone());
                let res = affection::apply(tx, &ev).await.unwrap();
                assert_eq!(res.mood_strength, Some(MoodStrength::Moderate));
            }
            Ok(())
        })
        .await
        .unwrap();

    // Interleaved easing turns (A, B, A) lower a strong mood by at most two words total.
    seed_agent(&owner, "interleave", "Plain speaker.").await;
    let interleave = AgentId::new("interleave");
    store
        .scoped(&interleave, async |tx| {
            let turn_a = Uuid::new_v4();
            let turn_b = Uuid::new_v4();
            let mut rough_i = BondEventInput::deriver_reading(
                EventKind::RoughWords,
                "interleave-rough",
                day(2026, 12, 20),
                at,
            );
            rough_i.about_phrase = Some("interleaved snap".to_owned());
            assert_eq!(
                affection::apply(tx, &rough_i).await.unwrap().mood_strength,
                Some(MoodStrength::Strong)
            );
            let mut ea1 = BondEventInput::deriver_reading(
                EventKind::Acknowledgement,
                "interleave-a1",
                day(2026, 12, 20),
                at + TimeDelta::minutes(1),
            );
            ea1.turn_id = Some(turn_a);
            assert_eq!(
                affection::apply(tx, &ea1).await.unwrap().mood_strength,
                Some(MoodStrength::Moderate)
            );
            let mut eb = BondEventInput::deriver_reading(
                EventKind::FairPoint,
                "interleave-b",
                day(2026, 12, 20),
                at + TimeDelta::minutes(2),
            );
            eb.turn_id = Some(turn_b);
            assert_eq!(
                affection::apply(tx, &eb).await.unwrap().mood_strength,
                Some(MoodStrength::Mild)
            );
            let mut ea2 = BondEventInput::deriver_reading(
                EventKind::MakingUp,
                "interleave-a2",
                day(2026, 12, 20),
                at + TimeDelta::minutes(3),
            );
            ea2.turn_id = Some(turn_a);
            let res_a2 = affection::apply(tx, &ea2).await.unwrap();
            assert_eq!(res_a2.mood_name, Some(MoodName::Hurt));
            assert_eq!(res_a2.mood_strength, Some(MoodStrength::Mild));
            Ok(())
        })
        .await
        .unwrap();

    // 3. Heavy-news and reluctant-reply facts stay out of goals, workers, and protected turns.
    let snap = Snapshot {
        agent: "alpha".to_owned(),
        enabled: true,
        events: Vec::new(),
        private_feeling: Some(PrivateFeeling {
            mood: None,
            held_lines: Vec::new(),
            inner_text: None,
            inner_uses: Vec::new(),
            sources: Vec::new(),
            bond: Some(BondSlot {
                state: alpha_state,
                display_override: None,
                heavy_news: true,
                reluctant_reply: true,
            }),
        }),
    };
    let social =
        context::render_slot(&snap, "alpha", RequestKind::EligibleSocial, |_| true).unwrap();
    assert!(social.contains("heavy news"));
    assert!(social.contains("goes against what feels welcome"));
    for req in [
        RequestKind::SameAgentGoal,
        RequestKind::ProtectedWork,
        RequestKind::Worker,
        RequestKind::OtherAgent,
    ] {
        assert_eq!(context::render_slot(&snap, "alpha", req, |_| true), None);
    }

    // Also prove no column on memory.bond_events holds conversation text.
    let event_cols = q1::<String>(
        &owner,
        "SELECT column_name FROM information_schema.columns WHERE table_schema = 'memory' AND table_name = 'bond_events'",
        &[],
    )
    .await;
    for forbidden in [
        "content",
        "text",
        "transcript",
        "about",
        "expected",
        "why",
        "quote",
    ] {
        assert!(
            !event_cols.iter().any(|c| c.contains(forbidden)),
            "{forbidden} in {event_cols:?}"
        );
    }

    // Verify pg_err helper compiles and SQL refuses invalid phrase control chars.
    let alpha_tx_err = store
        .scoped(&alpha, async |tx| {
            let mut bad = BondEventInput::deriver_reading(
                EventKind::RoughWords,
                "bad-ctrl",
                day(2026, 12, 20),
                at,
            );
            bad.about_phrase = Some("line1\nline2".to_owned());
            Ok(affection::apply(tx, &bad).await)
        })
        .await
        .unwrap();
    assert!(matches!(alpha_tx_err, Err(BondError::InvalidPhrase)));
    let sql_ctrl = agent(&db, "alpha")
        .await
        .query_one(
            "SELECT * FROM memory.bond_apply_event('owner', 'rough_words', 'deriver_reading', 'sql-ctrl', '2026-12-20'::date, $1::timestamptz, NULL, NULL, NULL, NULL, NULL, E'a\\nb', NULL, false, false, NULL)",
            &[&at_sys],
        )
        .await
        .map_err(|e| BondError::Store(StoreError::Postgres(e)));
    assert_eq!(pg_err(sql_ctrl).code(), Some(&SqlState::CHECK_VIOLATION));
}

#[tokio::test]
async fn a_weaker_cross_mood_waits_until_the_stronger_one_has_eased() {
    let (db, owner) = open_world("world_bonds_stronger_stays").await;
    seed_agent(&owner, "alpha", "Alpha speaks calmly.").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let t0 = ts("2026-12-01T10:00:00Z");
    let put_off = |key: &str, at: DateTime<Utc>| {
        let mut event =
            BondEventInput::record_fact(EventKind::PromisePutOff, key, at.date_naive(), at);
        event.about_phrase = Some("the review moved again".to_owned());
        event
    };
    store
        .scoped(&alpha, async |tx| {
            let mut rough = BondEventInput::deriver_reading(
                EventKind::RoughWords,
                "rough",
                day(2026, 12, 1),
                t0,
            );
            rough.about_phrase = Some("harsh remark during review".to_owned());
            affection::apply(tx, &rough).await.unwrap();

            let soon = t0 + TimeDelta::hours(1);
            let held = affection::apply(tx, &put_off("put-off-1", soon))
                .await
                .unwrap();
            assert_eq!(held.outcome, ApplyOutcome::Applied);
            let mood = affection::read(tx, &alpha, OWNER_PERSON_ID, soon)
                .await
                .unwrap()
                .mood
                .unwrap();
            assert_eq!(
                (mood.name, mood.strength, mood.about.as_deref()),
                (
                    MoodName::Hurt,
                    MoodStrength::Strong,
                    Some("harsh remark during review")
                )
            );

            // Two steps of 12 hours leave the hurt mild, so a new mild cause takes over.
            let later = t0 + TimeDelta::hours(25);
            affection::apply(tx, &put_off("put-off-2", later))
                .await
                .unwrap();
            let mood = affection::read(tx, &alpha, OWNER_PERSON_ID, later)
                .await
                .unwrap()
                .mood
                .unwrap();
            assert_eq!(
                (mood.name, mood.strength, mood.about.as_deref()),
                (
                    MoodName::Annoyed,
                    MoodStrength::Mild,
                    Some("the review moved again")
                )
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn the_same_silences_move_only_the_agent_whose_persona_minds_them() {
    use AffectionStep::{Distant, Guarded, Steady};
    let (db, owner) = open_world("world_bonds_first_message").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let start = ts("2026-12-01T10:00:00Z");
    let read_as = async |agent: &AgentId, minds: bool| {
        let rule = DisplayRule {
            pace: None,
            reveal: DisplayReveal::Some,
            covers: Vec::new(),
            slip_sentence: None,
            source: DisplayRuleSource::Persona,
        };
        store
            .scoped(agent, async |tx| {
                affection::set_reading(tx, &"0".repeat(64), &rule, None, minds, false).await
            })
            .await
            .unwrap();
    };
    // What code writes when the wait after `last_from_person` has passed.
    let silence = async |agent: &AgentId, last_from_person: i64, at: DateTime<Utc>| {
        store
            .scoped(agent, async |tx| {
                let state = affection::read(tx, agent, OWNER_PERSON_ID, at).await?;
                let event = BondEventInput::unanswered_first_message(
                    &state,
                    last_from_person,
                    at.date_naive(),
                    at,
                );
                Ok(affection::apply(tx, &event).await.unwrap())
            })
            .await
            .unwrap()
    };

    // One or two silences move nothing, the third does. However many follow, none leads to the lowest step.
    let minded = [Steady, Steady, Guarded, Guarded, Guarded, Guarded, Guarded];
    for (name, minds, kind, steps) in [
        ("sore", true, "first_message_unanswered", minded),
        ("easygoing", false, "no_answer", [Steady; 7]),
    ] {
        seed_agent(&owner, name, "Plain speaker.").await;
        let agent = AgentId::new(name);
        read_as(&agent, minds).await;
        for (n, (after_days, step)) in [0, 3, 6, 7, 8, 12, 13].into_iter().zip(steps).enumerate() {
            let at = start + TimeDelta::days(after_days);
            let first = silence(&agent, n as i64, at).await;
            assert_eq!(
                (first.outcome, first.affection, first.mood_name),
                (ApplyOutcome::Applied, step, None),
                "{name}, silence {n}"
            );
            // A second message in the same silence, a restart and a persona read anew add nothing.
            read_as(&agent, !minds).await;
            let again = silence(&agent, n as i64, at + TimeDelta::hours(30)).await;
            assert_eq!(
                (again.outcome, again.entry_id, again.affection),
                (ApplyOutcome::Duplicate, first.entry_id, step),
                "{name}, silence {n}"
            );
            read_as(&agent, minds).await;
        }
        let kinds = q1::<String>(
            &owner,
            "SELECT kind FROM memory.bond_events WHERE agent_id = $1",
            &[&name],
        )
        .await;
        assert_eq!(kinds, [kind; 7]);
        let state = store
            .scoped(&agent, async |tx| {
                affection::read(tx, &agent, OWNER_PERSON_ID, start).await
            })
            .await
            .unwrap();
        // Silence is neither a time they spoke nor something they lived through together.
        assert_eq!(state.last_spoke_at, None, "{name}");
        assert!(!state.has_shared_history, "{name}");
    }

    // Three other causes lead to the lowest step, a week after the last step at the earliest. A long absence is silence
    // too: it does not lead there, and once there it does not wipe the way back up.
    seed_agent(&owner, "cross", "Plain speaker.").await;
    let cross = AgentId::new("cross");
    read_as(&cross, true).await;
    for (n, step) in [(0, Steady), (3, Steady), (6, Guarded)] {
        let at = start + TimeDelta::days(n);
        assert_eq!(silence(&cross, n, at).await.affection, step, "day {n}");
    }
    for (kind, after_days, step) in [
        (EventKind::PromisePutOff, 7, Guarded),
        (EventKind::PromisePutOff, 8, Guarded),
        (EventKind::PromisePutOff, 9, Guarded),
        (EventKind::LongAbsence, 13, Guarded),
        (EventKind::PromisePutOff, 14, Distant),
        (EventKind::LongAbsence, 21, Distant),
        (EventKind::WorkDoneTogether, 22, Distant),
        (EventKind::LongAbsence, 29, Distant),
        (EventKind::WorkDoneTogether, 30, Distant),
        (EventKind::LongAbsence, 37, Distant),
        (EventKind::WorkDoneTogether, 38, Guarded),
    ] {
        let at = start + TimeDelta::days(after_days);
        let key = format!("day {after_days}");
        let event = BondEventInput::record_fact(kind, key, at.date_naive(), at);
        let applied = store
            .scoped(&cross, async |tx| {
                Ok(affection::apply(tx, &event).await.unwrap())
            })
            .await
            .unwrap();
        assert_eq!(
            (applied.outcome, applied.affection),
            (ApplyOutcome::Applied, step),
            "day {after_days}"
        );
    }
}

/// What a message says as the core stores it: under its own first line.
fn as_stored(label: &str, said: &str) -> String {
    format!("{label} 2026-12-20 21:00 America/Argentina/Buenos_Aires\n\n{said}")
}

#[tokio::test]
async fn a_quote_is_what_was_said_and_nothing_the_core_wrote_above_it() {
    let (_db, owner) = open_owner("world_bonds_quote_rule").await;
    let left = async |source: &str, phrase: &str| {
        one::<Option<String>>(
            &owner,
            "SELECT memory.bond_without_quotes($1, $2)",
            &[&phrase, &source],
        )
        .await
    };
    // (what was said, the held phrase, what is left of it), the same with the core's line above and without.
    for (said, phrase, want) in [
        ("Shut up!", "being told to shut up", Some("being told to")),
        ("Fine.", "2026-12-20 and 2026", Some("2026-12-20 and 2026")),
        // A bracket the person wrote is theirs, and so is a line like the core's below the core's own.
        (
            "[LINA app] is what I call it",
            "that LINA app is what they wanted",
            Some("that they wanted"),
        ),
        (
            "[draft] 2027-01-02 is too late",
            "sad about 2027-01-02 again",
            Some("sad about again"),
        ),
        // Taking one quote out joins the words of another.
        (
            "The plan failed. You never listen.",
            "the plan you never listen failed",
            None,
        ),
        (
            "회의 취소해. 내 말 좀 들어",
            "회의 내 말 좀 들어 취소해",
            None,
        ),
        // Two words are a quote when one of them is Korean, the last one by its beginning too.
        ("LINA 회의가 싫어", "LINA 회의가 길었음", Some("길었음")),
        ("LINA 회의가 싫어", "LINA 회의를 미룸", Some("미룸")),
        ("the LINA app is slow", "a LINA app", Some("a LINA app")),
    ] {
        assert_eq!(left(said, phrase).await.as_deref(), want, "bare {said:?}");
        for label in ["[LINA app]", "[LINA routine]", "[LINA goal]", "[LINA note]"] {
            let source = as_stored(label, said);
            assert_eq!(left(&source, phrase).await.as_deref(), want, "{source:?}");
        }
    }
    let twice = as_stored("[LINA app]", &as_stored("[LINA app]", "See this."));
    assert_eq!(
        left(&twice, "sent 2026-12-20 back").await.as_deref(),
        Some("sent back")
    );
}

#[tokio::test]
async fn a_message_that_goes_takes_its_own_words_and_leaves_what_the_agent_felt() {
    // (what the person said, the held phrase, what is left of it)
    let cases = [
        (
            "You missed it again, as in 2025.",
            "waited since 2026-12-20 for the LINA app",
            Some("waited since 2026-12-20 for the LINA app"),
        ),
        (
            "Honestly, you NEVER  listen to a word I say!",
            "was told \"you never listen to a word\" during review",
            Some("was told during review"),
        ),
        (
            "너는 내 말을 진짜 하나도 안 듣는구나",
            "회의에서 내 말을 진짜 하나도 안 듣는다고 함",
            Some("회의에서 함"),
        ),
        ("그 색 싫어, 바꿔", "그 색 싫어", None),
        ("Shut up!", "being told to shut up", Some("being told to")),
        (
            "The door code is 48213.",
            "asked about 48213 twice",
            Some("asked about twice"),
        ),
        // One short word or two small ones in common are no quote.
        (
            "no",
            "no word before the change",
            Some("no word before the change"),
        ),
        (
            "I read the end of the draft",
            "skipped the middle of the plan",
            Some("skipped the middle of the plan"),
        ),
        ("응", "응원 없이 넘어감", Some("응원 없이 넘어감")),
    ];
    let (db, owner) = open_world("world_bonds_quotes").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let at = ts("2026-12-20T12:00:00Z");
    let ways = [
        // As memory.forget_message does it, in one statement.
        "UPDATE talk.messages SET forgotten_at = now(), content = '' WHERE message_id = $1",
        "DELETE FROM talk.messages WHERE message_id = $1",
    ];
    for (n, (said, held, left)) in cases.into_iter().enumerate() {
        // The phrase rests on the message that goes, or on a later one while it quotes this earlier one.
        for (w, (way, rests_on_it)) in [(ways[0], true), (ways[1], true), (ways[0], false)]
            .into_iter()
            .enumerate()
        {
            let name = format!("quote_{n}_{w}");
            seed_agent(&owner, &name, "Plain speaker.").await;
            let agent = AgentId::new(name.as_str());
            let (conv, turn) = (Uuid::new_v4(), Uuid::new_v4());
            let gone = insert_msg(
                &owner,
                &name,
                conv,
                turn,
                &format!("{name}:1"),
                &as_stored("[LINA app]", said),
            )
            .await;
            let later = insert_msg(&owner, &name, conv, turn, &format!("{name}:2"), "Hm.").await;
            let (id, revision) = if rests_on_it { gone.clone() } else { later };
            let mut event = BondEventInput::deriver_reading(
                EventKind::RoughWords,
                "episode",
                at.date_naive(),
                at,
            );
            event.message_id = Some(id);
            event.source_revision = Some(revision);
            event.about_phrase = Some(held.to_owned());
            event.expected_phrase = Some("a calmer talk".to_owned());
            let read = async || {
                store
                    .scoped(&agent, async |tx| {
                        affection::read(tx, &agent, OWNER_PERSON_ID, at).await
                    })
                    .await
                    .unwrap()
            };
            store
                .scoped(&agent, async |tx| {
                    Ok(affection::apply(tx, &event).await.unwrap())
                })
                .await
                .unwrap();
            let before = read().await;

            owner.execute(way, &[&gone.0]).await.unwrap();

            let mut expected = before.clone();
            expected.mood.as_mut().unwrap().about = left.map(str::to_owned);
            // An appraisal that has read the old phrase must start again.
            expected.revision += i32::from(left != Some(held));
            assert_eq!(read().await, expected, "{said:?} by {way:?}");
            let kept: String = one(
                &owner,
                "SELECT state FROM memory.bond_events WHERE agent_id = $1",
                &[&name],
            )
            .await;
            assert_eq!(kept, "active", "{said:?} by {way:?}");
        }
    }
}

/// An appraisal may have read a phrase from an inner note alone, so it has to wait for a message that goes then too.
#[tokio::test]
async fn a_message_that_goes_takes_the_bond_lock_of_an_agent_with_only_an_inner_note() {
    let (db, owner) = open_owner("world_bonds_note_lock").await;
    seed_agent(&owner, "alpha", "Plain speaker.").await;
    exec(
        &owner,
        "INSERT INTO memory.inner_notes (agent_id, holder, source_kind, source_timer_key, felt, plain_unsaid)
         VALUES ('alpha', 'owner', 'timer', 'night', 'calm', 'Unsaid')",
    )
    .await;
    let appraisal = connect(&db.owner_dsn()).await;
    let is_free = async || {
        let lock = "SELECT pg_try_advisory_xact_lock(hashtextextended('alpha' || E'\\x1f' || 'owner', 179))";
        one::<bool>(&appraisal, lock, &[]).await
    };
    let (conv, turn) = (Uuid::new_v4(), Uuid::new_v4());
    for (uid, way) in [
        (
            "alpha:1",
            "UPDATE talk.messages SET forgotten_at = now(), content = '' WHERE message_id = $1",
        ),
        ("alpha:2", "DELETE FROM talk.messages WHERE message_id = $1"),
    ] {
        let (id, _) = insert_msg(&owner, "alpha", conv, turn, uid, "Hm.").await;
        exec(&owner, "BEGIN").await;
        owner.execute(way, &[&id]).await.unwrap();
        assert!(!is_free().await, "free while open: {way}");
        exec(&owner, "COMMIT").await;
        assert!(is_free().await, "held after the end: {way}");
    }
}

#[tokio::test]
async fn habituation_and_recovery_apply_across_every_kind_without_shifting_affection() {
    let (db, owner) = open_world("world_bonds_habituation_all").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let base = ts("2026-12-01T10:00:00Z");

    for spec in &KINDS {
        // Agent A: repeat inside habituation window (2 episodes -> stays Steady).
        let name_in = format!("hi_{}", spec.name);
        seed_agent(&owner, &name_in, "Quiet speaker.").await;
        let id_in = AgentId::new(name_in);
        store
            .scoped(&id_in, async |tx| {
                let first = BondEventInput {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    kind: spec.kind,
                    source_origin: spec.source_origin,
                    episode_key: "first".to_owned(),
                    observed_on: day(2026, 12, 1),
                    occurred_at: base,
                    message_id: None,
                    source_revision: None,
                    goal_id: None,
                    taste_id: None,
                    turn_id: spec.is_easing.then(Uuid::new_v4),
                    about_phrase: spec.initial_mood.map(|_| "first".to_owned()),
                    expected_phrase: None,
                    agent_caused: false,
                    indirect: false,
                    strength_cap: None,
                };
                let r1 = affection::apply(tx, &first).await.unwrap();
                assert_eq!(r1.mood_strength, spec.initial_strength, "{}", spec.name);
                assert_eq!(r1.affection, AffectionStep::Steady, "{}", spec.name);

                let repeat_at = base + TimeDelta::hours(12);
                let second = BondEventInput {
                    episode_key: "second".to_owned(),
                    observed_on: day(2026, 12, 2),
                    occurred_at: repeat_at,
                    about_phrase: spec.initial_mood.map(|_| "second".to_owned()),
                    ..first
                };
                let r2 = affection::apply(tx, &second).await.unwrap();
                let expected_hab = match spec.initial_strength {
                    Some(MoodStrength::Strong) => Some(MoodStrength::Moderate),
                    Some(MoodStrength::Moderate) => Some(MoodStrength::Mild),
                    Some(MoodStrength::Mild) => Some(MoodStrength::Mild),
                    None => None,
                };
                assert_eq!(r2.mood_strength, expected_hab, "{}", spec.name);
                assert_eq!(r2.affection, AffectionStep::Steady, "{}", spec.name);
                Ok(())
            })
            .await
            .unwrap();

        // Agent B: repeat after habituation window with no intervening repeat -> full strength returns.
        let name_after = format!("ha_{}", spec.name);
        seed_agent(&owner, &name_after, "Quiet speaker.").await;
        let id_after = AgentId::new(name_after);
        store
            .scoped(&id_after, async |tx| {
                let first = BondEventInput {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    kind: spec.kind,
                    source_origin: spec.source_origin,
                    episode_key: "first".to_owned(),
                    observed_on: day(2026, 12, 1),
                    occurred_at: base,
                    message_id: None,
                    source_revision: None,
                    goal_id: None,
                    taste_id: None,
                    turn_id: spec.is_easing.then(Uuid::new_v4),
                    about_phrase: spec.initial_mood.map(|_| "first".to_owned()),
                    expected_phrase: None,
                    agent_caused: false,
                    indirect: false,
                    strength_cap: None,
                };
                affection::apply(tx, &first).await.unwrap();
                let after_at = base + TimeDelta::days(i64::from(spec.habituation_window_days) + 1);
                let second = BondEventInput {
                    episode_key: "after".to_owned(),
                    observed_on: after_at.date_naive(),
                    occurred_at: after_at,
                    about_phrase: spec.initial_mood.map(|_| "after".to_owned()),
                    ..first
                };
                let r2 = affection::apply(tx, &second).await.unwrap();
                assert_eq!(r2.mood_strength, spec.initial_strength, "{}", spec.name);
                assert_eq!(r2.affection, AffectionStep::Steady, "{}", spec.name);
                Ok(())
            })
            .await
            .unwrap();
    }
}
