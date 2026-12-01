mod support;

use lina_core::store::{AgentId, Store};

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
