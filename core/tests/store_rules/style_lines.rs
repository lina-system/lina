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

    let (style_id, status, episodes, days): (Uuid, String, i32, i32) = r4(
        &a,
        "SELECT style_id, status, support_episodes, support_days
         FROM memory.record_style_evidence(
             'owner', 'said', 'Keep it short.', NULL, 'goal_running', 'any', 'any',
             $1, 'a:own', NULL, 1::smallint, '2026-12-01'::date, '2026-12-01T10:05:00Z'::timestamptz
         )",
        &[&conv],
    )
    .await;
    assert_eq!(status, "candidate");
    assert_eq!((episodes, days), (1, 1));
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
async fn style_gate_adopts_across_idle_episodes_in_one_app_chat_and_spares_tastes() {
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
    // Single persistent app conversation (respecting conversations_one_app).
    let app_conv = Uuid::new_v4();
    let order_conv = Uuid::new_v4();
    let m1 = seed_msg(
        &owner,
        "a",
        app_conv,
        ("app", "complete"),
        "a:m1",
        serde_json::json!([{"type": "text", "text": "Keep it short."}]),
        "2026-12-01T09:00:00Z",
    )
    .await;
    // Only 5 minutes later -> same episode!
    seed_msg(
        &owner,
        "a",
        app_conv,
        ("app", "complete"),
        "a:m1b",
        serde_json::json!([{"type": "text", "text": "Keep it short."}]),
        "2026-12-01T09:05:00Z",
    )
    .await;
    // 2 hours later, same day -> episode 2, still day 1.
    seed_msg(
        &owner,
        "a",
        app_conv,
        ("app", "complete"),
        "a:m2",
        serde_json::json!([{"type": "text", "text": "Keep it short."}]),
        "2026-12-01T11:30:00Z",
    )
    .await;
    // 3 hours later, same day -> episode 3, still day 1 (needs 2+ distinct days).
    seed_msg(
        &owner,
        "a",
        app_conv,
        ("app", "complete"),
        "a:m2b",
        serde_json::json!([{"type": "text", "text": "Keep it short."}]),
        "2026-12-01T15:00:00Z",
    )
    .await;
    // Next day -> episode 4, day 2 -> adopts!
    seed_msg(
        &owner,
        "a",
        app_conv,
        ("app", "complete"),
        "a:m3",
        serde_json::json!([{"type": "text", "text": "Keep it short."}]),
        "2026-12-02T09:00:00Z",
    )
    .await;
    let order_msg = seed_msg(
        &owner,
        "a",
        order_conv,
        ("goal", "running"),
        "a:m4",
        serde_json::json!([{"type": "text", "text": "Forget that style line."}]),
        "2026-12-03T09:00:00Z",
    )
    .await;
    let rb_conv = Uuid::new_v4();
    seed_msg(
        &owner,
        "a",
        rb_conv,
        ("goal", "complete"),
        "a:m5",
        serde_json::json!([{"type": "text", "text": "long reply"}]),
        "2026-12-04T09:00:00Z",
    )
    .await;

    // Seed one taste row directly for agent 'a' to confirm style forget leaves it intact.
    owner
        .execute(
            "INSERT INTO memory.tastes (agent_id, target_kind, label, label_hash, valence, strength, origin, status, first_seen)
             VALUES ('a', 'topic', 'watercolor', 'h-water', 'like', 0.5, 'exposure', 'active', '2026-12-01'::date)",
            &[],
        )
        .await
        .unwrap();

    // Exercise the Rust SQL wrappers directly so parameter bindings are verified on real Postgres.
    let store = lina_core::store::Store::connect(&db.app_dsn(), 4)
        .await
        .unwrap();
    let alpha = lina_core::store::AgentId::new("a");
    let ctx = lina_core::memory::style::StyleContext {
        goal: lina_core::memory::style::GoalContext::GoalRunning,
        time: lina_core::memory::style::TimeContext::Any,
        state: lina_core::memory::style::StateContext::Any,
    };
    let style_id = store
        .scoped(&alpha, async |tx| {
            let r1 = lina_core::memory::style::record_said_evidence(
                tx,
                "owner",
                app_conv,
                "a:m1",
                "Keep it short.",
                ctx,
                None,
                1,
                Some("2026-12-01"),
                Some("2026-12-01T09:00:00Z"),
            )
            .await?;
            assert_eq!(r1.status, lina_core::memory::style::StyleStatus::Candidate);
            assert_eq!((r1.support_episodes, r1.support_days), (1, 1));

            // 5 minutes later in same episode -> still 1 episode, 1 day.
            let r1b = lina_core::memory::style::record_said_evidence(
                tx,
                "owner",
                app_conv,
                "a:m1b",
                "Keep it short.",
                ctx,
                None,
                1,
                Some("2026-12-01"),
                Some("2026-12-01T09:05:00Z"),
            )
            .await?;
            assert_eq!(r1b.status, lina_core::memory::style::StyleStatus::Candidate);
            assert_eq!((r1b.support_episodes, r1b.support_days), (1, 1));

            // 2 hours later same day -> 2 episodes, 1 day -> still candidate.
            let r2 = lina_core::memory::style::record_said_evidence(
                tx,
                "owner",
                app_conv,
                "a:m2",
                "Keep it short.",
                ctx,
                None,
                1,
                Some("2026-12-01"),
                Some("2026-12-01T11:30:00Z"),
            )
            .await?;
            assert_eq!(r2.status, lina_core::memory::style::StyleStatus::Candidate);
            assert_eq!((r2.support_episodes, r2.support_days), (2, 1));

            // 3rd episode same day -> 3 episodes, 1 day -> still candidate.
            let r2b = lina_core::memory::style::record_said_evidence(
                tx,
                "owner",
                app_conv,
                "a:m2b",
                "Keep it short.",
                ctx,
                None,
                1,
                Some("2026-12-01"),
                Some("2026-12-01T15:00:00Z"),
            )
            .await?;
            assert_eq!(r2b.status, lina_core::memory::style::StyleStatus::Candidate);
            assert_eq!((r2b.support_episodes, r2b.support_days), (3, 1));

            // Next day -> 4 episodes, 2 days -> adopted!
            let r3 = lina_core::memory::style::record_said_evidence(
                tx,
                "owner",
                app_conv,
                "a:m3",
                "Keep it short.",
                ctx,
                None,
                1,
                Some("2026-12-02"),
                Some("2026-12-02T09:00:00Z"),
            )
            .await?;
            assert_eq!(r3.status, lina_core::memory::style::StyleStatus::Adopted);
            assert_eq!((r3.support_episodes, r3.support_days), (4, 2));

            // Also verify record_behavior_evidence parameter binding and 2-contrary-episode demotion.
            let rb1 = lina_core::memory::style::record_behavior_evidence(
                tx,
                "owner",
                app_conv,
                "a:m1",
                lina_core::memory::style::BehaviorCode::BriefReplies,
                ctx,
                1,
                Some("2026-12-01"),
                Some("2026-12-01T09:00:00Z"),
            )
            .await?;
            assert_eq!(rb1.status, lina_core::memory::style::StyleStatus::Candidate);
            lina_core::memory::style::record_behavior_evidence(
                tx,
                "owner",
                app_conv,
                "a:m2",
                lina_core::memory::style::BehaviorCode::BriefReplies,
                ctx,
                1,
                Some("2026-12-01"),
                Some("2026-12-01T11:30:00Z"),
            )
            .await?;
            let rb_adopted = lina_core::memory::style::record_behavior_evidence(
                tx,
                "owner",
                app_conv,
                "a:m3",
                lina_core::memory::style::BehaviorCode::BriefReplies,
                ctx,
                1,
                Some("2026-12-02"),
                Some("2026-12-02T09:00:00Z"),
            )
            .await?;
            assert_eq!(
                rb_adopted.status,
                lina_core::memory::style::StyleStatus::Adopted
            );
            // Two later contrary episodes (sign = -1) demote back to candidate.
            let c_ep1 = lina_core::memory::style::record_behavior_evidence(
                tx,
                "owner",
                order_conv,
                "a:m4",
                lina_core::memory::style::BehaviorCode::BriefReplies,
                ctx,
                -1,
                Some("2026-12-03"),
                Some("2026-12-03T09:00:00Z"),
            )
            .await?;
            assert_eq!(c_ep1.status, lina_core::memory::style::StyleStatus::Adopted);
            assert_eq!(c_ep1.contrary_episodes, 1);
            let c_ep2 = lina_core::memory::style::record_behavior_evidence(
                tx,
                "owner",
                rb_conv,
                "a:m5",
                lina_core::memory::style::BehaviorCode::BriefReplies,
                ctx,
                -1,
                Some("2026-12-04"),
                Some("2026-12-04T09:00:00Z"),
            )
            .await?;
            assert_eq!(
                c_ep2.status,
                lina_core::memory::style::StyleStatus::Candidate
            );
            assert_eq!(c_ep2.contrary_episodes, 2);

            Ok(r1.style_id)
        })
        .await
        .unwrap();

    // Forgetting source messages keeps the adopted line while another message still says it (lina#2572).
    owner
        .execute(
            "UPDATE talk.messages SET forgotten_at = '2026-12-02T12:00:00Z'::timestamptz WHERE message_id = $1",
            &[&m1],
        )
        .await
        .unwrap();
    // m2b and m3 remain: 2 episodes, below the adoption gate.
    owner
        .execute(
            "UPDATE talk.messages SET forgotten_at = '2026-12-02T12:05:00Z'::timestamptz
             WHERE uid IN ('a:m1b', 'a:m2')",
            &[],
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
        "adopted"
    );

    // Forget permanently via memory.forget_style -> refuses future re-proposal and spares memory.tastes.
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
            $1, 'a:m3', NULL, 1::smallint, '2026-12-04'::date, '2026-12-04T09:00:00Z'::timestamptz
        )",
        &[&app_conv],
    )
    .await;
    assert_eq!(reproposed, "forgotten");
    // Natural-phrase forget ("Forget fuller conversational replies") resolves a behavioral style's
    // fixed human-readable sentence without requiring internal behavior_code tokens.
    let bh_conv = Uuid::new_v4();
    let bh_turn = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'a', 'goal', 'sys')",
            &[&bh_conv],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO talk.turns (turn_id, conversation_id, agent_id, state, model, reasoning_effort)
             VALUES ($1, $2, 'a', 'running', 'm', 'low')",
            &[&bh_turn, &bh_conv],
        )
        .await
        .unwrap();
    let bh_text = "Forget fuller conversational replies";
    owner
        .execute(
            "INSERT INTO talk.messages (uid, source, conversation_id, turn_id, agent_id, role, speaker, grade, scope, content, content_sha256, native, ts)
             VALUES ('a:m6', 'agent', $1, $2, 'a', 'user', 'owner', 'owner', 'agent', $3, 'sha', $4, '2026-12-05T09:00:00Z'::timestamptz)",
            &[
                &bh_conv.to_string(),
                &bh_turn,
                &bh_text,
                &serde_json::json!({"input": {"parts": [{"type": "text", "text": bh_text}]}}),
            ],
        )
        .await
        .unwrap();
    let bh_id = store
        .scoped(&alpha, async |tx| {
            let rec = lina_core::memory::style::record_behavior_evidence(
                tx,
                "owner",
                bh_conv,
                "a:m6",
                lina_core::memory::style::BehaviorCode::DetailedReplies,
                ctx,
                1,
                Some("2026-12-05"),
                Some("2026-12-05T09:00:00Z"),
            )
            .await?;
            Ok(rec.style_id)
        })
        .await
        .unwrap();
    let bh_out = lina_core::memory::forget::run(
        &store,
        None,
        &alpha,
        bh_turn,
        &[lina_core::memory::forget::TargetRef::Style(bh_id)],
        lina_core::memory::forget::Scope::Item,
    )
    .await
    .unwrap();
    assert_eq!(bh_out.forgotten, vec![format!("style:{bh_id}")]);
    assert_eq!(
        count_of(
            &owner,
            "SELECT count(*) FROM memory.tastes WHERE agent_id = 'a' AND label = 'watercolor' AND status = 'active'",
            &[],
        )
        .await,
        1
    );
}

