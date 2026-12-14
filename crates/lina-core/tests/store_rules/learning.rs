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
    let (db, owner) = open_owner("learning_goal_end_trigger").await;
    exec(
        &owner,
        "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test')",
    )
    .await;

    let end_goal = async |title: &str, area: &str, sha: &str| {
        let conv = uuid::Uuid::new_v4();
        let goal = uuid::Uuid::new_v4();
        let turn = uuid::Uuid::new_v4();
        let uid = format!("msg-{goal}");
        run(
            &owner,
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'alpha', 'goal', 'Goal prompt')",
            &[&conv],
        )
        .await;
        run(
            &owner,
            "INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, area)
             VALUES ($1, 'alpha', $2, $3, 'Do work', $4)",
            &[&goal, &conv, &title, &area],
        )
        .await;
        run(
            &owner,
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, 'alpha', $2, 'complete', 'test', 'medium')",
            &[&turn, &conv],
        )
        .await;
        let msg_id: i64 = one(
            &owner,
            "INSERT INTO talk.messages (uid, source, agent_id, role, content, content_sha256, turn_id)
             VALUES ($1, 'agent', 'alpha', 'tool', 'body', $2, $3) RETURNING message_id",
            &[&uid, &sha, &turn],
        )
        .await;
        run(
            &owner,
            "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
             VALUES ('alpha', $1, $2, 'file', $3, $4, 4, 'body')",
            &[&turn, &msg_id, &title, &sha],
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

    // 1 session -> no review queued.
    end_goal("Goal 1", "billing", &sha_a).await;
    check! {
        count_of(&owner, "SELECT count(*) FROM learning.evidence", &[]).await => 1;
        count_of(&owner, "SELECT count(*) FROM learning.review_queue", &[]).await => 0;
    }

    // 2nd session citing the exact same source -> still not independent.
    end_goal("Goal 2", "shipping", &sha_a).await;
    check! {
        count_of(&owner, "SELECT count(*) FROM learning.evidence", &[]).await => 2;
        count_of(&owner, "SELECT count(*) FROM learning.review_queue", &[]).await => 0;
    }

    // 3rd session with a distinct source but overlapping subject ('billing') -> still not independent.
    end_goal("Goal 3", "billing", &sha_b).await;
    check! {
        count_of(&owner, "SELECT count(*) FROM learning.evidence", &[]).await => 3;
        count_of(&owner, "SELECT count(*) FROM learning.review_queue", &[]).await => 0;
    }

    // 4th session with a distinct source AND non-overlapping subject -> queues 1 review.
    end_goal("Goal 4", "onboarding", &sha_c).await;
    check! {
        count_of(&owner, "SELECT count(*) FROM learning.evidence", &[]).await => 4;
        count_of(&owner, "SELECT count(*) FROM learning.review_queue WHERE settled_at IS NULL", &[]).await => 1;
    }
}
