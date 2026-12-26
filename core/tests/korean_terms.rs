//! Offline comparison and DB prompt-assembly tests for scoped Korean term corrections (`lina#1582`).

use std::fs;
use std::path::Path;

use lina_core::application::context::Disabled;
use lina_core::application::evaluation::terms::{TermEvalSet, evaluate_terms};
use lina_core::store::{AgentId, Store};
use lina_core::talk::test_assemble_open_prompt;
use serde_json::json;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

mod support;

async fn owner(dsn: &str) -> Client {
    let (client, conn) = tokio_postgres::connect(dsn, NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    client
}

async fn setup_turn(
    own: &Client,
    uid: &str,
    speaker_ref: &str,
    text: &str,
    parts: Option<serde_json::Value>,
) -> (Uuid, Uuid) {
    let parts = parts.unwrap_or_else(|| json!([{"type": "text", "text": text}]));
    let row = own
        .query_one(
            "WITH c AS (
                INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                VALUES (gen_random_uuid(), 'alpha', 'app', 'BASE')
                ON CONFLICT (agent_id, holder) WHERE kind = 'app'
                DO UPDATE SET system_prompt = EXCLUDED.system_prompt
                RETURNING conversation_id
             ), t AS (
                INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                SELECT gen_random_uuid(), 'alpha', conversation_id, 'complete', 'test-model', 'low' FROM c
                RETURNING turn_id, conversation_id
             ), msg AS (
                INSERT INTO talk.messages (
                    uid, source, agent_id, conversation_id, turn_id, role, speaker, speaker_ref,
                    grade, scope, content, content_sha256, native, ts
                )
                SELECT $1, 'agent', 'alpha', conversation_id::text, turn_id, 'user', 'owner', $2,
                       'owner', 'agent', $3, $4,
                       jsonb_build_object('input', jsonb_build_object('parts', $5::jsonb)),
                       now()
                FROM t
             )
             SELECT conversation_id, turn_id FROM t",
            &[&uid, &speaker_ref, &text, &format!("sha-{uid}"), &parts],
        )
        .await
        .unwrap();
    (row.get(0), row.get(1))
}

fn fixture_path() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/korean_terms/set.json")
}

#[test]
fn synthetic_comparison_separates_term_checks_from_voice_tells_and_is_non_blocking() {
    let raw = fs::read_to_string(fixture_path()).unwrap();
    let set: TermEvalSet = serde_json::from_str(&raw).unwrap();
    let report = evaluate_terms(&set);

    assert!(!report.blocking);
    assert_eq!(report.total_cases, 12);
    assert_eq!(report.missed_expected, 3);
    assert_eq!(report.missed_caught, 3);
    assert!(report.missed_unflagged.is_empty());
    assert!(report.false_positives.is_empty());
    assert_eq!(
        report.particle_mismatch_cases,
        vec!["in-scope-particle-mismatch"]
    );
    assert_eq!(
        report.invented_term_cases,
        vec!["no-established-term-invented"]
    );
    assert_eq!(
        report.voice_tell_flagged_cases,
        vec!["in-scope-voice-tell-separate"]
    );
    assert!(report.non_korean_script_cases.is_empty());

    let voice_case = report
        .cases
        .iter()
        .find(|c| c.id == "in-scope-voice-tell-separate")
        .unwrap();
    assert!(!voice_case.warned);
    assert_eq!(voice_case.voice_tell_findings, 2);
}

