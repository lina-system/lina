use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::{connect, support};

const EXTERNAL_MESSAGES: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../services/store/migrations/0005_external_messages.sql"
));
const SHARED_VECTORS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../services/store/migrations/0009_shared_external_vectors.sql"
));

/// An external message as the collector writes it: no agent, shared with every agent.
async fn external_message(owner: &Client) -> i64 {
    owner
        .query_one(
            "INSERT INTO memory.messages (uid, source, agent_id, scope, role, content, content_sha256)
             VALUES ('messages:shared', 'messages', NULL, 'agents', 'user', 'the parcel is at the neighbour', 'x')
             RETURNING message_id",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

/// Stores the message's chunk and its vector under `owner_id`.
async fn vectors(owner: &Client, message: i64, owner_id: &str) {
    owner
        .execute(
            "WITH chunk AS (
                 INSERT INTO vec.chunks (source, agent_id, message_ids, text)
                 VALUES ('messages', $2, ARRAY[$1::bigint], 'the parcel is at the neighbour') RETURNING chunk_id)
             INSERT INTO vec.embeddings (kind, item_id, agent_id, model, dim, embedding)
             SELECT 'chunk', chunk_id, $2, 'm', 1024, ('[1' || repeat(',0', 1023) || ']')::vector FROM chunk",
            &[&message, &owner_id],
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn every_agent_reads_the_shared_rows_and_none_can_write_them() {
    let database = support::database("identity_shared_read_only");
    let owner = connect(&database.owner_dsn()).await;
    let message = external_message(&owner).await;
    vectors(&owner, message, "*").await;

    for agent in ["a", "b"] {
        let app = connect(&database.app_dsn()).await;
        app.execute("SELECT set_config('lina.agent_id', $1, false)", &[&agent])
            .await
            .unwrap();

        let seen = app
            .query_one(
                "SELECT (SELECT count(*) FROM memory.messages WHERE source = 'messages'),
                        (SELECT count(*) FROM vec.chunks AS c
                         JOIN vec.embeddings AS e ON e.kind = 'chunk' AND e.item_id = c.chunk_id)",
                &[],
            )
            .await
            .unwrap();
        assert_eq!((seen.get(0), seen.get(1)), (1_i64, 1_i64), "{agent}");
        for change in [
            "UPDATE memory.messages SET content = 'tampered' WHERE source = 'messages'",
            "DELETE FROM memory.messages WHERE source = 'messages'",
            "UPDATE vec.chunks SET text = 'tampered'",
            "DELETE FROM vec.embeddings",
        ] {
            assert_eq!(
                app.execute(change, &[]).await.unwrap(),
                0,
                "{agent}: {change}"
            );
        }
        for forged in [
            "INSERT INTO memory.messages (uid, source, agent_id, scope, content, content_sha256)
             VALUES ('forged', 'messages', NULL, 'agents', 'forged', 'x')",
            "INSERT INTO memory.messages (uid, source, agent_id, scope, content, content_sha256)
             VALUES ('forged', 'messages', 'another-agent', 'agents', 'forged', 'x')",
            "INSERT INTO vec.chunks (source, agent_id, message_ids, text) VALUES ('messages', '*', '{1}', 'forged')",
            // The collector's ingestion state is the owner's alone, not even readable.
            "SELECT * FROM memory.external_message_cursors",
            "SELECT * FROM memory.external_message_heads",
        ] {
            let refused = app.execute(forged, &[]).await.unwrap_err();
            assert_eq!(
                refused.code(),
                Some(&SqlState::INSUFFICIENT_PRIVILEGE),
                "{agent}: {forged}"
            );
        }
    }

    let kept = owner
        .query_one(
            "SELECT (SELECT string_agg(content, ',') FROM memory.messages),
                    (SELECT string_agg(text, ',') FROM vec.chunks),
                    (SELECT count(*) FROM vec.embeddings)",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        (kept.get(0), kept.get(1), kept.get(2)),
        (
            "the parcel is at the neighbour".to_owned(),
            "the parcel is at the neighbour".to_owned(),
            1_i64
        )
    );
}

#[tokio::test]
async fn the_external_messages_migration_applied_twice_leaves_one_shared_select_policy() {
    let database = support::database("identity_0005_again");
    let owner = connect(&database.owner_dsn()).await;

    owner.batch_execute(EXTERNAL_MESSAGES).await.unwrap();
    owner.batch_execute(EXTERNAL_MESSAGES).await.unwrap();

    let policies: i64 = owner
        .query_one(
            "SELECT count(*) FROM pg_policy WHERE polrelid = 'memory.messages'::regclass
             AND polname = 'lina_shared_messages' AND polcmd = 'r'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(policies, 1);
}

#[tokio::test]
async fn the_shared_vectors_migration_gives_vectors_written_with_the_none_owner_the_shared_owner() {
    let database = support::database("identity_0009_backfill");
    let owner = connect(&database.owner_dsn()).await;
    let message = external_message(&owner).await;
    // Python's str(None): the owner `lina store reembed` wrote before 0009.
    vectors(&owner, message, "None").await;

    owner.batch_execute(SHARED_VECTORS).await.unwrap();
    owner.batch_execute(SHARED_VECTORS).await.unwrap();

    let owners = owner
        .query_one(
            "SELECT (SELECT string_agg(agent_id, ',') FROM vec.chunks),
                    (SELECT string_agg(agent_id, ',') FROM vec.embeddings)",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        (owners.get(0), owners.get(1)),
        ("*".to_owned(), "*".to_owned())
    );
}
