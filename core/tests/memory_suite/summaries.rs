use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store, StoreError};
use tokio_postgres::Client;
use uuid::Uuid;

use crate::magpie::{Embed, Magpie};
use crate::server::Core;
use crate::{open_conv, owner, set_agents, store, support};

async fn conv(name: &str) -> (support::Database, Client, Uuid) {
    let db = support::database(name);
    set_agents(&db, &["a"]);
    let o = owner(&db).await;
    let c = open_conv(&o, "a", "app").await;
    (db, o, c)
}

async fn turn(o: &Client, conv: Uuid, speaker: &str) -> i64 {
    let row = o.query_one("INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort) VALUES (gen_random_uuid(), 'a', $1, 'complete', 'test-model', 'medium') RETURNING turn_id, seq", &[&conv]).await.unwrap();
    let tid: Uuid = row.get(0);
    ex! { o, "INSERT INTO talk.messages (uid, source, agent_id, role, scope, content, content_sha256, ts, turn_id, speaker) VALUES ($1::uuid::text, 'agent', 'a', 'user', 'agent', 'said', 'x', now(), $1, $2)", tid, speaker };
    row.get(1)
}

async fn turns(o: &Client, conv: Uuid, n: usize) -> Vec<i64> {
    let mut seqs = Vec::with_capacity(n);
    for _ in 0..n {
        seqs.push(turn(o, conv, "owner").await);
    }
    seqs
}