const BEHAVIOR: (&str, Option<&str>, Option<&str>) = ("behavior", None, Some("brief_replies"));
const SAID: (&str, Option<&str>, Option<&str>) = ("said", Some("Keep it short."), None);

/// The person says "Keep it short." to agent `a` in a conversation of its own.
async fn say(owner: &Client, uid: &str, ts: &str) -> Uuid {
    let conv = Uuid::new_v4();
    let parts = serde_json::json!([{"type": "text", "text": "Too long. Keep it short."}]);
    seed_msg(owner, "a", conv, ("goal", "complete"), uid, parts, ts).await;
    conv
}

/// Records message `uid` for or against a line, with the correction the `rule` tool keeps beside a spoken one.
async fn record(
    a: &Client,
    (kind, statement, code): (&str, Option<&str>, Option<&str>),
    (conv, uid): (Uuid, &str),
    sign: i16,
) -> (String, i32) {
    let correction: Option<Uuid> = match statement {
        Some(statement) => Some(
            one(
                a,
                "INSERT INTO memory.corrections (correction_id, agent_id, conversation_id, message_uid, said, about, detail, reason)
                 VALUES (gen_random_uuid(), public.lina_current_agent(), $1, $2, 'Too long. Keep it short.', 'style',
                         jsonb_build_object('statement', $3::text), 'Too long.')
                 ON CONFLICT (agent_id, message_uid) WHERE about = 'style'
                 DO UPDATE SET detail = memory.corrections.detail || excluded.detail
                 RETURNING correction_id",
                &[&conv, &uid, &statement],
            )
            .await,
        ),
        None => None,
    };
    r2(
        a,
        "SELECT status, support_episodes FROM memory.record_style_evidence(
             'owner', $1, $2, $3, 'any', 'any', 'any', $4, $5, $6, $7, NULL, NULL
         )",
        &[&kind, &statement, &code, &conv, &uid, &correction, &sign],
    )
    .await
}

