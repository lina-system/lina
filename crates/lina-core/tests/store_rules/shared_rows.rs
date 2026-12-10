use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::*;

const EXTERNAL_MESSAGES: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../services/store/migrations/0005_external_messages.sql"
));
const SHARED_VECTORS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../services/store/migrations/0009_shared_external_vectors.sql"
));

async fn external_message(o: &Client) -> i64 {
    let q = "INSERT INTO memory.messages (uid, source, agent_id, scope, role, content, content_sha256) VALUES ('messages:shared', 'messages', NULL, 'agents', 'user', 'the parcel is at the neighbour', 'x') RETURNING message_id";
    one(o, q, &[]).await
}

async fn vectors(o: &Client, message: i64, owner_id: &str) {
    let q = format!(
        "WITH chunk AS (INSERT INTO vec.chunks (source, agent_id, message_ids, text) VALUES ('messages', $2, ARRAY[$1::bigint], 'the parcel is at the neighbour') RETURNING chunk_id) INSERT INTO vec.embeddings (kind, item_id, agent_id, model, dim, embedding) SELECT 'chunk', chunk_id, $2, 'm', 1024, {VECTOR} FROM chunk"
    );
    run(o, &q, &[&message, &owner_id]).await;
}

#[tokio::test]
async fn every_agent_reads_the_shared_rows_and_none_can_write_them() {
    let (db, o) = open_owner("identity_shared_read_only").await;
    let message = external_message(&o).await;
    vectors(&o, message, "*").await;

    for ag in ["a", "b"] {
        let app = agent(&db, ag).await;
        let q = "SELECT (SELECT count(*) FROM memory.messages WHERE source = 'messages'), (SELECT count(*) FROM vec.chunks AS c JOIN vec.embeddings AS e ON e.kind = 'chunk' AND e.item_id = c.chunk_id)";
        check! { r2::<i64, i64>(&app, q, &[]).await => (1, 1); }
        table! { |c| { assert_eq!(app.execute(c, &[]).await.unwrap(), 0, "{ag}: {c}"); };
            "UPDATE memory.messages SET content = 'tampered' WHERE source = 'messages'";
            "DELETE FROM memory.messages WHERE source = 'messages'";
            "UPDATE vec.chunks SET text = 'tampered'";
            "DELETE FROM vec.embeddings";
        }
        refused! { &app, SqlState::INSUFFICIENT_PRIVILEGE =>
            "INSERT INTO memory.messages (uid, source, agent_id, scope, content, content_sha256) VALUES ('forged', 'messages', NULL, 'agents', 'forged', 'x')";
            "INSERT INTO memory.messages (uid, source, agent_id, scope, content, content_sha256) VALUES ('forged', 'messages', 'another-agent', 'agents', 'forged', 'x')";
            "INSERT INTO vec.chunks (source, agent_id, message_ids, text) VALUES ('messages', '*', '{1}', 'forged')";
            "SELECT * FROM memory.external_message_cursors";
            "SELECT * FROM memory.external_message_heads";
        }
    }
    let q = "SELECT (SELECT string_agg(content, ',') FROM memory.messages), (SELECT string_agg(text, ',') FROM vec.chunks), (SELECT count(*) FROM vec.embeddings)";
    let msg = "the parcel is at the neighbour".to_owned();
    check! { r3::<String, String, i64>(&o, q, &[]).await => (msg.clone(), msg, 1); }
}

#[tokio::test]
async fn the_external_messages_migration_applied_twice_leaves_one_shared_select_policy() {
    let (_db, o) = open_owner("identity_0005_again").await;
    seq! { exec(&o, EXTERNAL_MESSAGES).await; exec(&o, EXTERNAL_MESSAGES).await; }
    let q = "SELECT count(*) FROM pg_policy WHERE polrelid = 'memory.messages'::regclass AND polname = 'lina_shared_messages' AND polcmd = 'r'";
    check! { one::<i64>(&o, q, &[]).await => 1; }
}

#[tokio::test]
async fn the_shared_vectors_migration_gives_vectors_written_with_the_none_owner_the_shared_owner() {
    let (_db, o) = open_owner("identity_0009_backfill").await;
    let message = external_message(&o).await;
    seq! { vectors(&o, message, "None").await; exec(&o, SHARED_VECTORS).await; exec(&o, SHARED_VECTORS).await; }
    let q = "SELECT (SELECT string_agg(agent_id, ',') FROM vec.chunks), (SELECT string_agg(agent_id, ',') FROM vec.embeddings)";
    check! { r2::<String, String>(&o, q, &[]).await => ("*".to_owned(), "*".to_owned()); }
}
