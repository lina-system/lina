//! Store-layer invariants for `memory.style_lines`, `memory.style_evidence`, `memory.style_events`,
//! `memory.corrections` (`about = 'style'`), `memory.record_style_evidence`, and `memory.forget_style` (lina#564).

use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::*;

async fn seed_msg(
    owner: &Client,
    agent_id: &str,
    conv: Uuid,
    (conv_kind, turn_state): (&str, &str),
    uid: &str,
    parts: serde_json::Value,
    ts: &str,
) -> i64 {
    owner
        .execute(
            "INSERT INTO world.agents (agent_id, model, reasoning_effort, display_name)
             VALUES ($1, 'm', 'low', $1) ON CONFLICT (agent_id) DO NOTHING",
            &[&agent_id],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, $2, $3, 'sys') ON CONFLICT (conversation_id) DO NOTHING",
            &[&conv, &agent_id, &conv_kind],
        )
        .await
        .unwrap();
    let turn = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO talk.turns (turn_id, conversation_id, agent_id, state, model, reasoning_effort)
             VALUES ($1, $2, $3, $4, 'm', 'low')",
            &[&turn, &conv, &agent_id, &turn_state],
        )
        .await
        .unwrap();
    let native = serde_json::json!({"input": {"parts": parts}});
    let conv_text = conv.to_string();
    owner
        .query_one(
            "INSERT INTO talk.messages (uid, source, conversation_id, turn_id, agent_id, role, speaker, grade, scope, content, content_sha256, native, ts)
             VALUES ($1, 'agent', $2, $3, $4, 'user', 'owner', 'owner', 'agent', 'content', 'sha', $5, $6::text::timestamptz)
             RETURNING message_id",
            &[&uid, &conv_text, &turn, &agent_id, &native, &ts],
        )
        .await
        .unwrap()
        .get(0)
}

#[tokio::test]
async fn style_lines_enforce_rls_direct_dml_block_and_own_text_source() {
    let (db, owner) = open_owner("style_lines_rls").await;
    let (a, b) = (agent(&db, "a").await, agent(&db, "b").await);
    let conv = Uuid::new_v4();
    let pasted_only = serde_json::json!([{"type": "pasted", "text": "Keep it short."}]);
    let own_text = serde_json::json!([{"type": "text", "text": "Keep it short."}]);
    seed_msg(
        &owner,
        "a",
        conv,
        ("app", "complete"),
        "a:pasted",
        pasted_only,
        "2026-12-01T10:00:00Z",
    )
    .await;
    seed_msg(
        &owner,
        "a",
        conv,
        ("app", "complete"),
        "a:own",
        own_text,
        "2026-12-01T10:05:00Z",
    )
    .await;

    let pasted_err = a
        .query_one(
            "SELECT * FROM memory.record_style_evidence(
                'owner', 'said', 'Keep it short.', NULL, 'goal_running', 'any', 'any',
                $1, 'a:pasted', NULL, 1::smallint, '2026-12-01'::date, '2026-12-01T10:00:00Z'::timestamptz
            )",
            &[&conv],
        )
        .await;
    assert_eq!(err_code(pasted_err), SqlState::CHECK_VIOLATION);

    let reword_err = a
        .query_one(
            "SELECT * FROM memory.record_style_evidence(
                'owner', 'said', 'Be concise.', NULL, 'goal_running', 'any', 'any',
                $1, 'a:own', NULL, 1::smallint, '2026-12-01'::date, '2026-12-01T10:05:00Z'::timestamptz
            )",
            &[&conv],
        )
        .await;
    assert_eq!(err_code(reword_err), SqlState::CHECK_VIOLATION);

    let (style_id, status, convs, days): (Uuid, String, i32, i32) = r4(
        &a,
        "SELECT style_id, status, support_conversations, support_days
         FROM memory.record_style_evidence(
             'owner', 'said', 'Keep it short.', NULL, 'goal_running', 'any', 'any',
             $1, 'a:own', NULL, 1::smallint, '2026-12-01'::date, '2026-12-01T10:05:00Z'::timestamptz
         )",
        &[&conv],
    )
    .await;
    assert_eq!(status, "candidate");
    assert_eq!((convs, days), (1, 1));
    assert_eq!(
        one::<String>(
            &a,
            "SELECT page_slug FROM memory.style_lines WHERE style_id = $1",
            &[&style_id]
        )
        .await,
        "person:owner@a"
    );
    assert_eq!(
        count_of(&b, "SELECT count(*) FROM memory.style_lines", &[]).await,
        0
    );
    refused! {
        &a, SqlState::INSUFFICIENT_PRIVILEGE =>
            "INSERT INTO memory.style_lines (agent_id, page_slug, kind, statement, statement_hash) VALUES ('a', 'person:owner@a', 'said', 'x', 'h')";
            "UPDATE memory.style_lines SET status = 'adopted'";
            "DELETE FROM memory.style_lines";
            "DELETE FROM memory.style_evidence";
            "DELETE FROM memory.style_events";
    }
    // Style corrections fit memory.corrections with about = 'style'.
    run(
        &a,
        "INSERT INTO memory.corrections (correction_id, agent_id, conversation_id, message_uid, said, about, reason)
         VALUES ($1, public.lina_current_agent(), $2, 'a:own', 'Keep it short.', 'style', 'too long')",
        &[&Uuid::new_v4(), &conv],
    )
    .await;
    assert_eq!(
        count_of(
            &a,
            "SELECT count(*) FROM memory.corrections WHERE about = 'style' AND reason = 'too long'",
            &[],
        )
        .await,
        1
    );
}

