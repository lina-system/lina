//! Private inner-layer store, RLS/holder isolation, admission lifecycle, source withdrawal,
//! non-evidence for tastes, and non-imperative rendering contracts (lina#567).

use chrono::{DateTime, TimeZone, Utc};
use lina_core::application::affection;
use lina_core::application::context;
use lina_core::application::context::{BondSlot, PrivateFeeling, RequestKind, Snapshot};
use lina_core::application::tastes;
use lina_core::application::tastes::{
    EpisodeEvidenceInput, EpisodeKind, OriginKind, RecordKind, SourceKind, TasteKind, TasteStatus,
    Valence,
};
use lina_core::memory::bonds::{
    AffectionStep, BondEventInput, BondState, DisplayReveal, DisplayRule, DisplayRuleSource,
    EventKind, HeldMood, MoodName, MoodPace, MoodStrength,
};
use lina_core::memory::inner::{
    self, InnerError, InnerSource, InnerState, MAX_ADMITTED_ITEMS, MAX_HELD_ITEMS, NewInnerNote,
    OWNER_PERSON_ID,
};
use lina_core::memory::reads;
use lina_core::store::{AgentId, Store};
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::*;

fn ts(rfc3339: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(rfc3339).unwrap().to_utc()
}

async fn seed_agent(owner: &Client, agent: &str) {
    owner
        .execute(
            "INSERT INTO world.agents (agent_id, display_name, specialty, persona, model, reasoning_effort, timezone, context_window)
             VALUES ($1, $1, 'General', 'Quiet and plain.', 'test-model', 'medium', 'UTC', 4000)
             ON CONFLICT (agent_id) DO NOTHING",
            &[&agent],
        )
        .await
        .unwrap();
}

async fn seed_app_msg(
    owner: &Client,
    agent: &str,
    holder: &str,
    uid: &str,
    speaker: &str,
    content: &str,
) -> (i64, String, Uuid) {
    let conv = Uuid::new_v4();
    let turn = Uuid::new_v4();
    let role = if speaker == "owner" {
        "user"
    } else {
        "assistant"
    };
    owner
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, holder, kind, system_prompt)
             VALUES ($1, $2, $3, 'app', 'BASE')
             ON CONFLICT (agent_id, holder) WHERE kind = 'app' DO NOTHING",
            &[&conv, &agent, &holder],
        )
        .await
        .unwrap();
    let conv_id: Uuid = owner
        .query_one(
            "SELECT conversation_id FROM talk.conversations WHERE agent_id = $1 AND holder = $2 AND kind = 'app'",
            &[&agent, &holder],
        )
        .await
        .unwrap()
        .get(0);
    owner
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, $2, $3, 'complete', 'test-model', 'medium')",
            &[&turn, &agent, &conv_id],
        )
        .await
        .unwrap();
    let row = owner
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, holder, session_id, conversation_id, turn_id,
                 role, speaker, scope, content, content_sha256, ts, native)
             VALUES ($1, 'agent', $2, $3, $4, $4, $5, $6, $7, 'agent', $8,
                 encode(sha256(convert_to($8, 'UTF8')), 'hex'), now(), '{}'::jsonb)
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
            ],
        )
        .await
        .unwrap();
    (row.get(0), row.get(1), turn)
}

