use crate::*;

const SETUP: &str = "INSERT INTO world.agents(agent_id, model) VALUES ('a', 'test'), ('b', 'test');
    INSERT INTO talk.conversations(conversation_id, agent_id, kind, system_prompt) VALUES
        ('00000000-0000-0000-0000-0000000000c1', 'a', 'app', 'Sample'),
        ('00000000-0000-0000-0000-0000000000c2', 'b', 'app', 'Sample');
    INSERT INTO talk.turns(turn_id, agent_id, conversation_id, state, model, reasoning_effort) VALUES
        ('00000000-0000-0000-0000-0000000000d1', 'a', '00000000-0000-0000-0000-0000000000c1', 'complete', 'm', 'medium'),
        ('00000000-0000-0000-0000-0000000000d2', 'b', '00000000-0000-0000-0000-0000000000c2', 'complete', 'm', 'medium');";

#[tokio::test]
async fn request_parts_enforce_rls_constraints_and_no_delete() {
    let (db, owner) = open_owner("request_parts_rules").await;
    exec(&owner, SETUP).await;
    let a = agent(&db, "a").await;
    let b = agent(&db, "b").await;

    exec(
        &a,
        "INSERT INTO talk.request_parts
            (part_id, conversation_id, agent_id, origin_turn_id, key, label, scope, source_ref, revision, state)
         VALUES
            ('00000000-0000-0000-0000-0000000000e1', '00000000-0000-0000-0000-0000000000c1', 'a', '00000000-0000-0000-0000-0000000000d1', 'a', 'Check A', 'part A', 'msg:m1', 1, 'open'),
            ('00000000-0000-0000-0000-0000000000e2', '00000000-0000-0000-0000-0000000000c1', 'a', '00000000-0000-0000-0000-0000000000d1', 'h', 'Hold H', 'print run', 'msg:m1', 1, 'open');
         UPDATE talk.request_parts SET state = 'held', hold_reason = 'wait for quantity' WHERE key = 'h';",
    )
    .await;

    assert_eq!(
        count_of(&a, "SELECT count(*) FROM talk.request_parts", &[]).await,
        2
    );
    assert_eq!(
        count_of(&b, "SELECT count(*) FROM talk.request_parts", &[]).await,
        0
    );

    refused! { &a, SqlState::UNIQUE_VIOLATION =>
        "INSERT INTO talk.request_parts (part_id, conversation_id, agent_id, key, label, source_ref, state)
         VALUES ('00000000-0000-0000-0000-0000000000e3', '00000000-0000-0000-0000-0000000000c1', 'a', 'a', 'Dup', 'msg:m2', 'open')";
    }

    refused! { &a, SqlState::CHECK_VIOLATION =>
        "INSERT INTO talk.request_parts (part_id, conversation_id, agent_id, key, label, source_ref, state)
         VALUES ('00000000-0000-0000-0000-0000000000e4', '00000000-0000-0000-0000-0000000000c1', 'a', 'r1', 'Replaced without target', 'msg:m1', 'replaced')";
        "INSERT INTO talk.request_parts (part_id, conversation_id, agent_id, key, label, source_ref, state)
         VALUES ('00000000-0000-0000-0000-0000000000e5', '00000000-0000-0000-0000-0000000000c1', 'a', 'h1', 'Held without reason', 'msg:m1', 'held')";
        "INSERT INTO talk.request_parts (part_id, conversation_id, agent_id, key, label, source_ref, state, linked_kind)
         VALUES ('00000000-0000-0000-0000-0000000000e6', '00000000-0000-0000-0000-0000000000c1', 'a', 'l1', 'Bad link', 'msg:m1', 'open', 'goal')";
        "INSERT INTO talk.request_parts (part_id, conversation_id, agent_id, key, label, source_ref, revision, state)
         VALUES ('00000000-0000-0000-0000-0000000000e7', '00000000-0000-0000-0000-0000000000c1', 'a', 'rev0', 'Bad rev', 'msg:m1', 0, 'open')";
    }

    refused! { &a, SqlState::INSUFFICIENT_PRIVILEGE =>
        "DELETE FROM talk.request_parts";
    }
}
