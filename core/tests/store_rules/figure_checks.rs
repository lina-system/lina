use crate::*;

const SETUP: &str = "INSERT INTO world.agents(agent_id, model) VALUES ('a', 'test'), ('b', 'test');
    INSERT INTO talk.conversations(conversation_id, agent_id, kind, system_prompt) VALUES
        ('00000000-0000-0000-0000-0000000000c1', 'a', 'app', 'Sample'),
        ('00000000-0000-0000-0000-0000000000c2', 'b', 'app', 'Sample');
    INSERT INTO talk.turns(turn_id, agent_id, conversation_id, state, model, reasoning_effort) VALUES
        ('00000000-0000-0000-0000-0000000000d1', 'a', '00000000-0000-0000-0000-0000000000c1', 'complete', 'm', 'medium'),
        ('00000000-0000-0000-0000-0000000000d2', 'a', '00000000-0000-0000-0000-0000000000c1', 'running', 'm', 'medium'),
        ('00000000-0000-0000-0000-0000000000d3', 'b', '00000000-0000-0000-0000-0000000000c2', 'complete', 'm', 'medium');";

#[tokio::test]
async fn figure_checks_enforce_rls_constraints_and_append_only_status() {
    let (db, owner) = open_owner("figure_checks_rules").await;
    exec(&owner, SETUP).await;
    let a = agent(&db, "a").await;
    let b = agent(&db, "b").await;

    // Valid unlinked passage check and valid calculated differs check.
    exec(
        &a,
        "INSERT INTO talk.figure_checks
            (turn_id, conversation_id, agent_id, position, figure, kind, status)
         VALUES
            ('00000000-0000-0000-0000-0000000000d1', '00000000-0000-0000-0000-0000000000c1', 'a', 0, '42 USD', 'passage', 'unlinked');
         INSERT INTO talk.figure_checks
            (turn_id, conversation_id, agent_id, position, figure, link, resolved_link, kind, status, answer_value, source_value, reason)
         VALUES
            ('00000000-0000-0000-0000-0000000000d1', '00000000-0000-0000-0000-0000000000c1', 'a', 1, '99%', 'calc:1', 'calc:1', 'calculated', 'differs', '99%', '10%', 'value differs');",
    )
    .await;

    // Cross-agent isolation via RLS.
    assert_eq!(
        count_of(&a, "SELECT count(*) FROM talk.figure_checks", &[]).await,
        2
    );
    assert_eq!(
        count_of(&b, "SELECT count(*) FROM talk.figure_checks", &[]).await,
        0
    );

    // Only calculated figures can be 'differs'; mismatch requires answer_value/reason; period order enforced.
    refused! { &a, SqlState::CHECK_VIOLATION =>
        "INSERT INTO talk.figure_checks (turn_id, conversation_id, agent_id, position, figure, kind, status, answer_value, source_value, reason)
         VALUES ('00000000-0000-0000-0000-0000000000d1', '00000000-0000-0000-0000-0000000000c1', 'a', 2, '10 USD', 'passage', 'differs', '10 USD', '20 USD', 'mismatch')";
        "INSERT INTO talk.figure_checks (turn_id, conversation_id, agent_id, position, figure, kind, status, answer_value, source_value, reason)
         VALUES ('00000000-0000-0000-0000-0000000000d1', '00000000-0000-0000-0000-0000000000c1', 'a', 3, '10 USD', 'data', 'differs', '10 USD', '20 USD', 'mismatch')";
        "INSERT INTO talk.figure_checks (turn_id, conversation_id, agent_id, position, figure, kind, status)
         VALUES ('00000000-0000-0000-0000-0000000000d1', '00000000-0000-0000-0000-0000000000c1', 'a', 4, '10 USD', 'passage', 'not_found')";
        "INSERT INTO talk.figure_checks (turn_id, conversation_id, agent_id, position, figure, kind, status, period_start, period_end)
         VALUES ('00000000-0000-0000-0000-0000000000d1', '00000000-0000-0000-0000-0000000000c1', 'a', 5, '10 USD', 'passage', 'matched', '2024-12-31', '2024-01-01')";
    }

    // lina_app may mark carried_turn_id, but cannot mutate status or delete rows.
    exec(
        &a,
        "UPDATE talk.figure_checks SET carried_turn_id = '00000000-0000-0000-0000-0000000000d2' WHERE position = 0",
    )
    .await;
    refused! { &a, SqlState::INSUFFICIENT_PRIVILEGE =>
        "UPDATE talk.figure_checks SET status = 'matched' WHERE position = 0";
        "DELETE FROM talk.figure_checks";
    }
}