#[tokio::test]
async fn inner_notes_schema_has_no_numeric_scores_and_isolates_agents_holders_and_direct_writes() {
    let (db, owner) = open_owner("inner_notes_isolation").await;
    seed_agent(&owner, "alpha").await;
    seed_agent(&owner, "beta").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let beta = AgentId::new("beta");

    // 1. No numeric score or strength column exists on memory.inner_notes.
    let bad_cols = q2::<String, String>(
        &owner,
        "SELECT column_name, data_type
         FROM information_schema.columns
         WHERE table_schema = 'memory' AND table_name = 'inner_notes'
           AND (
               column_name ~* '(score|strength|weight|rating|intensity|valence)'
               OR data_type IN ('numeric', 'real', 'double precision')
           )",
        &[],
    )
    .await;
    assert!(
        bad_cols.is_empty(),
        "unexpected numeric/score columns: {bad_cols:?}"
    );

    // 2. No function of World, affection, friendship or taste writes or references memory.inner_notes.
    let world_refs = q1::<String>(
        &owner,
        "SELECT p.proname
         FROM pg_proc p
         JOIN pg_namespace n ON n.oid = p.pronamespace
         WHERE (n.nspname = 'world' OR (n.nspname = 'memory' AND p.proname ~ '(^bond_|taste|friendship|peer_updates|withheld_mood)'))
           AND p.prosrc ILIKE '%inner_notes%'",
        &[],
    )
    .await;
    assert!(
        world_refs.is_empty(),
        "world functions must not touch inner_notes: {world_refs:?}"
    );

    let second_pid: i64 = one(
        &owner,
        "INSERT INTO memory.people (name, owner) VALUES ('Second Person', false) RETURNING person_id",
        &[],
    )
    .await;
    let roster_holder = format!("roster:{second_pid}");
    // 3. Seed one message per agent and one for another holder; verify all 3 event source kinds.
    let (alpha_msg, alpha_rev, _) = seed_app_msg(
        &owner,
        "alpha",
        "owner",
        "a-m1",
        "owner",
        "Please keep this brief.",
    )
    .await;
    let (_beta_msg, _beta_rev, _) = seed_app_msg(
        &owner,
        "beta",
        "owner",
        "b-m1",
        "owner",
        "Thanks for checking.",
    )
    .await;
    let (roster_msg, roster_rev, _) = seed_app_msg(
        &owner,
        "alpha",
        &roster_holder,
        "r-m1",
        "owner",
        "Different person.",
    )
    .await;
    let goal_id = Uuid::new_v4();

    let (msg_note, goal_note, timer_note) = store
        .scoped(&alpha, async |tx| {
            let n1 = inner::record(
                tx,
                &NewInnerNote {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    source: InnerSource::Message {
                        message_id: alpha_msg,
                        revision: alpha_rev.clone(),
                    },
                    felt: "stung by the clipped tone".to_owned(),
                    plain_unsaid: "That felt dismissive after the work I put in.".to_owned(),
                    held: "kept the sting to myself".to_owned(),
                    written_at: Some(ts("2026-12-22T09:00:00Z")),
                },
            )
            .await
            .unwrap();
            let n2 = inner::record(
                tx,
                &NewInnerNote {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    source: InnerSource::Goal(goal_id),
                    felt: "relieved it closed cleanly".to_owned(),
                    plain_unsaid: "Glad that deadline is behind us.".to_owned(),
                    held: String::new(),
                    written_at: Some(ts("2026-12-22T09:05:00Z")),
                },
            )
            .await
            .unwrap();
            let n3 = inner::record(
                tx,
                &NewInnerNote {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    source: InnerSource::Timer("morning:2026-12-22".to_owned()),
                    felt: "still slightly uneasy".to_owned(),
                    plain_unsaid: "I wondered if yesterday ended abruptly.".to_owned(),
                    held: "wondering if yesterday was awkward".to_owned(),
                    written_at: Some(ts("2026-12-22T09:10:00Z")),
                },
            )
            .await
            .unwrap();
            Ok((n1, n2, n3))
        })
        .await
        .unwrap();

    let alpha_rows = store
        .scoped(&alpha, async |tx| {
            inner::list_for_person(tx, OWNER_PERSON_ID).await
        })
        .await
        .unwrap();
    assert_eq!(alpha_rows.len(), 3);
    assert_eq!(alpha_rows[0].note_id, timer_note);
    assert_eq!(alpha_rows[1].note_id, goal_note);
    assert_eq!(alpha_rows[2].note_id, msg_note);
    assert_eq!(alpha_rows[2].agent_id, "alpha");
    assert_eq!(alpha_rows[2].person_id, OWNER_PERSON_ID);
    assert_eq!(alpha_rows[2].state, InnerState::Held);
    assert!(!alpha_rows[2].let_go);
    assert_eq!(alpha_rows[1].held, "");

    // 4. Another agent sees zero rows, cannot cite alpha's message, and cannot mutate alpha's notes.
    let beta_rows = store
        .scoped(&beta, async |tx| {
            inner::list_for_person(tx, OWNER_PERSON_ID).await
        })
        .await
        .unwrap();
    assert!(beta_rows.is_empty());

    let beta_client = agent(&db, "beta").await;
    let err = beta_client
        .execute(
            "SELECT memory.record_inner_note('owner', 'message', $1, $2, NULL, NULL, 'peek', 'peek', '', now())",
            &[&alpha_msg, &alpha_rev],
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some(&SqlState::CHECK_VIOLATION));

    let beta_mut = store
        .scoped(&beta, async |tx| {
            let lg = inner::let_go(tx, msg_note, None).await?;
            let cl = inner::claim_admission(tx, msg_note, Uuid::new_v4(), None).await?;
            Ok((lg, cl))
        })
        .await
        .unwrap();
    assert_eq!(beta_mut, (false, None));

    // 5. Direct DML from lina_app is refused (writes go only through schema memory functions).
    let alpha_client = agent(&db, "alpha").await;
    refused! { &alpha_client, SqlState::INSUFFICIENT_PRIVILEGE =>
        "INSERT INTO memory.inner_notes (agent_id, person_id, source_kind, source_timer_key, felt, plain_unsaid) VALUES ('alpha', 'owner', 'timer', 'direct', 'f', 'u')";
        "UPDATE memory.inner_notes SET felt = 'tampered'";
        "DELETE FROM memory.inner_notes";
    }

    // 6. Holder isolation: unregistered holder is refused; registered roster:<id> sees zero owner
    //    notes, cannot cite owner messages, and its own note stays invisible to owner.
    let unknown_holder = agent(&db, "alpha").await;
    unknown_holder
        .execute(
            "SELECT set_config('lina.holder', 'roster:999999', false)",
            &[],
        )
        .await
        .unwrap();
    let unknown_err = unknown_holder
        .execute(
            "SELECT memory.record_inner_note('roster:999999', 'timer', NULL, NULL, NULL, 't', 'f', 'u', '', now())",
            &[],
        )
        .await
        .unwrap_err();
    assert_eq!(unknown_err.code(), Some(&SqlState::INSUFFICIENT_PRIVILEGE));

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
            "SELECT count(*) FROM memory.inner_notes",
            &[]
        )
        .await,
        0
    );
    let cross_holder = roster_client
        .execute(
            "SELECT memory.record_inner_note($1, 'message', $2, $3, NULL, NULL, 'f', 'u', '', now())",
            &[&roster_holder, &alpha_msg, &alpha_rev],
        )
        .await
        .unwrap_err();
    assert_eq!(cross_holder.code(), Some(&SqlState::CHECK_VIOLATION));
    roster_client
        .execute(
            "SELECT memory.record_inner_note($1, 'message', $2, $3, NULL, NULL, 'f', 'u', 'h', now())",
            &[&roster_holder, &roster_msg, &roster_rev],
        )
        .await
        .unwrap();
    assert_eq!(
        count_of(
            &alpha_client,
            "SELECT count(*) FROM memory.inner_notes",
            &[]
        )
        .await,
        3
    );

    // 7. Invalid shapes and validation errors are rejected.
    let bad_imperative = store
        .scoped(&alpha, async |tx| {
            Ok(inner::record(
                tx,
                &NewInnerNote {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    source: InnerSource::Timer("bad-imp".to_owned()),
                    felt: "quietly hurt".to_owned(),
                    plain_unsaid: "I wish you had read the 2nd draft.".to_owned(),
                    held: "Always give a short reply".to_owned(),
                    written_at: None,
                },
            )
            .await)
        })
        .await
        .unwrap();
    assert!(matches!(
        bad_imperative,
        Err(InnerError::DisallowedClause("held"))
    ));

    let bad_digit = store
        .scoped(&alpha, async |tx| {
            Ok(inner::record(
                tx,
                &NewInnerNote {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    source: InnerSource::Timer("bad-num".to_owned()),
                    felt: "annoyed level 3".to_owned(),
                    plain_unsaid: "ok".to_owned(),
                    held: String::new(),
                    written_at: None,
                },
            )
            .await)
        })
        .await
        .unwrap();
    assert!(matches!(
        bad_digit,
        Err(InnerError::DisallowedClause("felt"))
    ));

    let bad_client = store
        .scoped(&alpha, async |tx| {
            Ok(inner::record(
                tx,
                &NewInnerNote {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    source: InnerSource::Timer("ok".to_owned()),
                    felt: "line1\nline2".to_owned(),
                    plain_unsaid: "ok".to_owned(),
                    held: String::new(),
                    written_at: None,
                },
            )
            .await)
        })
        .await
        .unwrap();
    assert!(matches!(bad_client, Err(InnerError::InvalidField("felt"))));

    let bad_sql_shape = alpha_client
        .execute(
            "SELECT memory.record_inner_note('owner', 'timer', $1, $2, NULL, 't1', 'f', 'u', '', now())",
            &[&alpha_msg, &alpha_rev],
        )
        .await
        .unwrap_err();
    assert_eq!(bad_sql_shape.code(), Some(&SqlState::CHECK_VIOLATION));

    let bad_owner_state = owner
        .execute(
            "INSERT INTO memory.inner_notes (agent_id, person_id, source_kind, source_timer_key, felt, plain_unsaid, held, state, let_go)
             VALUES ('alpha', 'owner', 'timer', 'bad-state', 'f', 'u', 'h', 'released', false)",
            &[],
        )
        .await
        .unwrap_err();
    assert_eq!(bad_owner_state.code(), Some(&SqlState::CHECK_VIOLATION));

    // 8. Speaker's permitted account stays untouched when alpha writes its private interpretation.
    assert_eq!(
        one::<String>(
            &owner,
            "SELECT content FROM talk.messages WHERE message_id = $1",
            &[&alpha_msg],
        )
        .await,
        "Please keep this brief."
    );
}

