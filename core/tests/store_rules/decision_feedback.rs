//! Feedback on a goal's decisions (lina#1684): one row for each message and decision, which the app adds and never
//! changes, seen and added only in the owner's conversations, and gone with the message it came from.

use tokio_postgres::error::SqlState;

use crate::*;

const SETUP: &str = "INSERT INTO world.agents (agent_id, model) VALUES ('a', 'test-model');
    INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
        VALUES ('00000000-0000-0000-0000-000000000ca1', 'a', 'goal', 'Goal prompt.');
    INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
        VALUES ('00000000-0000-0000-0000-0000000007a1', 'a', '00000000-0000-0000-0000-000000000ca1', 'running', 'm', 'medium');
    INSERT INTO talk.messages (uid, source, agent_id, role, speaker, content, content_sha256, conversation_id, turn_id)
        SELECT uid, 'agent', 'a', 'user', 'owner', 'words', 'x', '00000000-0000-0000-0000-000000000ca1', '00000000-0000-0000-0000-0000000007a1'
        FROM unnest(ARRAY['first', 'second', 'order']) AS uid;
    INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction)
        VALUES ('00000000-0000-0000-0000-000000000da1', 'a', '00000000-0000-0000-0000-000000000ca1', 'Paint', 'Paint it');
    INSERT INTO goals.decisions (goal_id, agent, sentence, origin)
        VALUES ('00000000-0000-0000-0000-000000000da1', 'a', 'Blue.', 'agent');";
const ADD: &str = "INSERT INTO goals.decision_feedback (message_uid, decision_id, goal_id, finished_at)
    SELECT uid, decision_id, goal_id, now() FROM goals.decisions, unnest(ARRAY['first', 'second']) AS uid";
const KEPT: &str = "SELECT message_uid FROM goals.decision_feedback ORDER BY message_uid";

#[tokio::test]
async fn feedback_is_kept_once_unchanged_and_leaves_with_its_message() {
    let (db, owner) = open_owner("decision_feedback_rules").await;
    exec(&owner, SETUP).await;
    let a = agent(&db, "a").await;
    exec(&a, ADD).await;
    refused! { &a, SqlState::UNIQUE_VIOLATION => ADD; }
    refused! { &a, SqlState::INSUFFICIENT_PRIVILEGE =>
        "UPDATE goals.decision_feedback SET finished_at = now()";
        "DELETE FROM goals.decision_feedback";
        "SELECT goals.withdraw_decision_feedback('first')";
    }
    let other = agent(&db, "a").await;
    exec(
        &other,
        "SELECT set_config('lina.holder', 'roster:99', false)",
    )
    .await;
    assert_eq!(query_strs(&other, KEPT).await, Vec::<String>::new());
    refused! { &other, SqlState::INSUFFICIENT_PRIVILEGE =>
        "INSERT INTO goals.decision_feedback (message_uid, decision_id, goal_id, finished_at)
            VALUES ('order', 1, '00000000-0000-0000-0000-000000000da1', now())";
    }
    assert_eq!(query_strs(&a, KEPT).await, ["first", "second"]);

    let forget = "SELECT outcome FROM talk.forget_message('first', (SELECT message_id FROM talk.messages WHERE uid = 'order'), 'owner')";
    assert_eq!(query_strs(&a, forget).await, ["forgotten"]);
    assert_eq!(query_strs(&a, KEPT).await, ["second"]);
    exec(&owner, "DELETE FROM talk.messages WHERE uid = 'second'").await;
    assert_eq!(query_strs(&a, KEPT).await, Vec::<String>::new());
}
