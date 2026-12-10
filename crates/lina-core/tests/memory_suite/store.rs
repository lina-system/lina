use lina_core::store::{AgentId, CoreLock, LOCK_WAIT, Store, StoreError};

use crate::{cli_err, cli_ok, owner, owner_cli, set_agents, store, support};

const READ: &str = "SELECT pg_backend_pid(),
    (SELECT count(*) FROM memory.conversations WHERE conversation_id = $1::text::uuid),
    (SELECT count(*) FROM memory.turns WHERE turn_id = $2::text::uuid),
    (SELECT count(*) FROM memory.messages WHERE uid = $3)";

async fn read(s: &Store, agent: &AgentId, rows: &[String; 3]) -> (i32, [i64; 3]) {
    s.scoped(agent, async |tx| {
        let r = tx.query_one(READ, &[&rows[0], &rows[1], &rows[2]]).await?;
        Ok((r.get(0), [r.get(1), r.get(2), r.get(3)]))
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn an_agent_never_sees_another_agents_rows() {
    let db = support::database("private_rows");
    set_agents(&db, &["a", "b"]);
    let s = store(&db, 1).await;
    let (a, b) = (AgentId::new("a"), AgentId::new("b"));
    let (backend, rows) = sc! { &s, "a", |tx| {
        let conv: String = tx.query_one("INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt) VALUES (gen_random_uuid(), 'a', 'app', 'You are a, a LINA agent.') RETURNING conversation_id::text", &[]).await?.get(0);
        let turn: String = tx.query_one("INSERT INTO memory.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort) VALUES (gen_random_uuid(), 'a', $1::text::uuid, 'running', 'test-model', 'medium') RETURNING turn_id::text", &[&conv]).await?.get(0);
        let msg: String = tx.query_one("INSERT INTO memory.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, scope, content, content_sha256, ts) VALUES ('agent:a:' || replace(gen_random_uuid()::text, '-', ''), 'agent', 'a', $1, $1, $2::text::uuid, 'user', 'owner', 'agent', 'hello', encode(sha256(convert_to('hello', 'UTF8')), 'hex'), now()) RETURNING uid", &[&conv, &turn]).await?.get(0);
        Ok((tx.query_one("SELECT pg_backend_pid()", &[]).await?.get(0), [conv, turn, msg]))
    } };
    assert_eq!(read(&s, &a, &rows).await, (backend, [1, 1, 1]));
    assert_eq!(read(&s, &b, &rows).await, (backend, [0, 0, 0]));
}

#[tokio::test]
async fn a_migration_numbered_below_the_highest_applied_one_is_refused() {
    let db = support::database("migration_order");
    let owner = owner(&db).await;
    let ledger = async || rows! { owner, "SELECT version FROM memory.schema_migrations ORDER BY version" => |r| r.get::<_, String>(0) };
    let applied = ledger().await;
    cli_ok(&owner_cli(&db, &["migrate"]));
    assert_eq!(ledger().await, applied);
    let (highest, below) = (&applied[applied.len() - 1], &applied[applied.len() - 2]);
    let name: String = q1! { owner, "DELETE FROM memory.schema_migrations WHERE version = $1 RETURNING name", below };
    let stderr = cli_err(&owner_cli(&db, &["migrate"]));
    assert!(
        stderr.contains(&name) && stderr.contains(highest.as_str()),
        "{stderr}"
    );
    assert!(!ledger().await.contains(below));
}

#[tokio::test]
async fn a_second_core_beside_a_living_one_is_refused_after_the_wait() {
    let db = support::database("second_core");
    let dsn = db.app_dsn();
    let _first = CoreLock::take(&dsn).await.unwrap();
    let started = tokio::time::Instant::now();
    assert!(matches!(
        CoreLock::take(&dsn).await,
        Err(StoreError::Locked)
    ));
    assert!(started.elapsed() >= LOCK_WAIT);
}