#[tokio::test]
async fn inner_notes_lifecycle_atomic_claim_release_and_single_admission() {
    let (db, owner) = open_owner("inner_notes_lifecycle").await;
    seed_agent(&owner, "alpha").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");

    let (held_note, empty_held_note) = store
        .scoped(&alpha, async |tx| {
            let n1 = inner::record(
                tx,
                &NewInnerNote {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    source: InnerSource::Timer("t:held".to_owned()),
                    felt: "quietly hurt".to_owned(),
                    plain_unsaid: "That landed harder than I showed.".to_owned(),
                    held: "never said I felt rushed".to_owned(),
                    written_at: Some(ts("2026-12-22T08:00:00Z")),
                },
            )
            .await
            .unwrap();
            let n2 = inner::record(
                tx,
                &NewInnerNote {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    source: InnerSource::Timer("t:empty".to_owned()),
                    felt: "steady".to_owned(),
                    plain_unsaid: "Nothing stayed unspoken.".to_owned(),
                    held: String::new(),
                    written_at: Some(ts("2026-12-22T08:01:00Z")),
                },
            )
            .await
            .unwrap();
            Ok((n1, n2))
        })
        .await
        .unwrap();

    // Empty held note cannot be claimed for admission.
    let empty_claim = store
        .scoped(&alpha, async |tx| {
            inner::claim_admission(tx, empty_held_note, Uuid::new_v4(), None).await
        })
        .await
        .unwrap();
    assert_eq!(empty_claim, None);

    // Let go transitions held -> released, preserving the old note for later at-most-once admission.
    let (went, again) = store
        .scoped(&alpha, async |tx| {
            Ok((
                inner::let_go(tx, held_note, Some(ts("2026-12-22T09:00:00Z"))).await?,
                inner::let_go(tx, held_note, Some(ts("2026-12-22T09:01:00Z"))).await?,
            ))
        })
        .await
        .unwrap();
    assert!(went);
    assert!(!again);

    let after_let_go = store
        .scoped(&alpha, async |tx| {
            inner::list_for_person(tx, OWNER_PERSON_ID).await
        })
        .await
        .unwrap();
    let released = after_let_go
        .iter()
        .find(|n| n.note_id == held_note)
        .unwrap();
    assert_eq!(released.state, InnerState::Released);
    assert!(released.let_go);
    assert_eq!(released.held, "never said I felt rushed");
    assert!(
        inner::render_block(&after_let_go)
            .is_none_or(|block| !block.text.contains("never said I felt rushed"))
    );

    // Two concurrent contenders (normal reply vs chance to speak first): exactly one wins the claim.
    let c1 = agent(&db, "alpha").await;
    let c2 = agent(&db, "alpha").await;
    let turn_reply = Uuid::new_v4();
    let turn_chance = Uuid::new_v4();
    let p1: [&(dyn tokio_postgres::types::ToSql + Sync); 2] = [&held_note, &turn_reply];
    let p2: [&(dyn tokio_postgres::types::ToSql + Sync); 2] = [&held_note, &turn_chance];
    let (r1, r2) = tokio::join!(
        c1.query_one(
            "SELECT memory.claim_inner_note_admission($1, $2, now())",
            &p1,
        ),
        c2.query_one(
            "SELECT memory.claim_inner_note_admission($1, $2, now())",
            &p2,
        ),
    );
    let t1: Option<Uuid> = r1.unwrap().get(0);
    let t2: Option<Uuid> = r2.unwrap().get(0);
    assert_eq!(usize::from(t1.is_some()) + usize::from(t2.is_some()), 1);
    let first_token = t1.or(t2).unwrap();

    // Failed or held-back reply releases the claim without consuming it, staying released.
    let released_ok = store
        .scoped(&alpha, async |tx| {
            inner::release_admission(tx, held_note, first_token).await
        })
        .await
        .unwrap();
    assert!(released_ok);

    // Retry claims and confirms admission once; later claims and let_go fail.
    let turn_retry = Uuid::new_v4();
    let (retry_token, confirmed, second_claim, lg_after_admit) = store
        .scoped(&alpha, async |tx| {
            let tok = inner::claim_admission(tx, held_note, turn_retry, None)
                .await?
                .expect("retry must re-claim");
            let ok = inner::confirm_admission(tx, held_note, tok, None).await?;
            let second = inner::claim_admission(tx, held_note, Uuid::new_v4(), None).await?;
            let lg = inner::let_go(tx, held_note, None).await?;
            Ok((tok, ok, second, lg))
        })
        .await
        .unwrap();
    assert_ne!(retry_token, first_token);
    assert!(confirmed);
    assert_eq!(second_claim, None);
    assert!(!lg_after_admit);

    let final_row = store
        .scoped(&alpha, async |tx| {
            inner::list_for_person(tx, OWNER_PERSON_ID).await
        })
        .await
        .unwrap()
        .into_iter()
        .find(|n| n.note_id == held_note)
        .unwrap();
    assert_eq!(final_row.state, InnerState::Admitted);
    assert!(final_row.let_go);
    assert!(final_row.admitted_at.is_some());
}

