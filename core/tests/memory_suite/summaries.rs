use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store, StoreError};
use tokio_postgres::Client;
use uuid::Uuid;

use crate::magpie::{Embed, Magpie, Reply};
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

#[tokio::test]
async fn a_goal_conversation_is_summarised_without_its_digest_rows() {
    let db = support::database("summaries_goal_digest");
    set_agents(&db, &["a"]);
    let o = owner(&db).await;
    let c = open_conv(&o, "a", "goal").await;
    // Over the refiner's backlog by the person's words alone, so a leaf covers the oldest turns.
    let words = "Ask for the price of oak. ".repeat(1_200);
    for _ in 0..6 {
        let (seq, _, _) = turn_for(&o, "a", c, "owner", &words).await;
        ex! { o, "INSERT INTO talk.messages (uid, source, agent_id, role, scope, content, content_sha256, ts, turn_id, speaker, native)
                   SELECT turn_id::text || '-d', 'agent', 'a', 'user', 'agent', 'STATUS DIGEST', 'x', now(), turn_id, 'gateway', '{\"digest\": {}}'
                   FROM talk.turns WHERE conversation_id = $1 AND seq = $2", c, seq };
    }
    let magpie = Magpie::answering(|_| Reply::Stream(vec!["Oak was priced.".into()], None));
    let _core = Core::start(&db, &magpie);
    let deadline = Instant::now() + Duration::from_secs(30);
    while cnt!(o, "memory.summaries") == 0 {
        assert!(Instant::now() < deadline, "no summary was made");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let asked = magpie.requests();
    let input = asked
        .iter()
        .map(|r| r.body["messages"][1]["content"].to_string())
        .find(|text| text.contains("price of oak"))
        .expect("the refiner asked for a summary");
    assert!(!input.contains("STATUS DIGEST"));
    let sources: Vec<bool> = rows! { o, "SELECT m.native ? 'digest' IS TRUE FROM memory.summary_inputs i
    JOIN talk.messages m ON m.message_id::text = i.source_id WHERE i.source_kind = 'message'" };
    ok! { !sources.is_empty() && !sources.contains(&true) };
}

fn collect_index_scans(plan: &serde_json::Value, out: &mut Vec<(String, String, String, u64)>) {
    if let Some(rel) = plan.get("Relation Name").and_then(|v| v.as_str()) {
        let node = plan
            .get("Node Type")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        let idx = plan
            .get("Index Name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        let heap = plan
            .get("Heap Fetches")
            .and_then(|v| v.as_u64())
            .unwrap_or(u64::MAX);
        out.push((node, rel.to_owned(), idx, heap));
    }
    if let Some(plans) = plan.get("Plans").and_then(|v| v.as_array()) {
        for child in plans {
            collect_index_scans(child, out);
        }
    }
}

async fn wait_until_no_older_xact(o: &Client) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let active: i64 = q1! {
            o,
            "SELECT count(*) FROM pg_stat_activity
             WHERE datname = current_database()
               AND pid <> pg_backend_pid()
               AND (backend_xid IS NOT NULL OR backend_xmin IS NOT NULL)"
        };
        if active == 0 {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "older transaction still open in database before VACUUM ({active})"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn summary_input_rows(
    c: &Client,
    summary_id: i64,
) -> Vec<(i32, String, String, String, String)> {
    rows! {
        c,
        "SELECT ordinal, holder, source_kind, source_id, revision
         FROM memory.summary_inputs
         WHERE summary_id = $1
         ORDER BY ordinal",
        summary_id
        => |r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4))
    }
}

async fn turn_for(
    o: &Client,
    agent: &str,
    conv: Uuid,
    speaker: &str,
    text: &str,
) -> (i64, i64, String) {
    let row = o
        .query_one(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES (gen_random_uuid(), $1, $2, 'complete', 'test-model', 'medium')
             RETURNING turn_id, seq",
            &[&agent, &conv],
        )
        .await
        .unwrap();
    let tid: Uuid = row.get(0);
    let msg = o
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, role, scope, content, content_sha256, ts, turn_id, speaker)
             VALUES ($1::uuid::text, 'agent', $2, 'user', 'agent', $3, 'x', now(), $1, $4)
             RETURNING message_id, message_id::text || ':' || xmin::text",
            &[&tid, &agent, &text, &speaker],
        )
        .await
        .unwrap();
    (row.get(1), msg.get(0), msg.get(1))
}

#[tokio::test]
async fn new_summaries_record_stream_and_ordered_input_revisions_atomically() {
    let db = support::database("summaries_stream_and_inputs");
    set_agents(&db, &["a", "b"]);
    let o = owner(&db).await;
    let conv_a = open_conv(&o, "a", "app").await;
    let conv_b = open_conv(&o, "b", "app").await;

    let (s0, m0, r0) = turn_for(&o, "a", conv_a, "owner", "first").await;
    let skipped = o
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, role, scope, content, content_sha256, ts, turn_id, speaker, forgotten_at)
             SELECT t.turn_id::text || '-gone', 'agent', 'a', 'assistant', 'agent', 'gone', 'y', now(), t.turn_id, 'agent', now()
             FROM talk.turns t WHERE t.conversation_id = $1 AND t.seq = $2
             RETURNING message_id",
            &[&conv_a, &s0],
        )
        .await
        .unwrap()
        .get::<_, i64>(0);
    let (s1, m1, r1) = turn_for(&o, "a", conv_a, "owner", "second").await;
    let (s2, m2, r2) = turn_for(&o, "a", conv_a, "owner", "third").await;
    let (s3, m3, r3) = turn_for(&o, "a", conv_a, "owner", "fourth").await;
    let (sb, mb, rb) = turn_for(&o, "b", conv_b, "owner", "other").await;

    let s = store(&db, 2).await;

    // A stale revision write must store neither a summary nor any input rows.
    let stale_rev = format!("{m0}:0");
    sc! { &s, "a", |tx| {
        tx.execute(
            "SELECT memory.store_summary($1, 0, $2, $3, $4, 'stale')",
            &[&conv_a, &s0, &s1, &vec![stale_rev, r1.clone()]],
        ).await?;
        Ok(())
    }};
    eq! { cnt!(o, "memory.summaries"), 0 };
    eq! { cnt!(o, "memory.summary_inputs"), 0 };

    // An in-place update changes xmin so a caller holding the old revision stores nothing.
    ex! { o, "UPDATE talk.messages SET content = 'third updated' WHERE message_id = $1", m2 };
    let r2_live: String = q1! { o, "SELECT message_id::text || ':' || xmin::text FROM talk.messages WHERE message_id = $1", m2 };
    assert_ne!(r2_live, r2);
    sc! { &s, "a", |tx| {
        tx.execute(
            "SELECT memory.store_summary($1, 0, $2, $3, $4, 'stale-xmin')",
            &[&conv_a, &s2, &s3, &vec![r2, r3.clone()]],
        ).await?;
        Ok(())
    }};
    eq! { cnt!(o, "memory.summaries"), 0 };
    eq! { cnt!(o, "memory.summary_inputs"), 0 };

    // Store two leaves and one parent in the same way the summary refiner does.
    sc! { &s, "a", |tx| {
        tx.execute(
            "SELECT memory.store_summary($1, 0, $2, $3, $4, 'leaf-1')",
            &[&conv_a, &s0, &s1, &vec![r0.clone(), r1.clone()]],
        ).await?;
        tx.execute(
            "SELECT memory.store_summary($1, 0, $2, $3, $4, 'leaf-1-dup')",
            &[&conv_a, &s0, &s1, &vec![r0.clone(), r1.clone()]],
        ).await?;
        tx.execute(
            "SELECT memory.store_summary($1, 0, $2, $3, $4, 'leaf-2')",
            &[&conv_a, &s2, &s3, &vec![r2_live.clone(), r3.clone()]],
        ).await?;
        Ok(())
    }};
    sc! { &s, "b", |tx| {
        tx.execute(
            "SELECT memory.store_summary($1, 0, $2, $3, $4, 'b-leaf')",
            &[&conv_b, &sb, &sb, &vec![rb.clone()]],
        ).await?;
        Ok(())
    }};

    let leaves: Vec<(i64, String, String, String, String)> = rows! {
        o,
        "SELECT summary_id, stream_kind, stream_id, holder, summary_id::text || ':' || xmin::text
         FROM memory.summaries WHERE agent_id = 'a' AND depth = 0 ORDER BY from_turn"
        => |r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4))
    };
    eq! { leaves.len(), 2 };
    let (leaf1, leaf1_rev) = (leaves[0].0, leaves[0].4.clone());
    let (leaf2, leaf2_rev) = (leaves[1].0, leaves[1].4.clone());
    for (_, kind, stream_id, holder, _) in &leaves {
        eq! { (kind.as_str(), stream_id.as_str(), holder.as_str()), ("talk", conv_a.to_string().as_str(), "owner") };
    }
    eq! {
        summary_input_rows(&o, leaf1).await,
        vec![
            (0, "owner".into(), "message".into(), m0.to_string(), r0.clone()),
            (1, "owner".into(), "message".into(), m1.to_string(), r1.clone()),
        ]
    };
    eq! {
        summary_input_rows(&o, leaf2).await,
        vec![
            (0, "owner".into(), "message".into(), m2.to_string(), r2_live.clone()),
            (1, "owner".into(), "message".into(), m3.to_string(), r3.clone()),
        ]
    };
    // The forgotten message in turn s0 must not appear in summary_inputs.
    eq! { cnt!(o, "memory.summary_inputs WHERE source_kind = 'message' AND source_id = $1", skipped.to_string()), 0 };

    sc! { &s, "a", |tx| {
        tx.execute(
            "SELECT memory.store_summary($1, 1, $2, $3, $4, 'parent')",
            &[&conv_a, &s0, &s3, &vec![leaf1_rev.clone(), leaf2_rev.clone()]],
        ).await?;
        Ok(())
    }};
    let parent: (i64, String, String, String) = o
        .query_one(
            "SELECT summary_id, stream_kind, stream_id, holder
             FROM memory.summaries WHERE agent_id = 'a' AND depth = 1",
            &[],
        )
        .await
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .unwrap();
    eq! {
        (parent.1.as_str(), parent.2.as_str(), parent.3.as_str()),
        ("talk", conv_a.to_string().as_str(), "owner")
    };
    eq! {
        summary_input_rows(&o, parent.0).await,
        vec![
            (0, "owner".into(), "summary".into(), leaf1.to_string(), leaf1_rev),
            (1, "owner".into(), "summary".into(), leaf2.to_string(), leaf2_rev),
        ]
    };

    // Reverse lookup via index-only scan matches the range query at every depth.
    wait_until_no_older_xact(&o).await;
    ex! { o, "VACUUM (ANALYZE) memory.summary_inputs" };
    let range_ids: Vec<i64> = rows! {
        o,
        "SELECT s.summary_id
         FROM memory.summaries s
         JOIN talk.turns t ON t.conversation_id = s.conversation_id
         JOIN talk.messages m ON m.turn_id = t.turn_id
         WHERE m.message_id = $1 AND t.seq BETWEEN s.from_turn AND s.to_turn
         ORDER BY s.summary_id",
        m0
    };
    eq! { range_ids, vec![leaf1, parent.0] };

    let (lookup_ids, plan): (Vec<i64>, serde_json::Value) = sc! { &s, "a", |tx| {
        let ids: Vec<i64> = tx
            .query("SELECT summary_id FROM memory.summaries_for_message($1)", &[&m0])
            .await?
            .into_iter()
            .map(|r| r.get(0))
            .collect();
        tx.batch_execute("SET LOCAL enable_seqscan = off").await?;
        let plan: serde_json::Value = tx
            .query_one(
                "EXPLAIN (ANALYZE, FORMAT JSON)
                 WITH RECURSIVE built(summary_id) AS (
                     SELECT i.summary_id
                     FROM memory.summary_inputs AS i
                     WHERE i.source_kind = 'message' AND i.source_id = $1::bigint::text
                     UNION
                     SELECT i.summary_id
                     FROM built AS b
                     JOIN memory.summary_inputs AS i
                       ON i.source_kind = 'summary' AND i.source_id = b.summary_id::text
                 )
                 SELECT summary_id FROM built ORDER BY summary_id",
                &[&m0],
            )
            .await?
            .get(0);
        Ok((ids, plan))
    }};
    eq! { lookup_ids, range_ids };
    let mut scans = Vec::new();
    collect_index_scans(&plan[0]["Plan"], &mut scans);
    assert!(!scans.is_empty(), "expected index scans in {plan}");
    for (node, rel, idx, heap) in scans {
        eq! { rel, "summary_inputs", "plan touched unexpected table: {plan}" };
        eq! { idx, "summary_inputs_source", "plan used wrong index: {plan}" };
        eq! { node, "Index Only Scan", "plan was not index-only: {plan}" };
        eq! { heap, 0, "index-only scan fetched heap pages: {plan}" };
    }

    // RLS, grants, and holder checks isolate agents and prevent mutating provenance directly.
    let rls: Vec<(String, bool, bool, String)> = rows! {
        o,
        "SELECT c.relname::text, c.relrowsecurity, c.relforcerowsecurity, p.polname::text
         FROM pg_class c
         JOIN pg_namespace n ON n.oid = c.relnamespace
         JOIN pg_policy p ON p.polrelid = c.oid
         WHERE n.nspname = 'memory' AND c.relname IN ('summaries', 'summary_inputs')
         ORDER BY c.relname, p.polname"
        => |r| (r.get(0), r.get(1), r.get(2), r.get(3))
    };
    eq! {
        rls,
        vec![
            ("summaries".into(), true, true, "lina_agent_rows".into()),
            ("summaries".into(), true, true, "lina_holder_delete".into()),
            ("summaries".into(), true, true, "lina_holder_insert".into()),
            ("summaries".into(), true, true, "lina_holder_select".into()),
            ("summaries".into(), true, true, "lina_holder_update".into()),
            ("summary_inputs".into(), true, true, "lina_agent_rows".into()),
            ("summary_inputs".into(), true, true, "lina_holder_delete".into()),
            ("summary_inputs".into(), true, true, "lina_holder_insert".into()),
            ("summary_inputs".into(), true, true, "lina_holder_select".into()),
            ("summary_inputs".into(), true, true, "lina_holder_update".into()),
        ]
    };

    let (b_sums, b_inputs, b_lookup): (Vec<i64>, i64, Vec<i64>) = sc! { &s, "b", |tx| {
        let b_sums: Vec<i64> = tx
            .query("SELECT summary_id FROM memory.summaries ORDER BY summary_id", &[])
            .await?
            .into_iter()
            .map(|r| r.get(0))
            .collect();
        let b_inputs: i64 = tx
            .query_one("SELECT count(*) FROM memory.summary_inputs WHERE agent_id = 'a'", &[])
            .await?
            .get(0);
        let b_lookup: Vec<i64> = tx
            .query("SELECT summary_id FROM memory.summaries_for_message($1)", &[&m0])
            .await?
            .into_iter()
            .map(|r| r.get(0))
            .collect();
        Ok((b_sums, b_inputs, b_lookup))
    }};
    assert!(!b_sums.contains(&leaf1) && !b_sums.contains(&parent.0));
    eq! { b_sums.len(), 1 };
    eq! { b_inputs, 0 };
    eq! { b_lookup, Vec::<i64>::new() };
    let b_seen_mb: Vec<i64> = sc! { &s, "b", |tx| {
        Ok(tx
            .query("SELECT summary_id FROM memory.summaries_for_message($1)", &[&mb])
            .await?
            .into_iter()
            .map(|r| r.get(0))
            .collect())
    }};
    eq! { b_seen_mb.len(), 1 };

    let bad_holder = s
        .scoped(&AgentId::new("a"), async |tx| {
            tx.execute(
                "INSERT INTO memory.summaries (agent_id, holder, conversation_id, depth, from_turn, to_turn, text)
                 VALUES ('a', 'roster:1', $1, 2, $2, $3, 'bad')",
                &[&conv_a, &s0, &s3],
            )
            .await
            .map_err(StoreError::from)
        })
        .await
        .unwrap_err();
    let StoreError::Postgres(err) = bad_holder else {
        panic!("expected postgres error");
    };
    eq! { err.code(), Some(&tokio_postgres::error::SqlState::INSUFFICIENT_PRIVILEGE) };

    let bad_insert = s
        .scoped(&AgentId::new("b"), async |tx| {
            tx.execute(
                "INSERT INTO memory.summary_inputs (summary_id, ordinal, agent_id, holder, source_kind, source_id, revision)
                 VALUES ($1, 9, 'a', 'owner', 'message', $2, $3)",
                &[&leaf1, &m0.to_string(), &r0],
            )
            .await
            .map_err(StoreError::from)
        })
        .await
        .unwrap_err();
    let StoreError::Postgres(err) = bad_insert else {
        panic!("expected postgres error");
    };
    eq! { err.code(), Some(&tokio_postgres::error::SqlState::INSUFFICIENT_PRIVILEGE) };

    let bad_update = s
        .scoped(&AgentId::new("a"), async |tx| {
            tx.execute(
                "UPDATE memory.summary_inputs SET revision = 'tampered' WHERE summary_id = $1",
                &[&leaf1],
            )
            .await
            .map_err(StoreError::from)
        })
        .await
        .unwrap_err();
    let StoreError::Postgres(err) = bad_update else {
        panic!("expected postgres error");
    };
    eq! { err.code(), Some(&tokio_postgres::error::SqlState::INSUFFICIENT_PRIVILEGE) };

    let bad_delete = s
        .scoped(&AgentId::new("a"), async |tx| {
            tx.execute(
                "DELETE FROM memory.summary_inputs WHERE summary_id = $1",
                &[&leaf1],
            )
            .await
            .map_err(StoreError::from)
        })
        .await
        .unwrap_err();
    let StoreError::Postgres(err) = bad_delete else {
        panic!("expected postgres error");
    };
    eq! { err.code(), Some(&tokio_postgres::error::SqlState::INSUFFICIENT_PRIVILEGE) };

    // Deleting a source message withdraws its summaries and cascades away their input rows.
    ex! { o, "DELETE FROM talk.messages WHERE message_id = $1", m0 };
    eq! { cnt!(o, "memory.summary_inputs WHERE summary_id = ANY($1)", vec![leaf1, parent.0]), 0 };
    eq! { summary_input_rows(&o, leaf2).await.len(), 2 };
}

