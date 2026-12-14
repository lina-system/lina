//! Grants, row-level security, immutability, and goal-end trigger for `learning.*` (lina#154).

use tokio_postgres::error::SqlState;

use crate::*;

#[tokio::test]
async fn learning_tables_keep_agents_isolated_and_lock_shown_evidence() {
    let (db, owner) = open_owner("learning_rls_and_locks").await;
    exec(
        &owner,
        "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test'), ('beta', 'test')",
    )
    .await;

    let alpha = agent(&db, "alpha").await;
    let beta = agent(&db, "beta").await;

    let ev_id: i64 = one(
        &alpha,
        "INSERT INTO learning.evidence (kind, event_key, session_id, sources, subjects, summary)
         VALUES ('page_change', 'k1', 'sess-1', ARRAY['source:file:aaa'], ARRAY['org:acme'], 'Acme fact')
         RETURNING evidence_id",
        &[],
    )
    .await;
    let rev_id: uuid::Uuid = one(
        &alpha,
        "INSERT INTO learning.reviews (status, reason_code, evidence, rationale, reached_model)
         VALUES ('deferred', 'no_reusable_pattern', '[]'::jsonb, 'nothing reusable', true)
         RETURNING review_id",
        &[],
    )
    .await;
    let rev2_id: uuid::Uuid = one(
        &alpha,
        "INSERT INTO learning.reviews (status, reason_code, evidence, rationale, reached_model)
         VALUES ('kept', 'pattern_kept', '[]'::jsonb, 'kept check', true)
         RETURNING review_id",
        &[],
    )
    .await;

    run(
        &alpha,
        "UPDATE learning.evidence SET shown_in_review_id = $1 WHERE evidence_id = $2",
        &[&rev_id, &ev_id],
    )
    .await;

    // Cross-agent isolation via RLS.
    check! {
        count_of(&beta, "SELECT count(*) FROM learning.evidence", &[]).await => 0;
        count_of(&beta, "SELECT count(*) FROM learning.reviews", &[]).await => 0;
        count_of(&beta, "SELECT count(*) FROM learning.review_queue", &[]).await => 0;
    }

    // Reviews are append-only; shown evidence cannot be reassigned or un-shown.
    refused! { &alpha, SqlState::INSUFFICIENT_PRIVILEGE =>
        "UPDATE learning.reviews SET rationale = 'tampered'";
        "DELETE FROM learning.reviews";
        "DELETE FROM learning.evidence";
    }
    errs! {
        alpha.execute("UPDATE learning.evidence SET shown_in_review_id = $1 WHERE evidence_id = $2", &[&rev2_id, &ev_id]).await => SqlState::CHECK_VIOLATION;
        alpha.execute("UPDATE learning.evidence SET shown_in_review_id = NULL WHERE evidence_id = $1", &[&ev_id]).await => SqlState::CHECK_VIOLATION;
        alpha.execute("INSERT INTO learning.reviews (status, reason_code) VALUES ('unknown', 'x')", &[]).await => SqlState::CHECK_VIOLATION;
        alpha.execute("INSERT INTO learning.reviews (status, reason_code) VALUES ('deferred', '   ')", &[]).await => SqlState::CHECK_VIOLATION;
    }
}

#[tokio::test]
async fn goal_end_trigger_queues_review_only_after_two_independent_sessions() {
    let (_db, owner) = open_owner("learning_goal_end_trigger").await;
    exec(
        &owner,
        "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test'), ('beta', 'test')",
    )
    .await;

    let end_goal = async |who: &str, title: &str, area: &str, sha: &str| {
        let conv = uuid::Uuid::new_v4();
        let goal = uuid::Uuid::new_v4();
        let turn = uuid::Uuid::new_v4();
        let uid = format!("msg-{goal}");
        run(
            &owner,
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, $2, 'goal', 'Goal prompt')",
            &[&conv, &who],
        )
        .await;
        run(
            &owner,
            "INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, area)
             VALUES ($1, $2, $3, $4, 'Do work', $5)",
            &[&goal, &who, &conv, &title, &area],
        )
        .await;
        run(
            &owner,
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, $2, $3, 'complete', 'test', 'medium')",
            &[&turn, &who, &conv],
        )
        .await;
        let msg_id: i64 = one(
            &owner,
            "INSERT INTO talk.messages (uid, source, agent_id, role, content, content_sha256, turn_id)
             VALUES ($1, 'agent', $2, 'tool', 'body', $3, $4) RETURNING message_id",
            &[&uid, &who, &sha, &turn],
        )
        .await;
        run(
            &owner,
            "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
             VALUES ($1, $2, $3, 'file', $4, $5, 4, 'body')",
            &[&who, &turn, &msg_id, &title, &sha],
        )
        .await;
        run(
            &owner,
            "UPDATE goals.goals SET state = 'done', state_at = now() WHERE goal_id = $1",
            &[&goal],
        )
        .await;
    };

    let sha_a = "a".repeat(64);
    let sha_b = "b".repeat(64);
    let sha_c = "c".repeat(64);

    // Agent alpha: 1 session -> no review queued; 2nd session with overlapping subject -> still 0;
    // 3rd session with distinct source and non-overlapping subject -> queues 1 review.
    end_goal("alpha", "Goal 1", "billing", &sha_a).await;
    check! {
        count_of(&owner, "SELECT count(*) FROM learning.evidence WHERE agent_id = 'alpha'", &[]).await => 1;
        count_of(&owner, "SELECT count(*) FROM learning.review_queue WHERE agent_id = 'alpha'", &[]).await => 0;
    }

    end_goal("alpha", "Goal 2", "billing", &sha_b).await;
    check! {
        count_of(&owner, "SELECT count(*) FROM learning.evidence WHERE agent_id = 'alpha'", &[]).await => 2;
        count_of(&owner, "SELECT count(*) FROM learning.review_queue WHERE agent_id = 'alpha'", &[]).await => 0;
    }

    end_goal("alpha", "Goal 3", "onboarding", &sha_c).await;
    check! {
        count_of(&owner, "SELECT count(*) FROM learning.evidence WHERE agent_id = 'alpha'", &[]).await => 3;
        count_of(&owner, "SELECT count(*) FROM learning.review_queue WHERE agent_id = 'alpha' AND settled_at IS NULL", &[]).await => 1;
    }

    // Agent beta: 2 sessions on non-overlapping subjects citing the exact same source -> still 0;
    // 3rd session with a distinct source -> queues 1 review.
    end_goal("beta", "Goal B1", "billing", &sha_a).await;
    end_goal("beta", "Goal B2", "shipping", &sha_a).await;
    check! {
        count_of(&owner, "SELECT count(*) FROM learning.evidence WHERE agent_id = 'beta'", &[]).await => 2;
        count_of(&owner, "SELECT count(*) FROM learning.review_queue WHERE agent_id = 'beta'", &[]).await => 0;
    }

    end_goal("beta", "Goal B3", "onboarding", &sha_b).await;
    check! {
        count_of(&owner, "SELECT count(*) FROM learning.evidence WHERE agent_id = 'beta'", &[]).await => 3;
        count_of(&owner, "SELECT count(*) FROM learning.review_queue WHERE agent_id = 'beta' AND settled_at IS NULL", &[]).await => 1;
    }
}
