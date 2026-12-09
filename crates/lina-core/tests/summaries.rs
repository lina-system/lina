//! The summaries of older turns (lina#1409), at the store: summaries of one depth never overlap in a conversation,
//! the store grades a summary by the messages under it, and a deleted message takes every summary over its turn.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store, StoreError};
use lina_mock_magpie::{self as magpie, Embed, Magpie};
#[allow(dead_code, reason = "only some helpers on Core are used here")]
mod server;
#[allow(dead_code, reason = "only some helpers on support are used here")]
mod support;
use server::Core;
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

/// Inserts an ended turn with no messages and returns its seq.
async fn empty_turn(owner: &Client, conversation: Uuid) -> i64 {
    owner
        .query_one(
            "INSERT INTO memory.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES (gen_random_uuid(), 'a', $1, 'complete', 'test-model', 'medium')
             RETURNING seq",
            &[&conversation],
        )
        .await
        .unwrap()
        .get(0)
}

/// Waits for at least `count` summaries above depth 0 and returns `(depth, from_turn, to_turn)`.
async fn higher_nodes(owner: &Client, count: usize) -> Vec<(i32, i64, i64)> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let rows = owner
            .query(
                "SELECT depth, from_turn, to_turn FROM memory.summaries
                 WHERE depth > 0 ORDER BY summary_id",
                &[],
            )
            .await
            .unwrap();
        if rows.len() >= count {
            return rows
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2)))
                .collect();
        }
        assert!(Instant::now() < deadline, "no higher summary node was made");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_deleted_leaf_with_remaining_messages_breaks_node_runs_at_the_gap() {
    let (database, owner, conversation) = conversation("summaries_gap").await;
    let mut seqs = Vec::new();
    for _ in 0..12 {
        seqs.push(turn(&owner, conversation, "owner").await);
    }
    // Give the turn in the gap leaf a second message so deleting one drops the leaf while leaving content under CHUNK.
    owner
        .execute(
            "INSERT INTO memory.messages
                 (uid, source, agent_id, role, scope, content, content_sha256, ts, turn_id, speaker)
             SELECT t.turn_id::text || '-2', 'agent', 'a', 'assistant', 'agent', 'reply', 'y', now(), t.turn_id, 'agent'
             FROM memory.turns AS t WHERE t.conversation_id = $1 AND t.seq = $2",
            &[&conversation, &seqs[2]],
        )
        .await
        .unwrap();
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    for &[from, to] in seqs.as_chunks::<2>().0 {
        summarise(&store, conversation, 0, from, to).await.unwrap();
    }

    owner
        .execute(
            "DELETE FROM memory.messages
             WHERE uid = (SELECT turn_id::text || '-2' FROM memory.turns WHERE conversation_id = $1 AND seq = $2)",
            &[&conversation, &seqs[2]],
        )
        .await
        .unwrap();

    let magpie = Magpie::start(Vec::new());
    let _core = Core::start(&database, &magpie);

    assert_eq!(higher_nodes(&owner, 1).await, [(1, seqs[4], seqs[11])]);
}

#[tokio::test]
async fn an_empty_turn_and_other_conversation_seq_gaps_do_not_break_node_runs() {
    let (database, owner, conversation) = conversation("summaries_empty_turn").await;
    database.lina_core(&["agent", "set", "b", "--model", "test-model"]);
    let other_conversation = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'b', 'app', '')",
            &[&other_conversation],
        )
        .await
        .unwrap();

    let mut seqs = Vec::new();
    seqs.push(turn(&owner, conversation, "owner").await);
    seqs.push(turn(&owner, conversation, "owner").await);
    // An empty turn in the same conversation between leaves.
    empty_turn(&owner, conversation).await;
    seqs.push(turn(&owner, conversation, "owner").await);
    seqs.push(turn(&owner, conversation, "owner").await);
    // A turn in another conversation advances the global identity sequence between leaves.
    owner
        .execute(
            "INSERT INTO memory.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES (gen_random_uuid(), 'b', $1, 'complete', 'test-model', 'medium')",
            &[&other_conversation],
        )
        .await
        .unwrap();
    for _ in 0..4 {
        seqs.push(turn(&owner, conversation, "owner").await);
    }

    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    for &[from, to] in seqs.as_chunks::<2>().0 {
        summarise(&store, conversation, 0, from, to).await.unwrap();
    }

    let magpie = Magpie::start(Vec::new());
    let _core = Core::start(&database, &magpie);

    assert_eq!(higher_nodes(&owner, 1).await, [(1, seqs[0], seqs[7])]);
}

#[tokio::test]
async fn a_nightly_batch_does_not_ask_a_stopped_embedding_model() {
    let (database, owner, conversation) = conversation("summaries_nightly_embed").await;
    let seq = turn(&owner, conversation, "owner").await;
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    summarise(&store, conversation, 0, seq, seq).await.unwrap();

    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&calls);
    let magpie = Magpie::start(Vec::new());
    magpie.models(["other-model"]);
    magpie.embeddings_each(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        Embed::Unknown
    });

    let core = Core::start(&database, &magpie);
    core.logged("does not know the embedding model").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    owner
        .execute(
            "UPDATE work.routines SET next_due = now() WHERE job = 'nightly'",
            &[],
        )
        .await
        .unwrap();
    core.logged("lina-core: the nightly batch ended: ").await;

    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