#[tokio::test]
async fn term_slot_respects_person_subject_withdrawal_and_forget_without_changing_voice() {
    let db = support::database("korean_terms_slot");
    db.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let own = owner(&db.owner_dsn()).await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");

    let (src_conv, _src_turn) = setup_turn(
        &own,
        "alice:src",
        "owner:alice",
        "결제 일정 얘기에서는 '슬롯' 대신 '시간대'라고 불러 줘.",
        None,
    )
    .await;
    let term_id = "11111111-1111-4111-8111-111111111111";
    let term_json = json!({
        "terms": [{
            "id": term_id,
            "avoid": "슬롯",
            "use": "시간대",
            "subject": "결제 일정",
            "person": "owner:alice",
            "status": "active",
            "source_uid": "alice:src"
        }]
    });
    own.execute(
        "INSERT INTO memory.corrections (correction_id, agent_id, conversation_id, message_uid, said, about, detail)
         VALUES (gen_random_uuid(), 'alpha', $1, 'alice:src', '결제 일정 얘기에서는 ''슬롯'' 대신 ''시간대''라고 불러 줘.', 'work', $2)",
        &[&src_conv, &term_json],
    )
    .await
    .unwrap();

    // 1. Same person, matching subject (compound spelling with particle).
    let (c_match, t_match) = setup_turn(
        &own,
        "alice:match",
        "owner:alice",
        "이번 주 결제일정 슬롯 확인해 줘.",
        None,
    )
    .await;
    let p_match = test_assemble_open_prompt(
        &store,
        &Disabled,
        &alpha,
        c_match,
        t_match,
        "alice:match",
        false,
        "BASE",
        false,
        true,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    assert!(p_match.contains("## Applicable terms for this person and subject"));
    assert!(p_match.contains("use \"시간대\" instead of \"슬롯\""));
    assert!(p_match.contains("keep the agent's own voice and tone unchanged"));
    assert!(p_match.contains("without inventing a name"));

    // 2. Same person, unaffected subject -> unchanged BASE.
    let (c_other, t_other) = setup_turn(
        &own,
        "alice:other",
        "owner:alice",
        "서버 장비 점검에서 빈 슬롯 확인해 줘.",
        None,
    )
    .await;
    let p_other = test_assemble_open_prompt(
        &store,
        &Disabled,
        &alpha,
        c_other,
        t_other,
        "alice:other",
        false,
        "BASE",
        false,
        true,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    assert_eq!(p_other, "BASE");

    // 2b. Steering the same turn from an unaffected subject to `결제 일정` loads the term slot,
    // and steering back away drops it again.
    own.execute(
        "INSERT INTO talk.messages (
            uid, source, agent_id, conversation_id, turn_id, role, speaker, speaker_ref,
            grade, scope, content, content_sha256, native, ts
         ) VALUES (
            'alice:steer-in', 'agent', 'alpha', $1::text, $2, 'user', 'owner', 'owner:alice',
            'owner', 'agent', '이제 결제 일정 슬롯도 봐 줘.', 'sha-steer-in',
            jsonb_build_object('input', jsonb_build_object('parts', jsonb_build_array(
                jsonb_build_object('type', 'text', 'text', '이제 결제 일정 슬롯도 봐 줘.')
            ))),
            now()
         )",
        &[&c_other.to_string(), &t_other],
    )
    .await
    .unwrap();
    let p_steered_in = test_assemble_open_prompt(
        &store,
        &Disabled,
        &alpha,
        c_other,
        t_other,
        "alice:other",
        false,
        "BASE",
        false,
        true,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    assert!(p_steered_in.contains("use \"시간대\" instead of \"슬롯\""));

    own.execute(
        "INSERT INTO talk.messages (
            uid, source, agent_id, conversation_id, turn_id, role, speaker, speaker_ref,
            grade, scope, content, content_sha256, native, ts
         ) VALUES (
            'alice:steer-out', 'agent', 'alpha', $1::text, $2, 'user', 'owner', 'owner:alice',
            'owner', 'agent', '다시 서버 장비 슬롯만 봐 줘.', 'sha-steer-out',
            jsonb_build_object('input', jsonb_build_object('parts', jsonb_build_array(
                jsonb_build_object('type', 'text', 'text', '다시 서버 장비 슬롯만 봐 줘.')
            ))),
            now()
         )",
        &[&c_other.to_string(), &t_other],
    )
    .await
    .unwrap();
    let p_steered_out = test_assemble_open_prompt(
        &store,
        &Disabled,
        &alpha,
        c_other,
        t_other,
        "alice:other",
        false,
        "BASE",
        false,
        true,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    assert_eq!(p_steered_out, "BASE");

    // 3. Another person, same subject -> unchanged BASE.
    let (c_bob, t_bob) = setup_turn(
        &own,
        "bob:match",
        "owner:bob",
        "이번 주 결제 일정 슬롯 확인해 줘.",
        None,
    )
    .await;
    let p_bob = test_assemble_open_prompt(
        &store,
        &Disabled,
        &alpha,
        c_bob,
        t_bob,
        "bob:match",
        false,
        "BASE",
        false,
        true,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    assert_eq!(p_bob, "BASE");

    // 4. Relayed/pasted-only message on same subject -> unchanged BASE.
    let (c_pasted, t_pasted) = setup_turn(
        &own,
        "alice:pasted",
        "owner:alice",
        "이번 주 결제 일정 슬롯 확인해 줘.",
        Some(json!([{"type": "pasted", "text": "이번 주 결제 일정 슬롯 확인해 줘."}])),
    )
    .await;
    let p_pasted = test_assemble_open_prompt(
        &store,
        &Disabled,
        &alpha,
        c_pasted,
        t_pasted,
        "alice:pasted",
        false,
        "BASE",
        false,
        true,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    assert_eq!(p_pasted, "BASE");

    // 5. Withdrawn correction -> unchanged BASE.
    own.execute(
        "UPDATE memory.corrections SET detail = jsonb_set(detail, '{terms,0,status}', '\"ended\"') WHERE about = 'work'",
        &[],
    )
    .await
    .unwrap();
    let p_ended = test_assemble_open_prompt(
        &store,
        &Disabled,
        &alpha,
        c_match,
        t_match,
        "alice:match",
        false,
        "BASE",
        false,
        true,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    assert_eq!(p_ended, "BASE");

    // 6. Re-activate then forget source message -> immediately excluded.
    own.execute(
        "UPDATE memory.corrections SET detail = jsonb_set(detail, '{terms,0,status}', '\"active\"') WHERE about = 'work'",
        &[],
    )
    .await
    .unwrap();
    own.execute(
        "UPDATE talk.messages SET forgotten_at = now(), content = '', native = '{}'::jsonb, content_sha256 = 'forgotten'
         WHERE uid = 'alice:src'",
        &[],
    )
    .await
    .unwrap();
    let p_forgotten = test_assemble_open_prompt(
        &store,
        &Disabled,
        &alpha,
        c_match,
        t_match,
        "alice:match",
        false,
        "BASE",
        false,
        true,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    assert_eq!(p_forgotten, "BASE");
}
