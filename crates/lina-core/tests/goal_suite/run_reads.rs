use lina_core::memory::reads;

use crate::common::*;

#[tokio::test]
async fn goal_turns_and_runs_record_frozen_rules_in_one_read_and_write_no_inner_rows() {
    let (db, s) = store("goal_reads_rules").await;
    let (_, tok) = invite_join(&s, "box").await;
    let (own, conn) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    own.execute(
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, role, speaker, grade, scope, content, content_sha256, ts)
         VALUES ('alpha:rule-src', 'agent', 'alpha', 's', 'user', 'owner', 'owner', 'agent', 'Use tables.', 'x', now())",
        &[],
    )
    .await
    .unwrap();
    let rule_id = Uuid::new_v4();
    scoped(&s, "alpha", async |tx| {
        tx.execute(
            "SELECT memory.record_standing_rule($1, 'alpha:rule-src', 'conduct', 'all', '*', NULL, 'Use tables.')",
            &[&rule_id],
        )
        .await?;
        Ok(())
    })
    .await;

    let spec = NewTask {
        done_when: "RESULT.md says it is done".into(),
        brief: "Count the items.".into(),
        ..new_task("Count items", other())
    };
    let (goal, conv, _tasks) = open_goal(&s, "alpha", "Garden count", "Count well", &[spec]).await;
    let m = keyed(vec![("goal", text("Noted."))]);
    let core = driver(&db, &m);
    let runner = Runner::new(&core, &tok);

    // 1. Run brief receives version 1 of the fixed rule and records it.
    let given = runner.take().await;
    assert!(
        given.brief.contains("Use tables."),
        "run brief should carry active fixed rule: {}",
        given.brief
    );

    // 2. Edit the fixed rule to version 2 before a goal-session turn runs.
    scoped(&s, "alpha", async |tx| {
        tx.execute(
            "SELECT memory.record_standing_rule($1, 'alpha:rule-src', 'conduct', 'all', '*', NULL, 'Use lists.')",
            &[&rule_id],
        )
        .await?;
        Ok(())
    })
    .await;

    // 3. Run a goal-session turn; it receives version 2 of the fixed rule.
    talk_item(&core, goal.0, "Check progress.").await;
    wait_asked(&m, "goal", 1).await;
    wait_settled(&s, conv).await;

    // 4. One read lists every rule the goal received across its turns and runs, with frozen wording.
    let received = scoped(&s, "alpha", async |tx| reads::goal_rules(tx, goal.0).await).await;
    assert_eq!(received.len(), 2, "{received:?}");
    let run_rule = received
        .iter()
        .find(|r| r.run_id == Some(given.run.0))
        .expect("run rule receipt");
    assert_eq!(run_rule.rule_id, rule_id);
    assert_eq!(run_rule.rule_version, 1);
    assert_eq!(run_rule.words, "Use tables.");

    let turn_rule = received
        .iter()
        .find(|r| r.turn_id.is_some())
        .expect("goal turn rule receipt");
    assert_eq!(turn_rule.rule_id, rule_id);
    assert_eq!(turn_rule.rule_version, 2);
    assert_eq!(turn_rule.words, "Use lists.");

    // 5. Neither the goal session nor its run writes any inner rows.
    let inner_count: i64 = own
        .query_one("SELECT count(*) FROM memory.reads WHERE via = 'inner'", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(inner_count, 0);
}

#[tokio::test]
async fn pre_0276_goal_conversation_initializes_prompt_rules_on_next_wake() {
    let (db, s) = store("goal_reads_pre_0276").await;
    let (own, conn) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    own.execute(
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, role, speaker, grade, scope, content, content_sha256, ts)
         VALUES ('alpha:legacy-goal-src', 'agent', 'alpha', 's', 'user', 'owner', 'owner', 'agent', 'Use tables.', 'x', now())",
        &[],
    )
    .await
    .unwrap();
    let rule_id = Uuid::new_v4();
    scoped(&s, "alpha", async |tx| {
        tx.execute(
            "SELECT memory.record_standing_rule($1, 'alpha:legacy-goal-src', 'conduct', 'all', '*', NULL, 'Use tables.')",
            &[&rule_id],
        )
        .await?;
        Ok(())
    })
    .await;

    let spec = NewTask {
        done_when: "RESULT.md says it is done".into(),
        brief: "Track items.".into(),
        ..new_task("Track items", other())
    };
    let (goal, conv, _tasks) = open_goal(&s, "alpha", "Legacy goal", "Track well", &[spec]).await;
    let m = keyed(vec![("goal", text("First.")), ("goal", text("Second."))]);
    let core = Core::start(&db, &m);

    // Wake 1 renders the standing rule into system_prompt.
    talk_item(&core, goal.0, "First wake.").await;
    wait_asked(&m, "goal", 1).await;
    wait_settled(&s, conv).await;

    // Simulate a pre-0276 goal conversation row: system_prompt has the standing rule while prompt_rules defaults to [].
    own.execute(
        "UPDATE talk.conversations SET prompt_rules = '[]'::jsonb WHERE conversation_id = $1",
        &[&conv],
    )
    .await
    .unwrap();

    // Wake 2 with unchanged standing rules must initialize prompt_rules and record the rule receipt.
    talk_item(&core, goal.0, "Second wake.").await;
    wait_asked(&m, "goal", 2).await;
    wait_settled(&s, conv).await;

    let persisted_rules: Value = own
        .query_one(
            "SELECT prompt_rules FROM talk.conversations WHERE conversation_id = $1",
            &[&conv],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(persisted_rules.as_array().map(Vec::len), Some(1));

    let received = scoped(&s, "alpha", async |tx| reads::goal_rules(tx, goal.0).await).await;
    assert_eq!(received.len(), 2, "{received:?}");
    for read in &received {
        assert_eq!(read.rule_id, rule_id);
        assert_eq!(read.rule_version, 1);
        assert_eq!(read.words, "Use tables.");
        assert!(read.turn_id.is_some());
    }
    assert_ne!(received[0].turn_id, received[1].turn_id);
}