#[tokio::test]
async fn inner_notes_outlive_an_edit_a_forget_and_a_delete_without_quotes_and_never_feed_tastes() {
    let (db, owner) = open_owner("inner_notes_withdrawal").await;
    seed_agent(&owner, "alpha").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");

    // Seed a person self-description page that must never be edited by a change of the source.
    owner
        .execute(
            "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person)
             VALUES ('person:owner', '*', 'person', 'owner', 'Prefers morning check-ins.', 'owner')",
            &[],
        )
        .await
        .unwrap();

    let (msg_forget, rev_forget, _) = seed_app_msg(
        &owner,
        "alpha",
        "owner",
        "w-f1",
        "owner",
        "A careless remark.",
    )
    .await;
    let (msg_delete, rev_delete, _) = seed_app_msg(
        &owner,
        "alpha",
        "owner",
        "w-d1",
        "owner",
        "Another careless remark.",
    )
    .await;
    let (msg_correct, rev_correct, _) = seed_app_msg(
        &owner,
        "alpha",
        "owner",
        "w-c1",
        "owner",
        "Initial wording.",
    )
    .await;

    let (note_forget, note_delete, note_correct, note_timer, claimed_token) = store
        .scoped(&alpha, async |tx| {
            let nf = inner::record(
                tx,
                &NewInnerNote {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    source: InnerSource::Message {
                        message_id: msg_forget,
                        revision: rev_forget.clone(),
                    },
                    felt: "a careless remark".to_owned(),
                    plain_unsaid: "Unsaid forget".to_owned(),
                    held: "held forget".to_owned(),
                    written_at: None,
                },
            )
            .await
            .unwrap();
            let nd = inner::record(
                tx,
                &NewInnerNote {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    source: InnerSource::Message {
                        message_id: msg_delete,
                        revision: rev_delete.clone(),
                    },
                    felt: "awkward".to_owned(),
                    plain_unsaid: "Unsaid delete".to_owned(),
                    held: "still hearing \"another careless remark\" at night".to_owned(),
                    written_at: None,
                },
            )
            .await
            .unwrap();
            let nc = inner::record(
                tx,
                &NewInnerNote {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    source: InnerSource::Message {
                        message_id: msg_correct,
                        revision: rev_correct.clone(),
                    },
                    felt: "hurt by wording".to_owned(),
                    plain_unsaid: "Unsaid correct".to_owned(),
                    held: "held correct".to_owned(),
                    written_at: None,
                },
            )
            .await
            .unwrap();
            let tok = inner::claim_admission(tx, nc, Uuid::new_v4(), None)
                .await
                .unwrap()
                .expect("claim before correction");
            let nt = inner::record(
                tx,
                &NewInnerNote {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    source: InnerSource::Timer("keep:timer".to_owned()),
                    felt: "calm".to_owned(),
                    plain_unsaid: "Unsaid keep".to_owned(),
                    held: "kept timer line".to_owned(),
                    written_at: None,
                },
            )
            .await
            .unwrap();
            Ok((nf, nd, nc, nt, tok))
        })
        .await
        .unwrap();

    // 1. Editing a cited message leaves its note, live claim included, and the person self-description as they were.
    owner
        .execute(
            "UPDATE talk.messages SET content = 'Corrected wording.' WHERE message_id = $1",
            &[&msg_correct],
        )
        .await
        .unwrap();
    let (after_correct, confirm_after_edit) = store
        .scoped(&alpha, async |tx| {
            Ok((
                inner::list_for_person(tx, OWNER_PERSON_ID).await?,
                inner::confirm_admission(tx, note_correct, claimed_token, None).await?,
            ))
        })
        .await
        .unwrap();
    let edited = after_correct
        .iter()
        .find(|n| n.note_id == note_correct)
        .unwrap();
    assert_eq!(edited.state, InnerState::Held);
    assert_eq!(edited.felt, "hurt by wording");
    assert_eq!(edited.plain_unsaid, "Unsaid correct");
    assert_eq!(edited.held, "held correct");
    assert!(edited.withdrawn_at.is_none());
    assert!(confirm_after_edit);
    assert_eq!(
        one::<String>(
            &owner,
            "SELECT compiled_truth FROM memory.pages WHERE slug = 'person:owner'",
            &[],
        )
        .await,
        "Prefers morning check-ins."
    );
    // Recording against the superseded revision is rejected.
    let stale_err = store
        .scoped(&alpha, async |tx| {
            Ok(inner::record(
                tx,
                &NewInnerNote {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    source: InnerSource::Message {
                        message_id: msg_correct,
                        revision: rev_correct.clone(),
                    },
                    felt: "stale".to_owned(),
                    plain_unsaid: "stale".to_owned(),
                    held: String::new(),
                    written_at: None,
                },
            )
            .await)
        })
        .await
        .unwrap();
    assert!(matches!(stale_err, Err(InnerError::Store(_))));

    // 2. Forgetting and deleting cited messages take only the quoted words out of the notes, and leave other notes alone.
    owner
        .execute(
            "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
            &[&msg_forget],
        )
        .await
        .unwrap();
    owner
        .execute(
            "DELETE FROM talk.messages WHERE message_id = $1",
            &[&msg_delete],
        )
        .await
        .unwrap();
    let remaining = store
        .scoped(&alpha, async |tx| {
            inner::list_for_person(tx, OWNER_PERSON_ID).await
        })
        .await
        .unwrap();
    let texts = |id: Uuid| {
        let note = remaining.iter().find(|n| n.note_id == id).unwrap();
        [
            note.felt.as_str(),
            note.plain_unsaid.as_str(),
            note.held.as_str(),
        ]
    };
    assert_eq!(texts(note_forget), ["", "Unsaid forget", "held forget"]);
    assert_eq!(
        texts(note_delete),
        ["awkward", "Unsaid delete", "still hearing at night"]
    );
    assert_eq!(
        texts(note_correct),
        ["hurt by wording", "Unsaid correct", "held correct"]
    );
    assert_eq!(
        texts(note_timer),
        ["calm", "Unsaid keep", "kept timer line"]
    );

    // 3. An inner note is never eligible evidence for a taste (#96). The gate judges it only while World is on.
    db.world_on();
    let taste_out = store
        .scoped(&alpha, async |tx| {
            tastes::record_evidence(
                tx,
                &EpisodeEvidenceInput {
                    record_kind: RecordKind::Taste,
                    target_kind: TasteKind::Media,
                    label: "rainy radio".to_owned(),
                    valence: Valence::Like,
                    reaction_valence: Valence::Like,
                    episode_key: format!("inner:{note_timer}"),
                    episode_kind: EpisodeKind::Conversation,
                    observed_on: "2026-12-22".to_owned(),
                    source_kind: SourceKind::InnerNote,
                    source_ref: format!("inner:{note_timer}"),
                    source_revision: "rev:1".to_owned(),
                    message_id: None,
                    goal_id: None,
                    world_event_id: None,
                    observation_id: None,
                    origin_kind: OriginKind::Real,
                    person_asserted: false,
                    made_from_keys: Vec::new(),
                    whereabouts_time: None,
                    whereabouts_days: Vec::new(),
                    visit: None,
                    note: None,
                    at_rfc3339: Some("2026-12-22T10:00:00Z".to_owned()),
                },
            )
            .await
        })
        .await
        .unwrap();
    assert!(!taste_out.eligible);
    assert_eq!(taste_out.status, TasteStatus::Candidate);
    assert_eq!(taste_out.support_episodes, 0);
}