/// Writes the person's request that `forget_message` needs, and returns its id.
async fn forget_order(owner: &Client) -> i64 {
    let parts = serde_json::json!([{"type": "text", "text": "Forget those messages."}]);
    let place = ("goal", "running");
    let conv = Uuid::new_v4();
    seed_msg(
        owner,
        "a",
        conv,
        place,
        "a:order",
        parts,
        "2026-12-20T09:00:00Z",
    )
    .await
}

async fn forget_messages(a: &Client, order: i64, uids: &[&str]) {
    for uid in uids {
        let outcome: String = one(
            a,
            "SELECT outcome FROM talk.forget_message($1, $2, 'owner')",
            &[uid, &order],
        )
        .await;
        assert_eq!(outcome, "forgotten", "{uid}");
    }
}

async fn line_status(a: &Client) -> Option<String> {
    q1(a, "SELECT status FROM memory.style_lines", &[])
        .await
        .pop()
}

#[tokio::test]
async fn forgetting_every_source_keeps_an_adopted_behavior_until_two_later_contrary_episodes() {
    let (db, owner) = open_owner("style_lines_kept_behavior").await;
    let a = agent(&db, "a").await;
    let order = forget_order(&owner).await;
    let days = [
        ("a:1", 1),
        ("a:2", 2),
        ("a:3", 3),
        ("a:4", 4),
        ("a:5", 5),
        ("a:6", 6),
    ];
    let mut conv = Vec::new();
    for (uid, day) in days {
        conv.push((
            say(&owner, uid, &format!("2026-12-0{day}T09:00:00Z")).await,
            uid,
        ));
    }
    for source in &conv[..3] {
        record(&a, BEHAVIOR, *source, 1).await;
    }
    assert_eq!(line_status(&a).await.as_deref(), Some("adopted"));

    forget_messages(&a, order, &["a:1", "a:2", "a:3"]).await;
    assert_eq!(line_status(&a).await.as_deref(), Some("adopted"));
    assert_eq!(
        count_of(&a, "SELECT count(*) FROM memory.style_evidence", &[]).await,
        0
    );

    // Later evidence recounts the line. One episode is below the adoption gate, and only contrary ones lower it.
    for (source, sign, status) in [(3, 1, "adopted"), (4, -1, "adopted"), (5, -1, "candidate")] {
        assert_eq!(record(&a, BEHAVIOR, conv[source], sign).await.0, status);
    }
}

