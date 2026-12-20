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
