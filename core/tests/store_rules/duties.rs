//! Standing duties (migration 0456, lina#2115): owner-only rows, receipts nobody rewrites, one running check for a
//! duty, one goal for an incident, and a goal that carries a check left out of `goals.items` and of search.

use tokio_postgres::error::SqlState;

use crate::*;

const SETUP: &str = "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
    INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
        SELECT ('00000000-0000-0000-0000-0000000000c' || n)::uuid, 'alpha', 'goal', 'Goal prompt.' FROM generate_series(1, 3) n;
    INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction)
        SELECT ('00000000-0000-0000-0000-0000000000a' || n)::uuid, 'alpha',
            ('00000000-0000-0000-0000-0000000000c' || n)::uuid, 'Goal ' || n, 'Go' FROM generate_series(1, 3) n;
    INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, brief)
        SELECT gen_random_uuid(), goal_id, 1, 'Task', 'done', 'other', 'work' FROM goals.goals;
    INSERT INTO goals.duties (duty_id, agent, title, target, criteria, check_file, cron, zone, next_due, state_at, created_at)
        VALUES ('00000000-0000-0000-0000-0000000000d1', 'alpha', 'CI', 'main', 'green', 'ci', '0 9 * * *', 'UTC', now(), now(), now());
    INSERT INTO goals.duty_incidents (incident_id, duty_id, target, kind, seq, goal_id, opened_at)
        VALUES ('00000000-0000-0000-0000-0000000000e1', '00000000-0000-0000-0000-0000000000d1', 'main', 'failed', 1,
            '00000000-0000-0000-0000-0000000000a1', now());
    INSERT INTO goals.duty_checks (duty_id, revision, due, started_at, deadline, goal_id)
        VALUES ('00000000-0000-0000-0000-0000000000d1', 1, now(), now(), now(), '00000000-0000-0000-0000-0000000000a2');
    INSERT INTO goals.duty_receipts (incident_id, ended) VALUES ('00000000-0000-0000-0000-0000000000e1', 'stopped');";

#[tokio::test]
async fn duties_are_the_owners_and_hold_one_goal_for_an_incident() {
    let (db, owner) = open_owner("duties_rules").await;
    exec(&owner, SETUP).await;
    let app = agent(&db, "alpha").await;

    refused! { &app, SqlState::INSUFFICIENT_PRIVILEGE =>
        "UPDATE goals.duty_receipts SET line = 'All fine.'";
        "DELETE FROM goals.duty_receipts";
        "DELETE FROM goals.duty_checks";
        "DELETE FROM goals.duty_incidents";
        "DELETE FROM goals.duties";
    }
    refused! { &app, SqlState::UNIQUE_VIOLATION =>
        "INSERT INTO goals.duty_incidents (duty_id, target, kind, seq, goal_id, opened_at)
         VALUES ('00000000-0000-0000-0000-0000000000d1', 'main', 'failed', 1, '00000000-0000-0000-0000-0000000000a3', now())";
        "INSERT INTO goals.duty_incidents (duty_id, target, kind, seq, goal_id, opened_at)
         VALUES ('00000000-0000-0000-0000-0000000000d1', 'main', 'other', 1, '00000000-0000-0000-0000-0000000000a1', now())";
        "INSERT INTO goals.duty_checks (duty_id, revision, due, started_at, deadline)
         VALUES ('00000000-0000-0000-0000-0000000000d1', 1, now(), now(), now())";
    }

    // The goal that carries the check is no item, and neither is its task.
    let items = "SELECT title FROM goals.items WHERE kind = 'goal' ORDER BY title";
    assert_eq!(q1::<String>(&app, items, &[]).await, ["Goal 1", "Goal 3"]);
    let tasks = "SELECT count(*) FROM goals.items WHERE kind = 'task'";
    assert_eq!(one::<i64>(&app, tasks, &[]).await, 2);
    // Search finds the goal of the incident and the plain one, not the one that carries the check.
    let found = "SELECT left(text, 6) FROM memory.search(ARRAY['goal'], NULL, NULL, 50) WHERE kind = 'goal' ORDER BY 1";
    assert_eq!(q1::<String>(&app, found, &[]).await, ["Goal 1", "Goal 3"]);

    // Nor does it find what was decided about the goal that carries the check.
    let note = "INSERT INTO goals.decisions (goal_id, agent, sentence, origin)
        SELECT goal_id, agent, 'Quillwort ' || title, 'agent' FROM goals.goals";
    exec(&owner, note).await;
    let decided = "SELECT text FROM memory.search(ARRAY['quillwort'], NULL, NULL, 50) WHERE kind = 'decision' ORDER BY 1";
    assert_eq!(
        q1::<String>(&app, decided, &[]).await,
        ["Quillwort Goal 1", "Quillwort Goal 3"]
    );

    exec(
        &app,
        "BEGIN; SELECT set_config('lina.holder', 'roster:99', true)",
    )
    .await;
    for table in ["duties", "duty_incidents", "duty_checks", "duty_receipts"] {
        let sql = format!("SELECT count(*) FROM goals.{table}");
        assert_eq!(one::<i64>(&app, &sql, &[]).await, 0, "{table}");
    }
    exec(&app, "ROLLBACK").await;
    assert_eq!(
        one::<i64>(&app, "SELECT count(*) FROM goals.duties", &[]).await,
        1
    );
}