#[tokio::test]
async fn migrate_keeps_summary_ids_and_withdraws_the_tree_by_source_turn() {
    let next = crate::migrate::number_of("_summary_tree.sql");
    let (db, o) = crate::migrate::store_below(&next).await;
    batch! { o, "INSERT INTO world.agents (agent_id, model) VALUES ('a', 'test-model')" };
    let c = open_conv(&o, "a", "app").await;
    let seq = turns(&o, c, 3).await;
    let ids: Vec<Uuid> = rows! { o, "SELECT turn_id FROM talk.turns ORDER BY seq" };
    let covered = vec![ids[0], ids[1]];
    let before: Vec<i64> = rows! { o, "INSERT INTO talk.summaries
        (agent_id, conversation_id, depth, from_turn, to_turn, text)
        SELECT 'a', $1, d, $2, $3, 'kept' FROM generate_series(0, 1) d RETURNING summary_id",
    c, seq[0], seq[1] };
    let aside: i64 = q1! { o, "INSERT INTO talk.summaries
        (agent_id, conversation_id, depth, from_turn, to_turn, text)
        VALUES ('a', $1, 0, $2, $2, 'unrelated') RETURNING summary_id",
    c, seq[2] };

    db.migrate("lina");
    let old_gone: Option<String> = q1! { o, "SELECT to_regclass('talk.summaries')::text" };
    assert_eq!(old_gone, None);
    let after: Vec<i64> = rows! { o, "SELECT summary_id FROM memory.summaries
    WHERE turn_ids = $1 AND text = 'kept' ORDER BY summary_id", covered };
    assert_eq!(after, before);
    ex! { o, "UPDATE talk.messages SET forgotten_at = now() WHERE turn_id = $1", ids[0] };
    let remaining: Vec<i64> =
        rows! { o, "SELECT summary_id FROM memory.summaries ORDER BY summary_id" };
    assert_eq!(remaining, vec![aside]);
}

async fn summarise(s: &Store, conv: Uuid, d: i32, from: i64, to: i64) -> Result<i64, StoreError> {
    s.scoped(&AgentId::new("a"), async |tx| {
        Ok(tx.query_one("INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text) VALUES (public.lina_current_agent(), $1, $2, $3, $4, 'summary') RETURNING summary_id", &[&conv, &d, &from, &to]).await?.get(0))
    }).await
}

async fn sums(s: &Store) -> Vec<(i64, String)> {
    sc! { s, "a", |tx| Ok(tx.query("SELECT summary_id, grade FROM memory.summaries ORDER BY summary_id", &[]).await?.iter().map(|r| (r.get(0), r.get(1))).collect()) }
}

#[tokio::test]
async fn the_store_refuses_a_summary_overlapping_one_of_the_same_depth_and_takes_one_of_another_depth_or_beside_it()
 {
    let (db, o, c) = conv("summaries_overlap").await;
    let (seqs, s) = (turns(&o, c, 4).await, store(&db, 1).await);
    summarise(&s, c, 0, seqs[0], seqs[1]).await.unwrap();
    let StoreError::Postgres(err) = summarise(&s, c, 0, seqs[1], seqs[2]).await.unwrap_err() else {
        panic!("overlap not refused")
    };
    eq! { err.code(), Some(&tokio_postgres::error::SqlState::EXCLUSION_VIOLATION) };
    summarise(&s, c, 1, seqs[0], seqs[1]).await.unwrap();
    summarise(&s, c, 0, seqs[2], seqs[3]).await.unwrap();
    eq! { sums(&s).await.len(), 3 };
}

#[tokio::test]
async fn a_summarys_grade_is_the_lowest_grade_of_the_messages_under_it() {
    let (db, o, c) = conv("summaries_grade").await;
    let (t1, t2, t3) = (
        turn(&o, c, "owner").await,
        turn(&o, c, "agent").await,
        turn(&o, c, "outside").await,
    );
    let s = store(&db, 1).await;
    let (oa, ext) = (
        summarise(&s, c, 0, t1, t2).await.unwrap(),
        summarise(&s, c, 1, t1, t3).await.unwrap(),
    );
    eq! { sums(&s).await, [(oa, "agent".into()), (ext, "external".into())] };
}

#[tokio::test]
async fn a_deleted_message_takes_every_summary_over_its_turn_and_leaves_the_others() {
    let (db, o, c) = conv("summaries_delete").await;
    let (seqs, s) = (turns(&o, c, 3).await, store(&db, 1).await);
    summarise(&s, c, 0, seqs[0], seqs[1]).await.unwrap();
    let beside = summarise(&s, c, 0, seqs[2], seqs[2]).await.unwrap();
    summarise(&s, c, 1, seqs[0], seqs[2]).await.unwrap();
    ex! { o, "DELETE FROM talk.messages WHERE turn_id = (SELECT turn_id FROM talk.turns WHERE seq = $1)", seqs[1] };
    eq! { sums(&s).await, [(beside, "owner".into())] };
}

#[tokio::test]
async fn a_deleted_leaf_with_remaining_messages_breaks_node_runs_at_the_gap() {
    let (db, o, c) = conv("summaries_gap").await;
    let seqs = turns(&o, c, 12).await;
    ex! { o, "INSERT INTO talk.messages (uid, source, agent_id, role, scope, content, content_sha256, ts, turn_id, speaker) SELECT t.turn_id::text || '-2', 'agent', 'a', 'assistant', 'agent', 'reply', 'y', now(), t.turn_id, 'agent' FROM talk.turns AS t WHERE t.conversation_id = $1 AND t.seq = $2", c, seqs[2] };
    let s = store(&db, 1).await;
    for &[from, to] in seqs.as_chunks::<2>().0 {
        summarise(&s, c, 0, from, to).await.unwrap();
    }
    ex! { o, "DELETE FROM talk.messages WHERE uid = (SELECT turn_id::text || '-2' FROM talk.turns WHERE conversation_id = $1 AND seq = $2)", c, seqs[2] };
    let magpie = Magpie::start(Vec::new());
    let _core = Core::start(&db, &magpie);
    let deadline = Instant::now() + Duration::from_secs(30);
    let higher = loop {
        let rows: Vec<(i32, i64, i64)> = rows! { o, "SELECT depth, from_turn, to_turn FROM memory.summaries WHERE depth > 0 ORDER BY summary_id" => |r| (r.get(0), r.get(1), r.get(2)) };
        if !rows.is_empty() {
            break rows;
        }
        assert!(Instant::now() < deadline, "no higher summary node was made");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    eq! { higher, [(1, seqs[4], seqs[11])] };
}

#[tokio::test]
async fn a_nightly_batch_does_not_ask_a_stopped_embedding_model() {
    let (db, o, c) = conv("summaries_nightly_embed").await;
    let seq = turn(&o, c, "owner").await;
    summarise(&store(&db, 1).await, c, 0, seq, seq)
        .await
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&calls);
    let magpie = Magpie::start(Vec::new());
    magpie.models(["other-model"]);
    magpie.embeddings_each(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        Embed::Unknown
    });
    let core = Core::start(&db, &magpie);
    core.logged("does not know the embedding model").await;
    eq! { calls.load(Ordering::SeqCst), 1 };
    ex! { o, "UPDATE public.routines SET next_due = now() WHERE job = 'nightly'" };
    core.logged("lina-core: the nightly batch ended: ").await;
    eq! { calls.load(Ordering::SeqCst), 1 };
}
