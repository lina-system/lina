use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::*;

async fn seed_queued(o: &tokio_postgres::Client, agent_id: &str, uid: &str) -> (Uuid, Uuid) {
    run(
        o,
        "INSERT INTO world.agents (agent_id) VALUES ($1) ON CONFLICT DO NOTHING",
        &[&agent_id],
    )
    .await;
    let conv: Uuid = one(
        o,
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
         VALUES ($1, $2, 'app', 'sys')
         ON CONFLICT (agent_id, holder) WHERE kind = 'app' DO UPDATE SET system_prompt = EXCLUDED.system_prompt
         RETURNING conversation_id",
        &[&Uuid::new_v4(), &agent_id],
    )
    .await;
    let turn = Uuid::new_v4();
    run(
        o,
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, $2, $3, 'queued', 'm', 'medium')",
        &[&turn, &agent_id, &conv],
    )
    .await;
    let conv_s = conv.to_string();
    run(
        o,
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, scope, content, content_sha256, ts)
         VALUES ($1, 'agent', $2, $3, $3, $4, 'user', 'owner', 'agent', '[LINA app]\n\nhello', 'sha', now())",
        &[&uid, &agent_id, &conv_s, &turn],
    )
    .await;
    (conv, turn)
}

#[tokio::test]
async fn queued_edits_enforce_rls_single_active_hold_and_finished_timestamp() {
    let (db, o) = open_owner("store_rules_queued_edits").await;
    let (conv_a, turn_a) = seed_queued(&o, "alpha", "agent:alpha:q1").await;
    let (_, _) = seed_queued(&o, "beta", "agent:beta:q1").await;

    let rls_sql = "SELECT c.relrowsecurity, c.relforcerowsecurity
        FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
        JOIN pg_policy p ON p.polrelid = c.oid AND p.polname = 'lina_agent_rows'
        WHERE n.nspname = 'talk' AND c.relname = 'queued_edits'";
    check! {
        q2::<bool, bool>(&o, rls_sql, &[]).await => [(true, true)];
    }

    let alpha = agent(&db, "alpha").await;
    let beta = agent(&db, "beta").await;
    let insert = "INSERT INTO talk.queued_edits (edit_id, agent_id, conversation_id, turn_id, message_uid, state)
        VALUES ($1, $2, $3, $4, $5, 'held')";
    run(
        &alpha,
        insert,
        &[&"edit-1", &"alpha", &conv_a, &turn_a, &"agent:alpha:q1"],
    )
    .await;

    // A second active hold on the same turn is rejected by the partial unique index.
    assert_eq!(
        err_code(
            alpha
                .execute(
                    insert,
                    &[&"edit-2", &"alpha", &conv_a, &turn_a, &"agent:alpha:q1"],
                )
                .await,
        ),
        SqlState::UNIQUE_VIOLATION
    );
    // finished_at CHECK: held rows must not have finished_at, finished rows must have it.
    assert_eq!(
        err_code(
            alpha
                .execute(
                    "UPDATE talk.queued_edits SET state = 'cancelled' WHERE edit_id = 'edit-1'",
                    &[],
                )
                .await,
        ),
        SqlState::CHECK_VIOLATION
    );
    // Cross-agent isolation: beta cannot see alpha's row or insert with alpha's agent_id.
    check! {
        query_strs(&beta, "SELECT edit_id FROM talk.queued_edits").await.is_empty() => true;
    }
    assert_eq!(
        err_code(
            beta.execute(
                insert,
                &[&"edit-3", &"alpha", &conv_a, &turn_a, &"agent:alpha:q1"],
            )
            .await,
        ),
        SqlState::INSUFFICIENT_PRIVILEGE
    );
    // Cancelling releases the partial unique index so a new edit hold can be created.
    run(
        &alpha,
        "UPDATE talk.queued_edits SET state = 'cancelled', finished_at = clock_timestamp() WHERE edit_id = 'edit-1'",
        &[],
    )
    .await;
    run(
        &alpha,
        insert,
        &[&"edit-2", &"alpha", &conv_a, &turn_a, &"agent:alpha:q1"],
    )
    .await;
}

#[tokio::test]
async fn talk_messages_trigger_emits_events_on_content_update_forget_and_delete() {
    let (db, o) = open_owner("store_rules_talk_msg_events").await;
    let _ = seed_queued(&o, "alpha", "agent:alpha:ev1").await;
    let alpha = agent(&db, "alpha").await;

    let before: i64 = one(&o, "SELECT coalesce(max(seq), 0) FROM public.events", &[]).await;
    // Unrelated metadata update (native) must not emit an event.
    run(
        &alpha,
        "UPDATE talk.messages SET native = '{\"note\": true}'::jsonb WHERE uid = 'agent:alpha:ev1'",
        &[],
    )
    .await;
    let after_meta: i64 = one(
        &o,
        "SELECT count(*) FROM public.events WHERE seq > $1",
        &[&before],
    )
    .await;
    assert_eq!(after_meta, 0);

    // Content update emits ('talk', 'message', 'alpha').
    run(
        &alpha,
        "UPDATE talk.messages SET content = '[LINA app]\n\nupdated' WHERE uid = 'agent:alpha:ev1'",
        &[],
    )
    .await;
    let after_content: Vec<(String, String, String)> = q3(
        &o,
        "SELECT source, kind, id FROM public.events WHERE seq > $1 ORDER BY seq",
        &[&before],
    )
    .await;
    assert_eq!(
        after_content,
        [("talk".into(), "message".into(), "alpha".into())]
    );

    // Forgetting emits another event.
    let seq_forget: i64 = one(&o, "SELECT coalesce(max(seq), 0) FROM public.events", &[]).await;
    run(
        &alpha,
        "UPDATE talk.messages SET forgotten_at = now(), content = '' WHERE uid = 'agent:alpha:ev1'",
        &[],
    )
    .await;
    let after_forget: Vec<(String, String, String)> = q3(
        &o,
        "SELECT source, kind, id FROM public.events WHERE seq > $1 ORDER BY seq",
        &[&seq_forget],
    )
    .await;
    assert_eq!(
        after_forget,
        [("talk".into(), "message".into(), "alpha".into())]
    );

    // Delete emits another event.
    let seq_del: i64 = one(&o, "SELECT coalesce(max(seq), 0) FROM public.events", &[]).await;
    run(
        &alpha,
        "DELETE FROM talk.messages WHERE uid = 'agent:alpha:ev1'",
        &[],
    )
    .await;
    let after_del: Vec<(String, String, String)> = q3(
        &o,
        "SELECT source, kind, id FROM public.events WHERE seq > $1 ORDER BY seq",
        &[&seq_del],
    )
    .await;
    assert_eq!(
        after_del,
        [("talk".into(), "message".into(), "alpha".into())]
    );
    let _ = db;
}