#[tokio::test]
async fn an_edit_in_the_same_transaction_keeps_the_note_and_its_claim() {
    let (_db, owner) = open_owner("inner_notes_same_tx_correction").await;
    seed_agent(&owner, "alpha").await;
    let conv_id = Uuid::new_v4();
    let turn_id = Uuid::new_v4();
    exec(
        &owner,
        &format!(
            "INSERT INTO talk.conversations (conversation_id, agent_id, holder, kind, system_prompt)
             VALUES ('{conv_id}', 'alpha', 'owner', 'app', 'BASE');
             INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ('{turn_id}', 'alpha', '{conv_id}', 'complete', 'test-model', 'medium');"
        ),
    )
    .await;

    // Insert message, record inner note, claim admission, and correct message content in ONE tx
    // so PostgreSQL keeps the exact same xmin across every write.
    exec(&owner, "BEGIN").await;
    let row = owner
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, holder, session_id, conversation_id, turn_id,
                 role, speaker, scope, content, content_sha256, ts, native)
             VALUES ('same-tx-1', 'agent', 'alpha', 'owner', $1, $1, $2, 'user', 'owner', 'agent',
                 'First draft.', encode(sha256(convert_to('First draft.', 'UTF8')), 'hex'), now(), '{}'::jsonb)
             RETURNING message_id, message_id::text || ':' || xmin::text, xmin::text",
            &[&conv_id.to_string(), &turn_id],
        )
        .await
        .unwrap();
    let msg_id: i64 = row.get(0);
    let rev_before: String = row.get(1);
    let xmin_before: String = row.get(2);

    exec(&owner, "SELECT set_config('lina.agent_id', 'alpha', true)").await;
    let note_id: Uuid = one(
        &owner,
        "SELECT memory.record_inner_note('owner', 'message', $1, $2, NULL, NULL, 'hurt briefly', 'Unsaid same tx', 'held same tx', now())",
        &[&msg_id, &rev_before],
    )
    .await;
    let claim_turn = Uuid::new_v4();
    let claim_token: Uuid = one(
        &owner,
        "SELECT memory.claim_inner_note_admission($1, $2, now())",
        &[&note_id, &claim_turn],
    )
    .await;
    let xmin_after: String = one(
        &owner,
        "UPDATE talk.messages SET content = 'Corrected same tx.' WHERE message_id = $1 RETURNING xmin::text",
        &[&msg_id],
    )
    .await;
    assert_eq!(
        xmin_after, xmin_before,
        "test requires same-tx update with unchanged xmin"
    );

    let state_row = owner
        .query_one(
            "SELECT state, felt, plain_unsaid, held, admission_claim_token, withdrawn_at IS NOT NULL
             FROM memory.inner_notes WHERE note_id = $1",
            &[&note_id],
        )
        .await
        .unwrap();
    assert_eq!(state_row.get::<_, String>(0), "held");
    assert_eq!(state_row.get::<_, String>(1), "hurt briefly");
    assert_eq!(state_row.get::<_, String>(2), "Unsaid same tx");
    assert_eq!(state_row.get::<_, String>(3), "held same tx");
    assert_eq!(state_row.get::<_, Option<Uuid>>(4), Some(claim_token));
    assert!(!state_row.get::<_, bool>(5));

    let confirmed: bool = one(
        &owner,
        "SELECT memory.confirm_inner_note_admission($1, $2, now())",
        &[&note_id, &claim_token],
    )
    .await;
    assert!(confirmed);
    exec(&owner, "COMMIT").await;
}

