//! The summaries of older turns (lina#1409), at the store: summaries of one depth never overlap in a conversation,
//! the store grades a summary by the messages under it, and a deleted message takes every summary over its turn.

mod support;

use lina_core::store::{AgentId, Store, StoreError};
use support::Database;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

/// A database with the agent a and one conversation of it, and a connection to it as the store's owner, which
/// row-level security does not limit.
async fn conversation(name: &str) -> (Database, Client, Uuid) {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "a", "--model", "test-model"]);
    let (owner, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let conversation = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'a', 'app', '')",
            &[&conversation],
        )
        .await
        .unwrap();
    (database, owner, conversation)
}

/// One ended turn whose one message was said by `speaker`; its seq.
async fn turn(owner: &Client, conversation: Uuid, speaker: &str) -> i64 {
    let row = owner
        .query_one(
            "INSERT INTO memory.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES (gen_random_uuid(), 'a', $1, 'complete', 'test-model', 'medium')
             RETURNING turn_id, seq",
            &[&conversation],
        )
        .await
        .unwrap();
    let turn_id: Uuid = row.get(0);
    owner
        .execute(
            "INSERT INTO memory.messages
                 (uid, source, agent_id, role, scope, content, content_sha256, ts, turn_id, speaker)
             VALUES ($1::uuid::text, 'agent', 'a', 'user', 'agent', 'said', 'x', now(), $1, $2)",
            &[&turn_id, &speaker],
        )
        .await
        .unwrap();
    row.get(1)
}

/// Writes a summary as agent a, passing no grade; its id.
async fn summarise(
    store: &Store,
    conversation: Uuid,
    depth: i32,
    from: i64,
    to: i64,
) -> Result<i64, StoreError> {
    store
        .scoped(&AgentId::new("a"), async |transaction| {
            Ok(transaction
                .query_one(
                    "INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text)
                     VALUES (public.lina_current_agent(), $1, $2, $3, $4, 'summary')
                     RETURNING summary_id",
                    &[&conversation, &depth, &from, &to],
                )
                .await?
                .get(0))
        })
        .await
}

/// Agent a's summaries as it reads them: id and grade, oldest first.
async fn summaries(store: &Store) -> Vec<(i64, String)> {
    store
        .scoped(&AgentId::new("a"), async |transaction| {
            Ok(transaction
                .query(
                    "SELECT summary_id, grade FROM memory.summaries ORDER BY summary_id",
                    &[],
                )
                .await?
                .iter()
                .map(|row| (row.get(0), row.get(1)))
                .collect())
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn the_store_refuses_a_summary_overlapping_one_of_the_same_depth_and_takes_one_of_another_depth_or_beside_it()
 {
    let (database, owner, conversation) = conversation("summaries_overlap").await;
    let mut seqs = Vec::new();
    for _ in 0..4 {
        seqs.push(turn(&owner, conversation, "owner").await);
    }
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();

    summarise(&store, conversation, 0, seqs[0], seqs[1])
        .await
        .unwrap();
    let overlapping = summarise(&store, conversation, 0, seqs[1], seqs[2]).await;
    let StoreError::Postgres(error) = overlapping.unwrap_err() else {
        panic!("the overlap was not refused by the store");
    };
    assert_eq!(
        error.code(),
        Some(&tokio_postgres::error::SqlState::EXCLUSION_VIOLATION)
    );
    summarise(&store, conversation, 1, seqs[0], seqs[1])
        .await
        .unwrap();
    summarise(&store, conversation, 0, seqs[2], seqs[3])
        .await
        .unwrap();
    assert_eq!(summaries(&store).await.len(), 3);
}

#[tokio::test]
async fn a_summarys_grade_is_the_lowest_grade_of_the_messages_under_it() {
    let (database, owner, conversation) = conversation("summaries_grade").await;
    let by_owner = turn(&owner, conversation, "owner").await;
    let by_agent = turn(&owner, conversation, "agent").await;
    let by_outside = turn(&owner, conversation, "outside").await;
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();

    let owner_and_agent = summarise(&store, conversation, 0, by_owner, by_agent)
        .await
        .unwrap();
    let with_external = summarise(&store, conversation, 1, by_owner, by_outside)
        .await
        .unwrap();

    assert_eq!(
        summaries(&store).await,
        [
            (owner_and_agent, "agent".to_owned()),
            (with_external, "external".to_owned())
        ]
    );
}

#[tokio::test]
async fn a_deleted_message_takes_every_summary_over_its_turn_and_leaves_the_others() {
    let (database, owner, conversation) = conversation("summaries_delete").await;
    let mut seqs = Vec::new();
    for _ in 0..3 {
        seqs.push(turn(&owner, conversation, "owner").await);
    }
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    summarise(&store, conversation, 0, seqs[0], seqs[1])
        .await
        .unwrap();
    let beside = summarise(&store, conversation, 0, seqs[2], seqs[2])
        .await
        .unwrap();
    summarise(&store, conversation, 1, seqs[0], seqs[2])
        .await
        .unwrap();

    owner
        .execute(
            "DELETE FROM memory.messages WHERE turn_id = (SELECT turn_id FROM memory.turns WHERE seq = $1)",
            &[&seqs[1]],
        )
        .await
        .unwrap();

    assert_eq!(summaries(&store).await, [(beside, "owner".to_owned())]);
}