#[tokio::test]
async fn a_spoken_line_goes_with_its_last_source_and_can_be_learned_again() {
    let (db, owner) = open_owner("style_lines_last_source").await;
    let a = agent(&db, "a").await;
    let order = forget_order(&owner).await;
    let store = lina_core::store::Store::connect(&db.app_dsn(), 2)
        .await
        .unwrap();
    let alpha = lina_core::store::AgentId::new("a");
    let first = say(&owner, "a:1", "2026-12-01T09:00:00Z").await;
    let second = say(&owner, "a:2", "2026-12-02T09:00:00Z").await;
    let third = say(&owner, "a:3", "2026-12-03T09:00:00Z").await;
    let contrary = say(&owner, "a:4", "2026-12-04T09:00:00Z").await;
    let again = say(&owner, "a:5", "2026-12-05T09:00:00Z").await;
    record(&a, SAID, (first, "a:1"), 1).await;
    record(&a, SAID, (second, "a:2"), 1).await;
    record(&a, SAID, (third, "a:3"), 1).await;
    record(&a, SAID, (contrary, "a:4"), -1).await;
    let block = store
        .scoped(&alpha, async |tx| {
            lina_core::memory::style::frozen_block(tx, "owner").await
        })
        .await
        .unwrap()
        .expect("an adopted line renders");

    forget_messages(&a, order, &["a:1", "a:2"]).await;
    assert_eq!(line_status(&a).await.as_deref(), Some("adopted"));
    assert_eq!(
        q1::<String>(
            &a,
            "SELECT message_uid FROM memory.corrections ORDER BY message_uid",
            &[]
        )
        .await,
        ["a:3", "a:4"],
        "the words of a forgotten message leave the corrections too"
    );

    // The message against the line is still there, but it does not hold the line up.
    forget_messages(&a, order, &["a:3"]).await;
    assert_eq!(line_status(&a).await, None);
    for rows in [
        "style_evidence",
        "style_events",
        "forgotten WHERE kind = 'style'",
    ] {
        let sql = format!("SELECT count(*) FROM memory.{rows}");
        assert_eq!(count_of(&owner, &sql, &[]).await, 0, "{rows}");
    }
    let fresh = store
        .scoped(&alpha, async |tx| {
            lina_core::memory::style::section_is_fresh(tx, "owner", &block).await
        })
        .await
        .unwrap();
    assert!(!fresh, "a stored prompt with the line is rendered again");

    let learned = record(&a, SAID, (again, "a:5"), 1).await;
    assert_eq!(learned, ("candidate".to_owned(), 1));
}

