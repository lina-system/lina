//! The vectors' store rules (migration 0157): a vector goes with its row, and memory.put_vector writes one only for a row the
//! caller reads, owned as that row is, and of the text the row holds.

use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::*;

const PUT: &str = "SELECT memory.put_vector($1, $2, 'm', ('[1' || repeat(',0', 1023) || ']')::vector, md5('the parcel is at the neighbour'))";

async fn stored(c: &Client) -> Vec<(String, i64, String)> {
    q3(
        c,
        "SELECT kind, item_id, agent_id FROM memory.embeddings ORDER BY kind, item_id",
        &[],
    )
    .await
}

async fn message(o: &Client, uid: &str, ag: Option<&str>, sc: &str) -> i64 {
    let q = "INSERT INTO talk.messages (uid, source, agent_id, scope, role, content, content_sha256) VALUES ($1, 'agent', $2, $3, 'user', 'the parcel is at the neighbour', 'x') RETURNING message_id";
    one(o, q, &[&uid, &ag, &sc]).await
}

#[tokio::test]
async fn a_deleted_or_changed_message_summary_and_line_each_lose_their_vector() {
    let (db, owner) = open_owner("vectors_deleted_rows").await;
    db.lina_core(&["agent", "set", "a", "--model", "test-model"]);
    let (gone, kept, source) = (
        message(&owner, "a:gone", Some("a"), "agent").await,
        message(&owner, "a:kept", Some("a"), "agent").await,
        message(&owner, "a:source", Some("a"), "agent").await,
    );
    let summary: i64 = one(&owner, "WITH c AS (INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES (gen_random_uuid(), 'a', 'app', 'x') RETURNING conversation_id) INSERT INTO talk.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text) SELECT 'a', conversation_id, 0, 1, 1, 'the parcel is at the neighbour' FROM c RETURNING summary_id", &[]).await;
    let a = agent(&db, "a").await;
    let add_sql = "SELECT memory.add_line(NULL, '미나', current_date, 'the parcel is at the neighbour', ARRAY[$1::bigint])";
    let line: i64 = one(&a, add_sql, &[&source]).await;
    table! { |(k, i)| { run(&a, PUT, &[&k, &i]).await; }; ("msg", gone); ("msg", kept); ("sum", summary); ("line", line); }
    check! { stored(&owner).await.len() => 4; }

    seq! {
        run(&a, "DELETE FROM talk.messages WHERE message_id = ANY ($1)", &[&vec![gone, source]]).await;
        run(&a, "DELETE FROM talk.summaries WHERE summary_id = $1", &[&summary]).await;
        assert_eq!(stored(&owner).await, [("msg".to_owned(), kept, "a".to_owned())]);
        exec(&owner, &format!("UPDATE talk.messages SET grade = grade WHERE message_id = {kept}")).await;
        assert_eq!(stored(&owner).await.len(), 1);
    }
    let line: i64 = one(&a, add_sql, &[&kept]).await;
    let summary: i64 = one(&owner, "INSERT INTO talk.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text) SELECT 'a', conversation_id, 0, 2, 2, 'the parcel is at the neighbour' FROM talk.conversations RETURNING summary_id", &[]).await;
    table! { |(k, i)| { run(&a, PUT, &[&k, &i]).await; }; ("sum", summary); ("line", line); }
    check! { stored(&owner).await.len() => 3; }
    exec(&owner, &format!("UPDATE talk.messages SET content = 'the parcel is back' WHERE message_id = {kept}; UPDATE talk.summaries SET text = 'the parcel is back' WHERE summary_id = {summary}; UPDATE memory.lines SET text = 'the parcel is back' WHERE line_id = {line};")).await;
    check! { stored(&owner).await => []; }
}

#[tokio::test]
async fn vec_put_refuses_another_agents_private_row_and_a_changed_text_and_writes_a_shared_rows_vector_for_everyone()
 {
    let (db, owner) = open_owner("vectors_put_scope").await;
    let (private, shared) = (
        message(&owner, "a:private", Some("a"), "agent").await,
        message(&owner, "messages:shared", None, "agents").await,
    );
    let (a, b) = (agent(&db, "a").await, agent(&db, "b").await);
    let stale = format!("SELECT memory.put_vector('msg', $1, 'm', {VECTOR}, md5('an older text'))");
    check! {
        err_code(b.execute(PUT, &[&"msg", &private]).await) => SqlState::INSUFFICIENT_PRIVILEGE;
        stored(&owner).await => [];
    }
    run(&b, &stale, &[&shared]).await;
    check! { stored(&owner).await => []; }
    run(&b, PUT, &[&"msg", &shared]).await;
    check! { stored(&a).await => [("msg".to_owned(), shared, "*".to_owned())]; }
}