#[tokio::test]
async fn vacuum_wait_waits_for_an_older_transaction_before_index_only_check() {
    let db = support::database("summaries_vacuum_older_xact");
    set_agents(&db, &["a"]);
    let o = owner(&db).await;
    let conv = open_conv(&o, "a", "app").await;
    let (s0, m0, r0) = turn_for(&o, "a", conv, "owner", "first").await;
    let s = store(&db, 1).await;

    let (older, older_conn) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(older_conn);
    older
        .batch_execute(
            "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM memory.summary_inputs",
        )
        .await
        .unwrap();
    let closer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        older.batch_execute("COMMIT").await.unwrap();
    });

    sc! { &s, "a", |tx| {
        tx.execute(
            "SELECT memory.store_summary($1, 0, $2, $2, $3, 'leaf')",
            &[&conv, &s0, &vec![r0]],
        )
        .await?;
        Ok(())
    }};

    wait_until_no_older_xact(&o).await;
    ex! { o, "VACUUM (ANALYZE) memory.summary_inputs" };
    closer.await.unwrap();

    let plan: serde_json::Value = sc! { &s, "a", |tx| {
        tx.batch_execute("SET LOCAL enable_seqscan = off").await?;
        let plan: serde_json::Value = tx
            .query_one(
                "EXPLAIN (ANALYZE, FORMAT JSON)
                 SELECT summary_id FROM memory.summary_inputs
                 WHERE source_kind = 'message' AND source_id = $1::bigint::text",
                &[&m0],
            )
            .await?
            .get(0);
        Ok(plan)
    }};
    let mut scans = Vec::new();
    collect_index_scans(&plan[0]["Plan"], &mut scans);
    assert!(!scans.is_empty(), "expected index scans in {plan}");
    for (node, rel, idx, heap) in scans {
        eq! { rel, "summary_inputs", "plan touched unexpected table: {plan}" };
        eq! { idx, "summary_inputs_source", "plan used wrong index: {plan}" };
        eq! { node, "Index Only Scan", "plan was not index-only: {plan}" };
        eq! { heap, 0, "index-only scan fetched heap pages: {plan}" };
    }
}

