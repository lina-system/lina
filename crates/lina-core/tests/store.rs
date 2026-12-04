mod support;

use std::process::{Command, Output};

use lina_core::store::{AgentId, CoreLock, LOCK_WAIT, Store, StoreError};
use tokio_postgres::NoTls;

/// The backend process, and how many of the conversation, the turn and the message the scope sees.
const READ: &str = "SELECT pg_backend_pid(),
    (SELECT count(*) FROM memory.conversations WHERE conversation_id = $1::text::uuid),
    (SELECT count(*) FROM memory.turns WHERE turn_id = $2::text::uuid),
    (SELECT count(*) FROM memory.messages WHERE uid = $3)";

async fn read(store: &Store, agent: &AgentId, rows: &[String; 3]) -> (i32, [i64; 3]) {
    store
        .scoped(agent, async |transaction| {
            let row = transaction
                .query_one(READ, &[&rows[0], &rows[1], &rows[2]])
                .await?;
            Ok((row.get(0), [row.get(1), row.get(2), row.get(3)]))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn an_agent_never_sees_another_agents_rows() {
    let database = support::database("private_rows");
    database.lina_core(&["agent", "set", "a", "--model", "test-model"]);
    database.lina_core(&["agent", "set", "b", "--model", "test-model"]);
    // One connection, so every scope below runs on the same backend process.
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let (a, b) = (AgentId::new("a"), AgentId::new("b"));

    let (backend, rows) = store
        .scoped(&a, async |transaction| {
            let conversation: String = transaction
                .query_one(
                    "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), 'a', 'app', 'You are a, a LINA agent.')
                     RETURNING conversation_id::text",
                    &[],
                )
                .await?
                .get(0);
            let turn: String = transaction
                .query_one(
                    "INSERT INTO memory.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                     VALUES (gen_random_uuid(), 'a', $1::text::uuid, 'running', 'test-model', 'medium')
                     RETURNING turn_id::text",
                    &[&conversation],
                )
                .await?
                .get(0);
            let message: String = transaction
                .query_one(
                    "INSERT INTO memory.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                                                  role, speaker, scope, content, content_sha256, ts)
                     VALUES ('agent:a:' || replace(gen_random_uuid()::text, '-', ''), 'agent', 'a', $1, $1,
                             $2::text::uuid, 'user', 'owner', 'agent', 'hello',
                             encode(sha256(convert_to('hello', 'UTF8')), 'hex'), now())
                     RETURNING uid",
                    &[&conversation, &turn],
                )
                .await?
                .get(0);
            let backend: i32 = transaction
                .query_one("SELECT pg_backend_pid()", &[])
                .await?
                .get(0);
            Ok((backend, [conversation, turn, message]))
        })
        .await
        .unwrap();

    assert_eq!(read(&store, &a, &rows).await, (backend, [1, 1, 1]));
    assert_eq!(read(&store, &b, &rows).await, (backend, [0, 0, 0]));
}

fn migrate(database: &support::Database) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lina-core"))
        .arg("migrate")
        .env("LINA_STORE_OWNER_DSN", database.owner_dsn())
        .output()
        .unwrap()
}

#[tokio::test]
async fn a_migration_numbered_below_the_highest_applied_one_is_refused() {
    let database = support::database("migration_order");
    let (owner, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let ledger = async || -> Vec<String> {
        owner
            .query(
                "SELECT version FROM memory.schema_migrations ORDER BY version",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect()
    };
    let applied = ledger().await;

    let again = migrate(&database);
    assert!(again.status.success(), "{again:?}");
    assert_eq!(ledger().await, applied);

    // Without its ledger row, the file just below the highest stands for one a pull request numbered below it.
    let (highest, below) = (&applied[applied.len() - 1], &applied[applied.len() - 2]);
    let name: String = owner
        .query_one(
            "DELETE FROM memory.schema_migrations WHERE version = $1 RETURNING name",
            &[below],
        )
        .await
        .unwrap()
        .get(0);

    let refused = migrate(&database);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success(), "{refused:?}");
    assert!(
        stderr.contains(&name) && stderr.contains(highest.as_str()),
        "{stderr}"
    );
    assert!(!ledger().await.contains(below));
}

#[tokio::test]
async fn a_second_core_beside_a_living_one_is_refused_after_the_wait() {
    let database = support::database("second_core");
    let dsn = database.app_dsn();
    let _first = CoreLock::take(&dsn).await.unwrap();

    let started = tokio::time::Instant::now();
    let second = CoreLock::take(&dsn).await;

    assert!(matches!(second, Err(StoreError::Locked)));
    assert!(started.elapsed() >= LOCK_WAIT);
}