#[tokio::test]
async fn an_edit_keeps_note_and_receipt_and_forgetting_takes_the_quotes_out_of_every_note_and_receipt()
 {
    let (db, owner) = open_owner("inner_notes_receipt_words").await;
    seed_agent(&owner, "alpha").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let (message_id, revision, turn) =
        seed_app_msg(&owner, "alpha", "owner", "r-1", "owner", "Not now.").await;
    store
        .scoped(&alpha, async |tx| {
            for (source, felt, plain_unsaid, held, written_at) in [
                (
                    InnerSource::Message {
                        message_id,
                        revision,
                    },
                    "brushed aside",
                    "I wanted a minute with you",
                    "the walk we never planned",
                    "2026-12-22T09:00:00Z",
                ),
                // This one rests on no message, and still quotes the text the person will forget.
                (
                    InnerSource::Timer("night".to_owned()),
                    "heard not today again",
                    "Not today",
                    "Not today!",
                    "2026-12-22T10:00:00Z",
                ),
            ] {
                let note = NewInnerNote {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    source,
                    felt: felt.to_owned(),
                    plain_unsaid: plain_unsaid.to_owned(),
                    held: held.to_owned(),
                    written_at: Some(ts(written_at)),
                };
                inner::record(tx, &note).await.unwrap();
            }
            let notes = inner::list_current(tx, OWNER_PERSON_ID).await?;
            let block = inner::render_block(&notes).unwrap();
            reads::record_inner(tx, turn, &block.notes).await
        })
        .await
        .unwrap();
    let notes = "SELECT concat_ws('|', state, felt, plain_unsaid, held) FROM memory.inner_notes ORDER BY written_at";
    let receipts = "SELECT words FROM memory.reads WHERE via = 'inner' ORDER BY words";
    let first = "held|brushed aside|I wanted a minute with you|the walk we never planned";

    owner
        .execute(
            "UPDATE talk.messages SET content = 'Not today.' WHERE message_id = $1",
            &[&message_id],
        )
        .await
        .unwrap();
    assert_eq!(
        q1::<String>(&owner, notes, &[]).await,
        [first, "held|heard not today again|Not today|Not today!"]
    );
    assert_eq!(
        q1::<String>(&owner, receipts, &[]).await,
        [
            "heard not today again\nNot today!",
            "the walk we never planned"
        ]
    );

    owner
        .execute(
            "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
            &[&message_id],
        )
        .await
        .unwrap();
    assert_eq!(
        q1::<String>(&owner, notes, &[]).await,
        [first, "held|heard again||"]
    );
    // The receipt that rests on the message goes with it.
    assert_eq!(q1::<String>(&owner, receipts, &[]).await, ["heard again"]);
}

#[tokio::test]
async fn list_current_returns_the_latest_note_the_latest_held_lines_and_the_latest_admitted_ones() {
    const ADMITTED: i64 = MAX_ADMITTED_ITEMS + 2;
    const HELD: i64 = MAX_HELD_ITEMS as i64 + 2;
    let (db, owner) = open_owner("inner_notes_list_current").await;
    seed_agent(&owner, "alpha").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let start = ts("2026-12-01T00:00:00Z");
    let at = |minute: i64| Some(start + chrono::Duration::minutes(minute));

    let (current, admitted, held, latest) = store
        .scoped(&AgentId::new("alpha"), async |tx| {
            let record = async |minute: i64, held: &str| {
                let note = NewInnerNote {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    source: InnerSource::Timer(format!("t:{minute}")),
                    felt: "steady".to_owned(),
                    plain_unsaid: "Unsaid.".to_owned(),
                    held: held.to_owned(),
                    written_at: at(minute),
                };
                inner::record(tx, &note).await.unwrap()
            };
            let mut admitted = Vec::new();
            for minute in 0..ADMITTED {
                admitted.push(record(minute, "said later").await);
            }
            // The first written is the last admitted, so the two orders cannot be confused.
            for (order, note) in (100..).zip(admitted.iter().rev()) {
                let token = inner::claim_admission(tx, *note, Uuid::new_v4(), at(order))
                    .await?
                    .unwrap();
                assert!(inner::confirm_admission(tx, *note, token, at(order)).await?);
            }
            let mut held = Vec::new();
            for minute in 200..200 + HELD {
                held.push(record(minute, "still held").await);
            }
            let latest = record(300, "").await;
            let current = inner::list_current(tx, OWNER_PERSON_ID).await?;
            Ok((current, admitted, held, latest))
        })
        .await
        .unwrap();

    // Newest first: the note with no held line, the newest held ones, then the ones admitted last.
    let mut expected = vec![latest];
    expected.extend(held.iter().rev().take(MAX_HELD_ITEMS));
    expected.extend(admitted[..admitted.len() - 2].iter().rev());
    let current: Vec<Uuid> = current.iter().map(|note| note.note_id).collect();
    assert_eq!(current, expected);
}