#[tokio::test]
async fn migrate_backfills_summary_streams_and_inputs_from_ranges() {
    let next = crate::migrate::number_of("_summary_stream_and_inputs.sql");
    let (db, o) = crate::migrate::store_below(&next).await;
    batch! { o, "INSERT INTO world.agents (agent_id, model) VALUES ('a', 'test-model'), ('b', 'test-model')" };
    let conv_a = open_conv(&o, "a", "app").await;
    let conv_b = open_conv(&o, "b", "app").await;

    let (s0, m0, _) = turn_for(&o, "a", conv_a, "owner", "zero").await;
    ex! { o, "INSERT INTO talk.messages (uid, source, agent_id, role, scope, content, content_sha256, ts, turn_id, speaker, forgotten_at)
               SELECT t.turn_id::text || '-forgotten', 'agent', 'a', 'assistant', 'agent', 'hidden', 'y', now(), t.turn_id, 'agent', now()
               FROM talk.turns t WHERE t.conversation_id = $1 AND t.seq = $2", conv_a, s0 };
    let (s1, m1, _) = turn_for(&o, "a", conv_a, "owner", "one").await;
    let (s2, m2, _) = turn_for(&o, "a", conv_a, "owner", "two").await;
    let (sb, mb, _) = turn_for(&o, "b", conv_b, "owner", "b-zero").await;

    let leaf1: i64 = q1! { o, "INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text) VALUES ('a', $1, 0, $2, $3, 'l1') RETURNING summary_id", conv_a, s0, s1 };
    let leaf2: i64 = q1! { o, "INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text) VALUES ('a', $1, 0, $2, $2, 'l2') RETURNING summary_id", conv_a, s2 };
    let parent: i64 = q1! { o, "INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text) VALUES ('a', $1, 1, $2, $3, 'p') RETURNING summary_id", conv_a, s0, s2 };
    let b_leaf: i64 = q1! { o, "INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text) VALUES ('b', $1, 0, $2, $2, 'b') RETURNING summary_id", conv_b, sb };

    db.migrate("lina");

    let meta: Vec<(i64, String, String, String)> = rows! {
        o,
        "SELECT summary_id, stream_kind, stream_id, holder FROM memory.summaries ORDER BY summary_id"
        => |r| (r.get(0), r.get(1), r.get(2), r.get(3))
    };
    eq! {
        meta,
        vec![
            (leaf1, "talk".into(), conv_a.to_string(), "owner".into()),
            (leaf2, "talk".into(), conv_a.to_string(), "owner".into()),
            (parent, "talk".into(), conv_a.to_string(), "owner".into()),
            (b_leaf, "talk".into(), conv_b.to_string(), "owner".into()),
        ]
    };

    // Every leaf and parent summary matches its range query in count, order, and live revision.
    let expected_l1: Vec<(i32, String, String, String, String)> = rows! {
        o,
        "SELECT (row_number() OVER (ORDER BY seq, message_id) - 1)::integer,
                'owner', 'message', message_id::text, revision
         FROM talk.summary_inputs($1, $2, $3)",
        conv_a, s0, s1
        => |r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4))
    };
    eq! { expected_l1.len(), 2 };
    eq! { expected_l1[0].3, m0.to_string() };
    eq! { expected_l1[1].3, m1.to_string() };
    eq! { summary_input_rows(&o, leaf1).await, expected_l1 };

    let expected_l2: Vec<(i32, String, String, String, String)> = rows! {
        o,
        "SELECT (row_number() OVER (ORDER BY seq, message_id) - 1)::integer,
                'owner', 'message', message_id::text, revision
         FROM talk.summary_inputs($1, $2, $2)",
        conv_a, s2
        => |r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4))
    };
    eq! { expected_l2[0].3, m2.to_string() };
    eq! { summary_input_rows(&o, leaf2).await, expected_l2 };

    let expected_parent: Vec<(i32, String, String, String, String)> = rows! {
        o,
        "SELECT (row_number() OVER (ORDER BY from_turn) - 1)::integer,
                'owner', 'summary', summary_id::text, summary_id::text || ':' || xmin::text
         FROM memory.summaries
         WHERE conversation_id = $1 AND depth = 0 AND from_turn >= $2 AND to_turn <= $3",
        conv_a, s0, s2
        => |r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4))
    };
    eq! { expected_parent.len(), 2 };
    eq! { summary_input_rows(&o, parent).await, expected_parent };

    let expected_b: Vec<(i32, String, String, String, String)> = rows! {
        o,
        "SELECT (row_number() OVER (ORDER BY seq, message_id) - 1)::integer,
                'owner', 'message', message_id::text, revision
         FROM talk.summary_inputs($1, $2, $2)",
        conv_b, sb
        => |r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4))
    };
    eq! { expected_b[0].3, mb.to_string() };
    eq! { summary_input_rows(&o, b_leaf).await, expected_b };

    let s = Store::connect(&db.app_dsn("lina"), 1).await.unwrap();
    let a_lookup: Vec<i64> = sc! { &s, "a", |tx| {
        Ok(tx
            .query("SELECT summary_id FROM memory.summaries_for_message($1)", &[&m0])
            .await?
            .into_iter()
            .map(|r| r.get(0))
            .collect())
    }};
    eq! { a_lookup, vec![leaf1, parent] };

    let b_lookup: Vec<i64> = sc! { &s, "b", |tx| {
        Ok(tx
            .query("SELECT summary_id FROM memory.summaries_for_message($1)", &[&m0])
            .await?
            .into_iter()
            .map(|r| r.get(0))
            .collect())
    }};
    eq! { b_lookup, Vec::<i64>::new() };
}
