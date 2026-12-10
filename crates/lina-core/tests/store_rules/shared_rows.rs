use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::*;

async fn external_message(o: &Client) -> i64 {
    let q = "INSERT INTO talk.messages (uid, source, agent_id, scope, role, content, content_sha256) VALUES ('messages:shared', 'messages', NULL, 'agents', 'user', 'the parcel is at the neighbour', 'x') RETURNING message_id";
    one(o, q, &[]).await
}

async fn vectors(o: &Client, message: i64, owner_id: &str) {
    let q = format!(
        "WITH chunk AS (INSERT INTO memory.chunks (source, agent_id, message_ids, text) VALUES ('messages', $2, ARRAY[$1::bigint], 'the parcel is at the neighbour') RETURNING chunk_id) INSERT INTO memory.embeddings (kind, item_id, agent_id, model, dim, embedding) SELECT 'chunk', chunk_id, $2, 'm', 1024, {VECTOR} FROM chunk"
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
        let q = "SELECT (SELECT count(*) FROM talk.messages WHERE source = 'messages'), (SELECT count(*) FROM memory.chunks AS c JOIN memory.embeddings AS e ON e.kind = 'chunk' AND e.item_id = c.chunk_id)";
        check! { r2::<i64, i64>(&app, q, &[]).await => (1, 1); }
        table! { |c| { assert_eq!(app.execute(c, &[]).await.unwrap(), 0, "{ag}: {c}"); };
            "UPDATE talk.messages SET content = 'tampered' WHERE source = 'messages'";
            "DELETE FROM talk.messages WHERE source = 'messages'";
            "UPDATE memory.chunks SET text = 'tampered'";
            "DELETE FROM memory.embeddings";
        }
        refused! { &app, SqlState::INSUFFICIENT_PRIVILEGE =>
            "INSERT INTO talk.messages (uid, source, agent_id, scope, content, content_sha256) VALUES ('forged', 'messages', NULL, 'agents', 'forged', 'x')";
            "INSERT INTO talk.messages (uid, source, agent_id, scope, content, content_sha256) VALUES ('forged', 'messages', 'another-agent', 'agents', 'forged', 'x')";
            "INSERT INTO memory.chunks (source, agent_id, message_ids, text) VALUES ('messages', '*', '{1}', 'forged')";
            "SELECT * FROM memory.external_message_cursors";
            "SELECT * FROM memory.external_message_heads";
        }
    }
    let q = "SELECT (SELECT string_agg(content, ',') FROM talk.messages), (SELECT string_agg(text, ',') FROM memory.chunks), (SELECT count(*) FROM memory.embeddings)";
    let msg = "the parcel is at the neighbour".to_owned();
    check! { r3::<String, String, i64>(&o, q, &[]).await => (msg.clone(), msg, 1); }
}