#[tokio::test]
async fn a_kept_spoken_line_takes_the_spelling_and_the_day_of_its_kept_sources() {
    const LINES: &str = "SELECT concat_ws(' | ', statement, status, last_evidenced_at::date)
         FROM memory.style_lines ORDER BY created_at";
    let (db, owner) = open_owner("style_lines_spelling").await;
    let a = agent(&db, "a").await;
    let order = forget_order(&owner).await;
    // The correction of a:2 holds its second sentence, the last one recorded, so it has no text for the first line.
    for (uid, day, sentences) in [
        ("a:1", 1, &["KEEP IT SHORT."][..]),
        ("a:2", 2, &["keep it short.", "Skip the greeting."]),
        ("a:3", 3, &["Keep it short."]),
        ("a:4", 4, &["Keep it SHORT."]),
    ] {
        let conv = Uuid::new_v4();
        let parts = serde_json::json!([{"type": "text", "text": sentences.join(" ")}]);
        let ts = format!("2026-12-0{day}T09:00:00Z");
        seed_msg(&owner, "a", conv, ("goal", "complete"), uid, parts, &ts).await;
        for sentence in sentences {
            record(&a, ("said", Some(sentence), None), (conv, uid), 1).await;
        }
    }
    let other = "Skip the greeting. | candidate | 2026-12-02";
    assert_eq!(
        q1::<String>(&a, LINES, &[]).await,
        ["KEEP IT SHORT. | adopted | 2026-12-04", other]
    );

    // a:3 and a:4 both have a text for the line: the earlier one gives the spelling, the later one the day.
    forget_messages(&a, order, &["a:1"]).await;
    assert_eq!(
        q1::<String>(&a, LINES, &[]).await,
        ["Keep it short. | adopted | 2026-12-04", other]
    );

    forget_messages(&a, order, &["a:4"]).await;
    assert_eq!(
        q1::<String>(&a, LINES, &[]).await,
        ["Keep it short. | adopted | 2026-12-03", other]
    );

    // Only a:2 is left. It says the sentence, but no record has its spelling, so the line keeps the text it has.
    forget_messages(&a, order, &["a:3"]).await;
    assert_eq!(
        q1::<String>(&a, LINES, &[]).await,
        ["Keep it short. | adopted | 2026-12-02", other]
    );
}

