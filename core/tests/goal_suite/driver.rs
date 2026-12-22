use std::time::{Duration, SystemTime};

use crate::common::*;
use tokio_postgres::{Client, NoTls};

async fn observe(db: &Database, s: &Store, count: usize) -> Client {
    for i in 0..count {
        let (goal, _, _) = open_goal(s, "alpha", &format!("Past goal {i}"), "Check", &[]).await;
        assert!(shared(s, async |tx| goals::goal_stop(tx, goal, "paused").await).await);
    }
    let (owner, connection) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    owner.batch_execute(r#"
        UPDATE goals.goals SET state_at = now() - interval '3 days';
        CREATE TABLE talk.reads (batch bigint, kind text, watermark bigint);
        CREATE FUNCTION talk.record_read() RETURNS bool LANGUAGE plpgsql VOLATILE AS $$
        DECLARE q text := current_query(); phase text;
        BEGIN
            IF q LIKE 'SELECT goal_id, agent, conversation_id, title, state, task_id FROM goals.goals%' THEN
                phase := 'list';
                PERFORM pg_advisory_xact_lock(583, 1);
            ELSIF q LIKE 'SELECT state, wakes,%FROM goals.goals%' THEN phase := 'state';
            ELSIF q LIKE 'SELECT g.goal_id, g.agent FROM goals.goals%' THEN phase := 'end';
            ELSE RETURN true; END IF;
            INSERT INTO talk.reads VALUES (txid_current(), phase, (SELECT max(seq) FROM public.events));
            RETURN true;
        END $$;
        ALTER TABLE goals.goals RENAME TO original_goals;
        CREATE VIEW talk.observed WITH (security_invoker=true) AS
            SELECT * FROM goals.original_goals WHERE (SELECT talk.record_read());
        ALTER VIEW talk.observed SET SCHEMA goals;
        ALTER VIEW goals.observed RENAME TO goals;
    "#).await.unwrap();
    owner
}

async fn observe_open(
    db: &Database,
    s: &Store,
    stopped: usize,
    open_waiting: usize,
) -> (Client, Vec<GoalId>, Vec<TodoId>) {
    for i in 0..stopped {
        let (goal, _, _) = open_goal(s, "alpha", &format!("Past goal {i}"), "Check", &[]).await;
        assert!(shared(s, async |tx| goals::goal_stop(tx, goal, "paused").await).await);
    }
    let mut open_goals = Vec::with_capacity(open_waiting);
    let mut todos = Vec::with_capacity(open_waiting);
    for i in 0..open_waiting {
        let (goal, _, _) = open_goal(s, "alpha", &format!("Wait goal {i}"), "Wait", &[]).await;
        let todo = open_todo(s, "alpha", new_todo(Some(goal), &format!("Approve {i}?"))).await;
        open_goals.push(goal);
        todos.push(todo);
    }
    let (owner, connection) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    owner.batch_execute(r#"
        UPDATE goals.goals SET state_at = now() - interval '3 days' WHERE state = 'stopped';
        CREATE TABLE talk.reads (batch bigint, kind text, watermark bigint);
        CREATE FUNCTION talk.record_read() RETURNS bool LANGUAGE plpgsql VOLATILE AS $$
        DECLARE q text := current_query(); phase text;
        BEGIN
            IF q LIKE 'SELECT goal_id, agent, conversation_id, title, state, task_id FROM goals.goals%' THEN
                phase := 'list';
                PERFORM pg_advisory_xact_lock(583, 1);
            ELSIF q LIKE 'SELECT state, wakes,%FROM goals.goals%' THEN phase := 'state';
            ELSIF q LIKE 'SELECT g.goal_id, g.agent FROM goals.goals%' THEN phase := 'end';
            ELSE RETURN true; END IF;
            INSERT INTO talk.reads VALUES (txid_current(), phase, (SELECT coalesce(max(seq), 0) FROM public.events));
            RETURN true;
        END $$;
        ALTER TABLE goals.goals RENAME TO original_goals;
        CREATE VIEW talk.observed WITH (security_invoker=true) AS
            SELECT * FROM goals.original_goals WHERE (SELECT talk.record_read());
        ALTER VIEW talk.observed SET SCHEMA goals;
        ALTER VIEW goals.observed RENAME TO goals;
    "#).await.unwrap();
    (owner, open_goals, todos)
}

async fn wait_idle_skip(owner: &Client) {
    let idle = "SELECT EXISTS (
        SELECT FROM (
            SELECT batch, watermark, lag(batch) OVER (ORDER BY batch) AS prev,
                   lag(watermark) OVER (ORDER BY batch) AS prev_wm
            FROM talk.reads WHERE kind = 'list'
        ) p
        WHERE p.watermark = p.prev_wm
          AND NOT EXISTS (
              SELECT FROM talk.reads r WHERE r.batch > p.prev AND r.batch < p.batch
          )
    )";
    until("idle passes did not skip unchanged goals", async || {
        owner.query_one(idle, &[]).await.unwrap().get::<_, bool>(0)
    })
    .await;
}

#[tokio::test]
async fn an_idle_pass_does_not_revisit_a_hundred_open_goals_waiting_for_decisions() {
    let (db, s) = store("idle_open_driver").await;
    let (owner, _, _) = observe_open(&db, &s, 100, 100).await;
    let m = keyed(vec![]);
    let _core = driver(&db, &m);
    wait_idle_skip(&owner).await;
    assert!(asked(&m, "goal").is_empty());
}

#[tokio::test]
async fn a_parked_open_goal_wakes_on_answer_and_timer_and_recovers_from_lost_events() {
    let (db, s) = store("parked_open_recovery").await;
    let (owner, open_goals, todos) = observe_open(&db, &s, 10, 3).await;
    // Keep a second open to-do on each goal so answering the first does not trigger follow-up plan wakes.
    for goal in &open_goals {
        open_todo(&s, "alpha", new_todo(Some(*goal), "Follow-up check?")).await;
    }
    let m = keyed(vec![
        ("goal", text("Answer received.")),
        ("goal", text("Silent update recovered.")),
        ("goal", text("Truncation recovered.")),
    ]);
    let _core = driver(&db, &m);
    wait_idle_skip(&owner).await;
    assert!(asked(&m, "goal").is_empty());

    // 1. Normal answer event wakes its parked goal once.
    shared(&s, async |tx| {
        goals::todo_close(tx, todos[0], Some("yes"), goals::EndedBy::Person, None).await
    })
    .await;
    until("answered parked goal did not wake", async || {
        scol1::<String>(&s, "alpha", "SELECT state FROM talk.turns WHERE conversation_id = (SELECT conversation_id FROM goals.goals WHERE goal_id = $1)", &[&open_goals[0].0]).await == ["complete"]
    })
    .await;
    wait_idle_skip(&owner).await;

    // 2. Silent mutation with no event row is recovered by periodic reconciliation.
    owner
        .execute(
            "UPDATE goals.todos SET state = 'done', answer = 'silent', ended_by = 'person', answer_source = NULL, state_at = now() WHERE todo_id = $1",
            &[&todos[1].0],
        )
        .await
        .unwrap();
    until("reconciliation did not recover silent todo closure", async || {
        scol1::<String>(&s, "alpha", "SELECT state FROM talk.turns WHERE conversation_id = (SELECT conversation_id FROM goals.goals WHERE goal_id = $1)", &[&open_goals[1].0]).await == ["complete"]
    })
    .await;

    // 3. Truncating public.events (max(seq) < after) triggers immediate resync.
    owner
        .batch_execute(&format!(
            "UPDATE goals.todos SET state = 'done', answer = 'after-loss', ended_by = 'person', answer_source = NULL, state_at = now() WHERE todo_id = '{}'; DELETE FROM public.events;",
            todos[2].0
        ))
        .await
        .unwrap();
    until("event truncation did not resync and wake goal", async || {
        scol1::<String>(&s, "alpha", "SELECT state FROM talk.turns WHERE conversation_id = (SELECT conversation_id FROM goals.goals WHERE goal_id = $1)", &[&open_goals[2].0]).await == ["complete"]
    })
    .await;
    assert_eq!(asked(&m, "goal").len(), 3);
}

#[tokio::test]
async fn a_parked_open_goal_wakes_when_a_wait_timer_expires_without_an_event() {
    let (db, s) = store("parked_open_timer").await;
    let (owner, open_goals, todos) = observe_open(&db, &s, 5, 1).await;
    open_todo(
        &s,
        "alpha",
        new_todo(Some(open_goals[0]), "Follow-up check?"),
    )
    .await;
    let m = keyed(vec![("goal", text("Proceeding on recommendation."))]);
    let _core = driver(&db, &m);
    wait_idle_skip(&owner).await;

    owner
        .execute(
            "UPDATE goals.todos SET recommend = 'Friday', auto_at = now() - interval '1 second' WHERE todo_id = $1",
            &[&todos[0].0],
        )
        .await
        .unwrap();
    until("expired wait timer did not wake parked goal", async || {
        scol1::<String>(&s, "alpha", "SELECT state FROM talk.turns WHERE conversation_id = (SELECT conversation_id FROM goals.goals WHERE goal_id = $1)", &[&open_goals[0].0]).await == ["complete"]
    })
    .await;
    assert_eq!(asked(&m, "goal").len(), 1);
    assert!(wake_msg(&m, 0).contains("Friday"));
}

#[tokio::test]
async fn a_parked_open_goal_does_not_get_stuck_when_a_limit_wait_is_active() {
    let (db, s) = store("open_limit_unparked").await;
    let (owner, open_goals, _) = observe_open(&db, &s, 1, 1).await;
    let goal = open_goals[0];
    // Seed a turn that hit a known limit on test-model so limit_holds keeps limit_until set.
    owner
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort, error, cause, resets_at, created_at, ended_at)
             SELECT gen_random_uuid(), 'alpha', conversation_id, 'failed', 'test-model', 'low', 'rate limited', 'limit', now() + interval '1 hour', now(), now()
             FROM goals.goals WHERE goal_id = $1",
            &[&goal.0],
        )
        .await
        .unwrap();
    owner
        .execute(
            "UPDATE goals.goals SET limit_until = now() + interval '1 hour', limit_waited = interval '1 hour' WHERE goal_id = $1",
            &[&goal.0],
        )
        .await
        .unwrap();
    let m = keyed(vec![]);
    let _core = driver(&db, &m);
    // Wait until at least two passes ran while limit_until is active; it must stay set and unparked.
    let active_passes = "SELECT count(DISTINCT batch) >= 2 FROM talk.reads WHERE kind = 'state'";
    until(
        "driver did not keep checking active limit wait",
        async || {
            owner
                .query_one(active_passes, &[])
                .await
                .unwrap()
                .get::<_, bool>(0)
        },
    )
    .await;
    assert!(
        q1::<Option<SystemTime>>(
            &s,
            "SELECT limit_until FROM goals.goals WHERE goal_id = $1",
            &[&goal.0],
        )
        .await
        .is_some(),
        "limit_until must stay set across observed passes while model matches"
    );
    // Switching model lifts the limit wait on the next pass (limit_holds checks the active model).
    db.lina_core(&["agent", "set", "alpha", "--model", "other-model"]);
    until(
        "limit_until was not cleared after model change",
        async || {
            q1::<Option<SystemTime>>(
                &s,
                "SELECT limit_until FROM goals.goals WHERE goal_id = $1",
                &[&goal.0],
            )
            .await
            .is_none()
        },
    )
    .await;
}

