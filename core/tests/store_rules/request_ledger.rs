use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::*;

const SETUP: &str = "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
    INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
        VALUES ('00000000-0000-0000-0000-000000000c74', 'alpha', 'goal', 'Goal prompt.');
    INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction)
        VALUES ('00000000-0000-0000-0000-000000000d74', 'alpha', '00000000-0000-0000-0000-000000000c74', 'Ledger test', 'Check ledger');";

#[tokio::test]
async fn request_ledger_enforces_reasons_next_action_and_no_delete() {
    let (db, owner) = open_owner("request_ledger_rules").await;
    exec(&owner, SETUP).await;
    let alpha = agent(&db, "alpha").await;

    exec(
        &alpha,
        "INSERT INTO goals.request_ledger (ledger_id, request_key, agent, summary, state, next_action)
         VALUES ('00000000-0000-0000-0000-000000000e01', 'req-1', 'alpha', 'Ship report', 'open', 'plan goal');
         INSERT INTO goals.request_ledger_goals (ledger_id, goal_id)
         VALUES ('00000000-0000-0000-0000-000000000e01', '00000000-0000-0000-0000-000000000d74');
         INSERT INTO goals.goal_requests (request_id, goal_id, ledger_id, req_key, origin, summary, status, next_action)
         VALUES ('00000000-0000-0000-0000-000000000f01', '00000000-0000-0000-0000-000000000d74', '00000000-0000-0000-0000-000000000e01', 'report', 'initial', 'Write report', 'open', 'plan task');",
    )
    .await;

    refused! { &alpha, SqlState::UNIQUE_VIOLATION =>
        "INSERT INTO goals.request_ledger (request_key, agent, summary, state, next_action)
         VALUES ('req-1', 'alpha', 'Dup', 'open', 'plan')";
        "INSERT INTO goals.goal_requests (goal_id, req_key, origin, summary, status, version)
         VALUES ('00000000-0000-0000-0000-000000000d74', 'report', 'change', 'Dup active', 'open', 2)";
    }

    refused! { &alpha, SqlState::CHECK_VIOLATION =>
        "INSERT INTO goals.request_ledger (request_key, agent, summary, state)
         VALUES ('no-next', 'alpha', 'Missing next', 'open')";
        "INSERT INTO goals.request_ledger (request_key, agent, summary, state, next_action)
         VALUES ('no-blocker', 'alpha', 'Blocked without reason', 'blocked', 'wait')";
        "INSERT INTO goals.request_ledger (request_key, agent, summary, state, end_reason, end_by, closed_at)
         VALUES ('agent-withdraw', 'alpha', 'Bad withdraw', 'withdrawn', 'explicit_withdrawal', 'agent', now())";
        "INSERT INTO goals.request_ledger (request_key, agent, summary, state, end_reason, end_by, closed_at)
         VALUES ('done-no-result', 'alpha', 'Bad done', 'done', 'completed', 'agent', now())";
        "INSERT INTO goals.goal_requests (goal_id, req_key, origin, summary, status, end_reason, end_by)
         VALUES ('00000000-0000-0000-0000-000000000d74', 'bad-w', 'initial', 'Bad withdraw', 'withdrawn', 'explicit_withdrawal', 'agent')";
        "INSERT INTO goals.goal_requests (goal_id, req_key, origin, summary, status, end_reason, end_by)
         VALUES ('00000000-0000-0000-0000-000000000d74', 'bad-p', 'initial', 'Bad person end', 'person_ended', 'person_ended', 'agent')";
        "INSERT INTO goals.goal_requests (goal_id, req_key, origin, summary, status, evidence_valid)
         VALUES ('00000000-0000-0000-0000-000000000d74', 'bad-ev', 'initial', 'Valid without satisfied', 'open', true)";
        "INSERT INTO goals.goal_requests (goal_id, req_key, origin, summary, status, end_reason, evidence_valid)
         VALUES ('00000000-0000-0000-0000-000000000d74', 'bad-sat', 'initial', 'Satisfied without ref', 'satisfied', 'completed', true)";
        "INSERT INTO goals.goal_requests (goal_id, req_key, origin, summary, status)
         VALUES ('00000000-0000-0000-0000-000000000d74', 'bad-rep', 'initial', 'Replaced without target', 'replaced')";
        "UPDATE goals.goals SET end_reason = 'bogus' WHERE goal_id = '00000000-0000-0000-0000-000000000d74'";
    }

    refused! { &alpha, SqlState::INSUFFICIENT_PRIVILEGE =>
        "DELETE FROM goals.request_ledger";
        "DELETE FROM goals.request_ledger_goals";
        "DELETE FROM goals.goal_requests";
    }

    let got_id: Uuid = one(
        &alpha,
        "SELECT ledger_id FROM goals.request_ledger WHERE request_key = 'req-1'",
        &[],
    )
    .await;
    assert_eq!(
        got_id,
        Uuid::parse_str("00000000-0000-0000-0000-000000000e01").unwrap()
    );
}