#[tokio::test]
async fn style_gate_requires_three_conversations_two_days_and_permanent_forget_spares_tastes() {
    let (db, owner) = open_owner("style_lines_gate").await;
    let a = agent(&db, "a").await;
    owner
        .execute(
            "INSERT INTO world.agents (agent_id, model, reasoning_effort, display_name)
             VALUES ('a', 'm', 'low', 'Alpha') ON CONFLICT (agent_id) DO NOTHING",
            &[],
        )
        .await
        .unwrap();
    // Plant an adopted taste so we prove forgetting a style line never touches world.tastes.
    let (c1, c2, c3, c4) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let m1 = seed_msg(
        &owner,
        "a",
        c1,
        ("app", "complete"),
        "a:m1",
        serde_json::json!([{"type": "text", "text": "Keep it short."}]),
        "2026-12-01T09:00:00Z",
    )
    .await;
    seed_msg(
        &owner,
        "a",
        c2,
        ("goal", "complete"),
        "a:m2",
        serde_json::json!([{"type": "text", "text": "Keep it short."}]),
        "2026-12-01T15:00:00Z",
    )
    .await;
    seed_msg(
        &owner,
        "a",
        c3,
        ("goal", "complete"),
        "a:m3",
        serde_json::json!([{"type": "text", "text": "Keep it short."}]),
        "2026-12-02T09:00:00Z",
    )
    .await;
    let order_msg = seed_msg(
        &owner,
        "a",
        c4,
        ("goal", "running"),
        "a:m4",
        serde_json::json!([{"type": "text", "text": "Forget that style line."}]),
        "2026-12-03T09:00:00Z",
    )
    .await;

    // Seed one taste row directly for agent 'a' to confirm style forget leaves it intact.
    owner
        .execute(
            "INSERT INTO world.tastes (agent_id, target_kind, label, label_hash, valence, strength, origin, status, first_seen)
             VALUES ('a', 'topic', 'watercolor', 'h-water', 'like', 0.5, 'exposure', 'active', '2026-12-01'::date)",
            &[],
        )
        .await
        .unwrap();

    // 1st conversation -> candidate
    let (style_id, st1): (Uuid, String) = r2(
        &a,
        "SELECT style_id, status FROM memory.record_style_evidence(
            'owner', 'said', 'Keep it short.', NULL, 'goal_running', 'any', 'any',
            $1, 'a:m1', NULL, 1::smallint, '2026-12-01'::date, '2026-12-01T09:00:00Z'::timestamptz
        )",
        &[&c1],
    )
    .await;
    assert_eq!(st1, "candidate");

    // 2nd conversation same day -> still candidate
    let st2: String = one(
        &a,
        "SELECT status FROM memory.record_style_evidence(
            'owner', 'said', 'Keep it short.', NULL, 'goal_running', 'any', 'any',
            $1, 'a:m2', NULL, 1::smallint, '2026-12-01'::date, '2026-12-01T15:00:00Z'::timestamptz
        )",
        &[&c2],
    )
    .await;
    assert_eq!(st2, "candidate");

    // 3rd conversation next day -> adopted!
    let st3: String = one(
        &a,
        "SELECT status FROM memory.record_style_evidence(
            'owner', 'said', 'Keep it short.', NULL, 'goal_running', 'any', 'any',
            $1, 'a:m3', NULL, 1::smallint, '2026-12-02'::date, '2026-12-02T09:00:00Z'::timestamptz
        )",
        &[&c3],
    )
    .await;
    assert_eq!(st3, "adopted");

    // Source message withdrawal drops surviving evidence below gate -> demotes to candidate.
    owner
        .execute(
            "UPDATE talk.messages SET forgotten_at = '2026-12-02T12:00:00Z'::timestamptz WHERE message_id = $1",
            &[&m1],
        )
        .await
        .unwrap();
    assert_eq!(
        one::<String>(
            &a,
            "SELECT status FROM memory.style_lines WHERE style_id = $1",
            &[&style_id],
        )
        .await,
        "candidate"
    );

    // Forget permanently via memory.forget_style -> refuses future re-proposal and spares world.tastes.
    let outcome: String = one(
        &a,
        "SELECT memory.forget_style($1, $2, 'owner')",
        &[&style_id, &order_msg],
    )
    .await;
    assert_eq!(outcome, "forgotten");
    assert_eq!(
        one::<String>(
            &a,
            "SELECT status FROM memory.style_lines WHERE style_id = $1",
            &[&style_id],
        )
        .await,
        "forgotten"
    );
    assert_eq!(
        count_of(
            &owner,
            "SELECT count(*) FROM memory.forgotten WHERE kind = 'style' AND target_key = $1",
            &[&format!("style:{style_id}")],
        )
        .await,
        1
    );
    let reproposed: String = one(
        &a,
        "SELECT status FROM memory.record_style_evidence(
            'owner', 'said', 'Keep it short.', NULL, 'goal_running', 'any', 'any',
            $1, 'a:m2', NULL, 1::smallint, '2026-12-04'::date, '2026-12-04T09:00:00Z'::timestamptz
        )",
        &[&c2],
    )
    .await;
    assert_eq!(reproposed, "forgotten");
    assert_eq!(
        count_of(
            &owner,
            "SELECT count(*) FROM world.tastes WHERE agent_id = 'a' AND label = 'watercolor' AND status = 'active'",
            &[],
        )
        .await,
        1
    );
}