#[tokio::test]
async fn an_idle_pass_does_not_revisit_a_hundred_stopped_goals() {
    let (db, s) = store("idle_driver").await;
    let owner = observe(&db, &s, 100).await;
    let m = keyed(vec![]);
    let _core = driver(&db, &m);
    let idle = "SELECT EXISTS (SELECT FROM talk.reads WHERE kind = 'list'
        GROUP BY watermark HAVING count(DISTINCT batch) >= 3)";
    until("no two full passes at the same event", async || {
        owner.query_one(idle, &[]).await.unwrap().get::<_, bool>(0)
    })
    .await;
    let reads = "WITH passes AS (SELECT batch, lag(batch) OVER (ORDER BY batch) AS prev
        FROM talk.reads WHERE kind = 'list' ORDER BY batch DESC LIMIT 1)
        SELECT kind FROM talk.reads r, passes p WHERE r.batch > p.prev AND r.batch < p.batch";
    assert!(owner.query(reads, &[]).await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_enters_during_a_slow_pass_and_runs_after_its_committed_turn() {
    let (db, s) = store_agents("driver_queue", &["alpha", "beta"]).await;
    let owner = observe(&db, &s, 1).await;
    let mut question = new_todo(None, "Which day?");
    question.recommend = "Friday";
    let todo = open_todo(&s, "beta", question).await;
    shared(&s, async |tx| {
        goals::todo_wait(tx, todo, SystemTime::now()).await
    })
    .await;
    owner
        .execute("SELECT pg_advisory_lock(583, 1)", &[])
        .await
        .unwrap();
    let m = keyed(vec![
        ("app", text("Friday it is.")),
        ("app", text("Noted.")),
    ]);
    let core = driver(&db, &m);
    let gate = "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database()
        AND pg_backend_pid() = ANY(pg_blocking_pids(pid)))";
    until("driver did not reach the list", async || {
        owner.query_one(gate, &[]).await.unwrap().get::<_, bool>(0)
    })
    .await;
    let request = http()
        .post(format!("{}/beta/talk", core.agents))
        .header("x-lina-token", TOKEN)
        .json(&json!({"after_this":true,"parts":[{"type":"text","text":"Book the train"}]}));
    let user = tokio::spawn(async move {
        request
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap()
    });
    let sql = "SELECT t.conversation_id, m.content FROM talk.messages m JOIN talk.turns t USING(turn_id)
        WHERE m.role = 'user' AND (m.content LIKE '%your recommendation: Friday%' OR m.content LIKE '%Book the train%') ORDER BY t.seq";
    let rows = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let rows = owner.query(sql, &[]).await.unwrap();
            if rows.len() == 2 {
                break rows;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("the driver held up admission");
    assert_eq!(rows[0].get::<_, Uuid>(0), rows[1].get::<_, Uuid>(0));
    assert!(
        rows[0]
            .get::<_, &str>(1)
            .contains("your recommendation: Friday")
    );
    assert!(rows[1].get::<_, &str>(1).contains("Book the train"));
    assert!(owner.query_one(gate, &[]).await.unwrap().get::<_, bool>(0));
    assert!(asked(&m, "app").is_empty());
    owner
        .execute("SELECT pg_advisory_unlock(583, 1)", &[])
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(30), user)
            .await
            .unwrap()
            .unwrap()
            .contains("run.completed")
    );
    let calls = asked(&m, "app");
    assert_eq!(calls.len(), 2);
    let first = calls[0].body.to_string();
    assert!(first.contains("your recommendation: Friday"));
    assert!(!first.contains("Book the train"));
    assert!(calls[1].body.to_string().contains("Book the train"));
}
