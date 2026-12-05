//! The vectors' store rules (migration 0157): a vector goes with its row, and vec.put writes one only for a row the
//! caller reads, owned as that row is, and of the text the row holds.

use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::{agent, connect, support};

/// One vec.put, of the same unit vector whatever the row, made of the text of a message.
const PUT: &str = "SELECT vec.put($1, $2, 'm', ('[1' || repeat(',0', 1023) || ']')::vector,
    md5('the parcel is at the neighbour'))";

/// The kind, row and owner of every stored vector.
async fn stored(client: &Client) -> Vec<(String, i64, String)> {
    client
        .query(
            "SELECT kind, item_id, agent_id FROM vec.embeddings ORDER BY kind, item_id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect()
}

async fn message(owner: &Client, uid: &str, agent: Option<&str>, scope: &str) -> i64 {
    owner
        .query_one(
            "INSERT INTO memory.messages (uid, source, agent_id, scope, role, content, content_sha256)
             VALUES ($1, 'agent', $2, $3, 'user', 'the parcel is at the neighbour', 'x') RETURNING message_id",
            &[&uid, &agent, &scope],
        )
        .await
        .unwrap()
        .get(0)
}

#[tokio::test]
async fn a_deleted_or_changed_message_summary_and_line_each_lose_their_vector() {
    let database = support::database("vectors_deleted_rows");
    database.lina_core(&["agent", "set", "a", "--model", "test-model"]);
    let owner = connect(&database.owner_dsn()).await;
    let gone = message(&owner, "a:gone", Some("a"), "agent").await;
    let kept = message(&owner, "a:kept", Some("a"), "agent").await;
    let source = message(&owner, "a:source", Some("a"), "agent").await;
    let summary: i64 = owner
        .query_one(
            "WITH conversation AS (
                 INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES (gen_random_uuid(), 'a', 'app', 'x') RETURNING conversation_id)
             INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text)
             SELECT 'a', conversation_id, 0, 1, 1, 'the parcel is at the neighbour' FROM conversation
             RETURNING summary_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let a = agent(&database, "a").await;
    // A shared line drawn from one of a's messages: it goes when that message goes.
    let line: i64 = a
        .query_one(
            "SELECT brain.add_line(NULL, '미나', current_date, 'the parcel is at the neighbour', ARRAY[$1::bigint])",
            &[&source],
        )
        .await
        .unwrap()
        .get(0);
    for (kind, item) in [
        ("msg", gone),
        ("msg", kept),
        ("sum", summary),
        ("line", line),
    ] {
        a.execute(PUT, &[&kind, &item]).await.unwrap();
    }
    assert_eq!(stored(&owner).await.len(), 4);

    a.execute(
        "DELETE FROM memory.messages WHERE message_id = ANY ($1)",
        &[&vec![gone, source]],
    )
    .await
    .unwrap();
    a.execute(
        "DELETE FROM memory.summaries WHERE summary_id = $1",
        &[&summary],
    )
    .await
    .unwrap();

    assert_eq!(
        stored(&owner).await,
        [("msg".to_owned(), kept, "a".to_owned())]
    );

    // A changed text drops the vector; an update that leaves the text keeps it.
    owner
        .batch_execute(&format!(
            "UPDATE memory.messages SET grade = grade WHERE message_id = {kept}"
        ))
        .await
        .unwrap();
    assert_eq!(stored(&owner).await.len(), 1);
    let line: i64 = a
        .query_one(
            "SELECT brain.add_line(NULL, '미나', current_date, 'the parcel is at the neighbour', ARRAY[$1::bigint])",
            &[&kept],
        )
        .await
        .unwrap()
        .get(0);
    let summary: i64 = owner
        .query_one(
            "INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text)
             SELECT 'a', conversation_id, 0, 2, 2, 'the parcel is at the neighbour' FROM memory.conversations
             RETURNING summary_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    for (kind, item) in [("sum", summary), ("line", line)] {
        a.execute(PUT, &[&kind, &item]).await.unwrap();
    }
    assert_eq!(stored(&owner).await.len(), 3);
    owner
        .batch_execute(&format!(
            "UPDATE memory.messages SET content = 'the parcel is back' WHERE message_id = {kept};
             UPDATE memory.summaries SET text = 'the parcel is back' WHERE summary_id = {summary};
             UPDATE brain.lines SET text = 'the parcel is back' WHERE line_id = {line};"
        ))
        .await
        .unwrap();
    assert_eq!(stored(&owner).await, []);
}

#[tokio::test]
async fn vec_put_refuses_another_agents_private_row_and_a_changed_text_and_writes_a_shared_rows_vector_for_everyone()
 {
    let database = support::database("vectors_put_scope");
    let owner = connect(&database.owner_dsn()).await;
    let private = message(&owner, "a:private", Some("a"), "agent").await;
    let shared = message(&owner, "messages:shared", None, "agents").await;
    let a = agent(&database, "a").await;
    let b = agent(&database, "b").await;

    let refused = b.execute(PUT, &[&"msg", &private]).await.unwrap_err();
    assert_eq!(refused.code(), Some(&SqlState::INSUFFICIENT_PRIVILEGE));
    assert_eq!(stored(&owner).await, []);

    // A vector of text the row no longer holds, as when the row changed while it was embedded.
    b.execute(
        "SELECT vec.put('msg', $1, 'm', ('[1' || repeat(',0', 1023) || ']')::vector, md5('an older text'))",
        &[&shared],
    )
    .await
    .unwrap();
    assert_eq!(stored(&owner).await, []);

    b.execute(PUT, &[&"msg", &shared]).await.unwrap();
    assert_eq!(
        stored(&a).await,
        [("msg".to_owned(), shared, "*".to_owned())]
    );
}