/// A forget may empty the newest feelings. The newest one left is the latest then, a let-go note's too.
#[tokio::test]
async fn the_latest_feeling_is_the_newest_one_a_forget_has_left() {
    let (db, owner) = open_owner("inner_notes_latest_feeling").await;
    seed_agent(&owner, "alpha").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let (message_id, ..) = seed_app_msg(
        &owner,
        "alpha",
        "owner",
        "l-1",
        "owner",
        "You ruined the whole plan.",
    )
    .await;
    store
        .scoped(&alpha, async |tx| {
            for (felt, held, written_at, let_go) in [
                ("stung", "a quiet walk home", "2026-12-22T08:00:00Z", false),
                ("glad after the walk", "", "2026-12-22T10:00:00Z", true),
                ("ruined the whole plan", "", "2026-12-22T11:00:00Z", false),
                // What is left of this one reads as an order, so it is not shown.
                (
                    "ruined the whole plan keep thinking about it",
                    "",
                    "2026-12-22T11:30:00Z",
                    false,
                ),
            ] {
                let note = NewInnerNote {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    source: InnerSource::Timer(format!("at:{written_at}")),
                    felt: felt.to_owned(),
                    plain_unsaid: "Unsaid.".to_owned(),
                    held: held.to_owned(),
                    written_at: Some(ts(written_at)),
                };
                let id = inner::record(tx, &note).await.unwrap();
                if let_go {
                    assert!(inner::let_go(tx, id, None).await?);
                }
            }
            Ok(())
        })
        .await
        .unwrap();
    owner
        .execute(
            "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
            &[&message_id],
        )
        .await
        .unwrap();
    let current = store
        .scoped(&alpha, async |tx| {
            inner::list_current(tx, OWNER_PERSON_ID).await
        })
        .await
        .unwrap();
    assert_eq!(
        inner::render_block(&current).unwrap().text,
        "Latest feeling: glad after the walk.\nStill held:\n- a quiet walk home"
    );
}

/// The quick look for shared words finds every kind of quote the rule of the held mood names (lina#179).
#[tokio::test]
async fn a_note_loses_each_kind_of_quote_and_keeps_what_is_none() {
    let (_db, owner) = open_owner("inner_notes_quote_kinds").await;
    for (n, (said, held, left)) in [
        (
            "You NEVER  listen to me!",
            "heard \"never listen to\" again",
            "heard again",
        ),
        (
            "[LINA app] 2026-12-20 21:00 UTC\n\nShut up!",
            "told to shut up",
            "told to",
        ),
        (
            "The door code is 48213.",
            "asked about 48213 twice",
            "asked about twice",
        ),
        (
            "너는 내 말을 진짜 안 듣는구나",
            "회의에서 내 말을 진짜 안 듣는다고 함",
            "회의에서 함",
        ),
        ("LINA 회의가 싫어", "LINA 회의를 미룸", "미룸"),
        (
            "I read the end of the draft",
            "skipped the middle of the plan",
            "skipped the middle of the plan",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let agent = format!("quote_{n}");
        seed_agent(&owner, &agent).await;
        let (message_id, ..) = seed_app_msg(&owner, &agent, "owner", &agent, "owner", said).await;
        owner
            .execute(
                "INSERT INTO memory.inner_notes (agent_id, holder, source_kind, source_timer_key, felt, plain_unsaid, held)
                 VALUES ($1, 'owner', 'timer', 'night', 'calm', 'Unsaid', $2)",
                &[&agent, &held],
            )
            .await
            .unwrap();
        owner
            .execute(
                "DELETE FROM talk.messages WHERE message_id = $1",
                &[&message_id],
            )
            .await
            .unwrap();
        let kept: String = one(
            &owner,
            "SELECT held FROM memory.inner_notes WHERE agent_id = $1",
            &[&agent],
        )
        .await;
        assert_eq!(kept, left, "{said}");
    }
}

/// What one person had forgotten leaves the notes and receipts about another person as they are.
#[tokio::test]
async fn a_forgotten_message_takes_quotes_only_out_of_what_its_own_holder_has() {
    let (_db, owner) = open_owner("inner_notes_two_holders").await;
    seed_agent(&owner, "alpha").await;
    let said = "See you tomorrow morning.";
    let mut messages = Vec::new();
    for holder in ["owner", "roster:2"] {
        let uid = format!("h-{holder}");
        let (message_id, _, turn) =
            seed_app_msg(&owner, "alpha", holder, &uid, "owner", said).await;
        messages.push(message_id);
        owner
            .execute(
                "WITH note AS (
                     INSERT INTO memory.inner_notes (agent_id, holder, source_kind, source_timer_key, felt, plain_unsaid, held)
                     VALUES ('alpha', $1, 'timer', 'night', 'left waiting', 'Unsaid', 'never said see you tomorrow morning')
                     RETURNING note_id)
                 INSERT INTO memory.reads (agent_id, holder, turn_id, via, inner_id, words)
                 SELECT 'alpha', $1, $2, 'inner', note_id::text, 'never said see you tomorrow morning' FROM note",
                &[&holder, &turn],
            )
            .await
            .unwrap();
    }
    let stored = "SELECT concat_ws('|', n.holder, n.revision, n.held, r.words)
        FROM memory.inner_notes AS n JOIN memory.reads AS r ON r.inner_id = n.note_id::text AND r.holder = n.holder
        ORDER BY n.holder";
    let untouched =
        "owner|1|never said see you tomorrow morning|never said see you tomorrow morning";
    for (message_id, owners) in [
        (messages[1], untouched),
        (messages[0], "owner|2|never said|never said"),
    ] {
        owner
            .execute(
                "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
                &[&message_id],
            )
            .await
            .unwrap();
        assert_eq!(
            q1::<String>(&owner, stored, &[]).await,
            [owners, "roster:2|2|never said|never said"]
        );
    }
}

