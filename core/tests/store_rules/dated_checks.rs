use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::*;

const SETUP: &str = "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model'), ('beta', 'test-model');
    INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
        VALUES ('00000000-0000-0000-0000-000000000ca1', 'alpha', 'goal', 'Goal prompt.'),
               ('00000000-0000-0000-0000-000000000cb1', 'beta', 'goal', 'Goal prompt.');
    INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction)
        VALUES ('00000000-0000-0000-0000-000000000da1', 'alpha', '00000000-0000-0000-0000-000000000ca1', 'Alpha goal', 'Check alpha'),
               ('00000000-0000-0000-0000-000000000db1', 'beta', '00000000-0000-0000-0000-000000000cb1', 'Beta goal', 'Check beta');";

#[tokio::test]
async fn dated_checks_enforce_rls_revoked_dml_and_review_invariants() {
    let (db, owner) = open_owner("dated_checks_rules").await;
    exec(&owner, SETUP).await;
    let alpha = agent(&db, "alpha").await;
    let beta = agent(&db, "beta").await;
    let shared = connect(&db.app_dsn()).await;
    let alpha_goal = Uuid::parse_str("00000000-0000-0000-0000-000000000da1").unwrap();
    let beta_goal = Uuid::parse_str("00000000-0000-0000-0000-000000000db1").unwrap();
    let due = "2027-01-15";
    let early = "2027-01-14";

    // Direct DML on goals.dated_checks is revoked for lina_app.
    refused! { &alpha, SqlState::INSUFFICIENT_PRIVILEGE =>
        "INSERT INTO goals.dated_checks (goal_id, what, direction, threshold, unit, due_date, origin)
         VALUES ('00000000-0000-0000-0000-000000000da1', 'x', 'above', 1, 'u', '2027-01-15', 'agent')";
        "UPDATE goals.dated_checks SET outcome = 'came_true'";
        "DELETE FROM goals.dated_checks";
        "TRUNCATE goals.dated_checks";
    }

    let check_a: Uuid = one(
        &alpha,
        "SELECT goals.dated_check_add($1, NULL, 'Signups', 'at_least', 200, 'users', $2::text::date, 'agent', NULL, 'Signups at least 200 users by 2027-01-15', false)",
        &[&alpha_goal, &due],
    )
    .await;
    let check_b: Uuid = one(
        &beta,
        "SELECT goals.dated_check_add($1, NULL, 'Revenue', 'above', 1000, 'USD', $2::text::date, 'person', NULL, NULL, true)",
        &[&beta_goal, &due],
    )
    .await;

    // Duplicate expected line on the same goal returns the existing check ID.
    let dup: Uuid = one(
        &alpha,
        "SELECT goals.dated_check_add($1, NULL, 'Signups', 'at_least', 200, 'users', $2::text::date, 'agent', NULL, 'Signups at least 200 users by 2027-01-15', false)",
        &[&alpha_goal, &due],
    )
    .await;
    assert_eq!(dup, check_a);

    // Per-agent RLS isolates SELECT and RPCs.
    assert_eq!(
        q1::<Uuid>(&alpha, "SELECT check_id FROM goals.dated_checks", &[]).await,
        vec![check_a]
    );
    assert_eq!(
        q1::<Uuid>(&beta, "SELECT check_id FROM goals.dated_checks", &[]).await,
        vec![check_b]
    );
    assert_eq!(
        q1::<Uuid>(
            &alpha,
            "SELECT check_id FROM goals.due_dated_checks($1::text::date)",
            &[&due]
        )
        .await,
        vec![check_a]
    );
    assert_eq!(
        q1::<Uuid>(
            &shared,
            "SELECT check_id FROM goals.due_dated_checks($1::text::date)",
            &[&due]
        )
        .await
        .len(),
        2
    );

    // Cross-agent goal check insertion is refused.
    assert_eq!(
        err_code(
            alpha
                .query_one(
                    "SELECT goals.dated_check_add($1, NULL, 'Leak', 'above', 1, 'u', $2::text::date, 'agent', NULL, NULL, false)",
                    &[&beta_goal, &due],
                )
                .await
        ),
        SqlState::INSUFFICIENT_PRIVILEGE
    );

    // Non-owner holder sees nothing and cannot invoke mutating RPCs.
    let other_holder = connect(&db.app_dsn()).await;
    act_as(&other_holder, "alpha").await;
    exec(
        &other_holder,
        "SELECT set_config('lina.holder', 'roster:99', false)",
    )
    .await;
    assert!(
        q1::<Uuid>(
            &other_holder,
            "SELECT check_id FROM goals.dated_checks",
            &[]
        )
        .await
        .is_empty()
    );
    assert!(
        q1::<Uuid>(
            &other_holder,
            "SELECT check_id FROM goals.due_dated_checks($1::text::date)",
            &[&due]
        )
        .await
        .is_empty()
    );
    assert_eq!(
        err_code(
            other_holder
                .query_one(
                    "SELECT goals.dated_check_add($1, NULL, 'Blocked', 'above', 1, 'u', $2::text::date, 'agent', NULL, NULL, false)",
                    &[&alpha_goal, &due],
                )
                .await
        ),
        SqlState::INSUFFICIENT_PRIVILEGE
    );

    // Review rejects early evidence and allows exactly one recorded outcome.
    assert_eq!(
        one::<String>(
            &alpha,
            "SELECT goals.dated_check_review($1, 'came_true', NULL, $2::text::date, 'early')",
            &[&check_a, &early],
        )
        .await,
        "evidence_too_early"
    );
    assert_eq!(
        one::<String>(
            &alpha,
            "SELECT goals.dated_check_review($1, 'came_true', NULL, $2::text::date, 'ok')",
            &[&check_a, &due],
        )
        .await,
        "recorded"
    );
    assert_eq!(
        one::<String>(
            &alpha,
            "SELECT goals.dated_check_review($1, 'did_not', NULL, $2::text::date, 'again')",
            &[&check_a, &due],
        )
        .await,
        "already_reviewed"
    );

    // Owner table CHECK constraints hold even for superuser.
    refused! { &owner, SqlState::CHECK_VIOLATION =>
        "INSERT INTO goals.dated_checks (agent_id, goal_id, what, direction, threshold, unit, due_date, origin, outcome, evidence_date, reviewed_at)
         VALUES ('alpha', '00000000-0000-0000-0000-000000000da1', 'x', 'above', 1, 'u', '2027-01-15', 'agent', 'came_true', '2027-01-14', now())";
        "INSERT INTO goals.dated_checks (agent_id, goal_id, what, direction, threshold, unit, due_date, origin)
         VALUES ('alpha', '00000000-0000-0000-0000-000000000da1', 'x', 'sideways', 1, 'u', '2027-01-15', 'agent')";
        "INSERT INTO goals.dated_checks (agent_id, goal_id, what, direction, threshold, unit, due_date, origin)
         VALUES ('alpha', '00000000-0000-0000-0000-000000000da1', 'x', 'above', 'NaN'::numeric, 'u', '2027-01-15', 'agent')";
        "INSERT INTO goals.dated_checks (agent_id, goal_id, what, direction, threshold, unit, due_date, origin)
         VALUES ('alpha', '00000000-0000-0000-0000-000000000da1', 'x', 'above', 1, 'u', '2027-01-15', 'other')";
    }

    // Person-ground enter requires a judgement todo with no recommendation, options, or default wait.
    let bad_todo: Uuid = one(
        &owner,
        "INSERT INTO goals.todos (todo_id, keeper, goal_id, what, why, recommend, options, judgement, opened_by)
         VALUES (gen_random_uuid(), 'beta', $1, 'q', 'w', 'opt', ARRAY['opt'], true, 'agent')
         RETURNING todo_id",
        &[&beta_goal],
    )
    .await;
    assert_eq!(
        err_code(
            beta.query_one(
                "SELECT goals.dated_check_enter($1, $2::text::date, gen_random_uuid(), $3)",
                &[&check_b, &due, &bad_todo],
            )
            .await
        ),
        SqlState::CHECK_VIOLATION
    );
    assert_eq!(
        err_code(
            beta.query_one(
                "SELECT goals.dated_check_enter($1, $2::text::date, gen_random_uuid(), NULL)",
                &[&check_b, &due],
            )
            .await
        ),
        SqlState::CHECK_VIOLATION
    );
}