#[tokio::test]
async fn forgetting_a_contrary_message_does_not_adopt_a_candidate() {
    let (db, owner) = open_owner("style_lines_contrary").await;
    let a = agent(&db, "a").await;
    let order = forget_order(&owner).await;
    for (uid, day, sign) in [("a:1", 1, 1), ("a:2", 2, -1), ("a:3", 3, 1), ("a:4", 4, 1)] {
        let conv = say(&owner, uid, &format!("2026-12-0{day}T09:00:00Z")).await;
        record(&a, BEHAVIOR, (conv, uid), sign).await;
    }
    forget_messages(&a, order, &["a:2"]).await;
    assert_eq!(line_status(&a).await.as_deref(), Some("candidate"));
}

#[tokio::test]
async fn editing_a_source_message_withdraws_nothing() {
    let (db, owner) = open_owner("style_lines_edited").await;
    let a = agent(&db, "a").await;
    for (uid, day) in [("a:1", 1), ("a:2", 2), ("a:3", 3)] {
        let conv = say(&owner, uid, &format!("2026-12-0{day}T09:00:00Z")).await;
        record(&a, SAID, (conv, uid), 1).await;
    }
    run(
        &owner,
        "UPDATE talk.messages SET content = 'Take your time.',
             native = '{\"input\": {\"parts\": [{\"type\": \"text\", \"text\": \"Take your time.\"}]}}'
         WHERE uid = 'a:1'",
        &[],
    )
    .await;
    assert_eq!(line_status(&a).await.as_deref(), Some("adopted"));
    assert_eq!(
        count_of(&a, "SELECT count(*) FROM memory.style_evidence", &[]).await,
        3
    );
}

#[tokio::test]
async fn forgetting_earlier_session_keeps_later_episode_keys_distinct() {
    let (_db, owner) = open_owner("style_episode_key_stability").await;
    owner
        .execute(
            "INSERT INTO world.agents (agent_id, display_name) VALUES ('a', 'Alpha') ON CONFLICT DO NOTHING",
            &[],
        )
        .await
        .unwrap();
    let app_conv = Uuid::new_v4();
    let ma = seed_msg(
        &owner,
        "a",
        app_conv,
        ("app", "complete"),
        "a:ep_a",
        serde_json::json!([{"type": "text", "text": "Keep it short."}]),
        "2026-12-01T09:00:00Z",
    )
    .await;
    let mb = seed_msg(
        &owner,
        "a",
        app_conv,
        ("app", "complete"),
        "a:ep_b",
        serde_json::json!([{"type": "text", "text": "Keep it short."}]),
        "2026-12-01T12:00:00Z",
    )
    .await;
    let mc = seed_msg(
        &owner,
        "a",
        app_conv,
        ("app", "complete"),
        "a:ep_c",
        serde_json::json!([{"type": "text", "text": "Keep it short."}]),
        "2026-12-02T09:00:00Z",
    )
    .await;
    let key_b: String = owner
        .query_one(
            "SELECT episode_key FROM talk.lock_style_message_source('a', 'a:ep_b', $1)",
            &[&app_conv],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(key_b, format!("{app_conv}:{mb}"));
    // Forgetting session A must not shift session C onto session B's episode_key.
    owner
        .execute(
            "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
            &[&ma],
        )
        .await
        .unwrap();
    let key_c: String = owner
        .query_one(
            "SELECT episode_key FROM talk.lock_style_message_source('a', 'a:ep_c', $1)",
            &[&app_conv],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(key_c, format!("{app_conv}:{mc}"));
    assert_ne!(key_b, key_c);
}