#[tokio::test]
async fn rendered_inner_block_sits_beside_bond_state_only_on_eligible_social_requests() {
    let words = ["first", "second", "third", "fourth"];
    let notes: Vec<inner::InnerNoteRecord> = words
        .iter()
        .enumerate()
        .map(|(idx, word)| inner::InnerNoteRecord {
            note_id: Uuid::from_u128((idx + 1) as u128),
            agent_id: "alpha".to_owned(),
            person_id: OWNER_PERSON_ID.to_owned(),
            written_at: Utc
                .with_ymd_and_hms(2026, 12, 22, 9, (idx + 1) as u32, 0)
                .unwrap(),
            source: InnerSource::Timer(format!("t:{word}")),
            felt: format!("{word} feeling"),
            plain_unsaid: format!("unsaid {word}"),
            held: format!("held {word}"),
            let_go: false,
            state: InnerState::Held,
            admitted_at: None,
            withdrawn_at: None,
            revision: 1,
            heavy_news: false,
            reluctance: false,
        })
        .collect();
    let block = inner::render_block(&notes).expect("inner block").text;
    assert_eq!(block.matches("- held ").count(), MAX_HELD_ITEMS);
    assert!(block.contains("Latest feeling: fourth feeling."));
    assert!(!block.contains("unsaid "));

    let snap = Snapshot {
        agent: "alpha".to_owned(),
        enabled: true,
        events: Vec::new(),
        private_feeling: Some(PrivateFeeling {
            mood: None,
            held_lines: Vec::new(),
            inner_text: Some(block.clone()),
            inner_uses: Vec::new(),
            sources: Vec::new(),
            bond: Some(BondSlot {
                state: BondState {
                    agent_id: "alpha".to_owned(),
                    person_id: OWNER_PERSON_ID.to_owned(),
                    affection: AffectionStep::Steady,
                    mood: Some(HeldMood {
                        name: MoodName::Annoyed,
                        strength: MoodStrength::Mild,
                        about: Some("brushed-off note".to_owned()),
                        expected: Some("a direct answer".to_owned()),
                        acknowledged: false,
                        since: Some(ts("2026-12-22T08:00:00Z")),
                        decayed_at: Some(ts("2026-12-22T08:00:00Z")),
                    }),
                    display_rule: Some(DisplayRule {
                        pace: None,
                        reveal: DisplayReveal::Low,
                        covers: Vec::new(),
                        slip_sentence: None,
                        source: DisplayRuleSource::Persona,
                    }),
                    mood_pace: MoodPace::Steady,
                    minds_unanswered_first: false,
                    last_spoke_at: None,
                    has_shared_history: true,
                    revision: 1,
                },
                display_override: None,
                heavy_news: false,
                reluctant_reply: false,
            }),
        }),
    };
    let social =
        context::render_slot(&snap, "alpha", RequestKind::EligibleSocial, |_| true).unwrap();
    assert!(social.contains("Standing with the person is steady."));
    assert!(social.contains("Latest feeling: fourth feeling."));
    assert!(social.contains("- held fourth"));
    for req in [
        RequestKind::SameAgentGoal,
        RequestKind::ProtectedWork,
        RequestKind::Worker,
        RequestKind::OtherAgent,
    ] {
        assert_eq!(context::render_slot(&snap, "alpha", req, |_| true), None);
    }
}

/// Reading the state in the morning eases the mood by the agent's pace and leaves the held line as it was written.
#[tokio::test]
async fn a_mood_is_weaker_by_morning_while_the_held_line_stays_held() {
    let (db, owner) = open_world("inner_notes_overnight").await;
    seed_agent(&owner, "alpha").await;
    owner
        .execute(
            "UPDATE world.agents SET mood_pace = 'quick' WHERE agent_id = 'alpha'",
            &[],
        )
        .await
        .unwrap();
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let (message_id, revision, _) =
        seed_app_msg(&owner, "alpha", "owner", "late", "owner", "Whatever.").await;
    let (night, morning) = (ts("2026-12-21T23:00:00Z"), ts("2026-12-22T08:00:00Z"));
    let (evening, next_day, notes) = store
        .scoped(&alpha, async |tx| {
            let hurt = BondEventInput::deriver_reading(
                EventKind::RoughWords,
                "late",
                night.date_naive(),
                night,
            );
            affection::apply(tx, &hurt).await.unwrap();
            inner::record(
                tx,
                &NewInnerNote {
                    person_id: OWNER_PERSON_ID.to_owned(),
                    source: InnerSource::Message {
                        message_id,
                        revision: revision.clone(),
                    },
                    felt: "stung by the short answer".to_owned(),
                    plain_unsaid: "That was a cold way to end the day.".to_owned(),
                    held: "kept the sting to myself".to_owned(),
                    written_at: Some(night),
                },
            )
            .await
            .unwrap();
            Ok((
                affection::read(tx, &alpha, OWNER_PERSON_ID, night).await?,
                affection::read(tx, &alpha, OWNER_PERSON_ID, morning).await?,
                inner::list_for_person(tx, OWNER_PERSON_ID).await?,
            ))
        })
        .await
        .unwrap();
    let (evening, next_day) = (evening.mood.unwrap(), next_day.mood.unwrap());
    assert_eq!(
        (evening.name, next_day.name),
        (MoodName::Hurt, MoodName::Hurt)
    );
    assert!(
        next_day.strength < evening.strength,
        "{evening:?} {next_day:?}"
    );
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].state, InnerState::Held);
    assert!(
        inner::render_block(&notes)
            .unwrap()
            .text
            .contains("kept the sting to myself")
    );
}
