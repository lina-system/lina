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
    let summary: i64 = one(&owner, "WITH c AS (INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES (gen_random_uuid(), 'a', 'app', 'x') RETURNING conversation_id) INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text) SELECT 'a', conversation_id, 0, 1, 1, 'the parcel is at the neighbour' FROM c RETURNING summary_id", &[]).await;
    let a = agent(&db, "a").await;
    let add_sql = "SELECT memory.add_line(NULL, '미나', current_date, 'the parcel is at the neighbour', ARRAY[$1::bigint])";
    let line: i64 = one(&a, add_sql, &[&source]).await;
    table! { |(k, i)| { run(&a, PUT, &[&k, &i]).await; }; ("msg", gone); ("msg", kept); ("sum", summary); ("line", line); }
    check! { stored(&owner).await.len() => 4; }

    seq! {
        run(&a, "DELETE FROM talk.messages WHERE message_id = ANY ($1)", &[&vec![gone, source]]).await;
        run(&a, "DELETE FROM memory.summaries WHERE summary_id = $1", &[&summary]).await;
        assert_eq!(stored(&owner).await, [("msg".to_owned(), kept, "a".to_owned())]);
        exec(&owner, &format!("UPDATE talk.messages SET grade = grade WHERE message_id = {kept}")).await;
        assert_eq!(stored(&owner).await.len(), 1);
    }
    let line: i64 = one(&a, add_sql, &[&kept]).await;
    let summary: i64 = one(&owner, "INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text) SELECT 'a', conversation_id, 0, 2, 2, 'the parcel is at the neighbour' FROM talk.conversations RETURNING summary_id", &[]).await;
    table! { |(k, i)| { run(&a, PUT, &[&k, &i]).await; }; ("sum", summary); ("line", line); }
    check! { stored(&owner).await.len() => 3; }
    exec(&owner, &format!("UPDATE talk.messages SET content = 'the parcel is back' WHERE message_id = {kept}; UPDATE memory.summaries SET text = 'the parcel is back' WHERE summary_id = {summary}; UPDATE memory.lines SET text = 'the parcel is back' WHERE line_id = {line};")).await;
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

#[tokio::test]
async fn a_rows_vectors_of_two_widths_stay_apart_and_both_go_when_the_row_changes_or_goes() {
    let (db, owner) = open_owner("vectors_two_widths").await;
    db.lina_core(&["agent", "set", "a", "--model", "test-model"]);
    let (changed, gone) = (
        message(&owner, "a:changed", Some("a"), "agent").await,
        message(&owner, "a:gone", Some("a"), "agent").await,
    );
    let page: i64 = one(&owner, "INSERT INTO memory.pages (slug, page_id, path, type, title, compiled_truth, content_sha256) VALUES ('parcel', 7, 'parcel.md', 'concept', 'the parcel', 'is at the neighbour', 'x') RETURNING page_id", &[]).await;
    let a = agent(&db, "a").await;
    let unit = |width: i32, axis: i32| {
        format!(
            "(SELECT array_agg((n = {axis})::int::real ORDER BY n)::vector FROM generate_series(1, {width}) AS n)"
        )
    };
    let put = |width: i32, axis: i32| {
        format!(
            "SELECT memory.put_vector($1, $2, 'm', {}, md5('the parcel is at the neighbour'))",
            unit(width, axis)
        )
    };
    // One model, the same rows, and the nearest row of one width is not the nearest of the other: a search that read
    // the wrong index would put the other row first.
    for (kind, item, previous, current) in [
        ("msg", changed, 1, 2),
        ("msg", gone, 2, 1),
        ("page", page, 3, 3),
    ] {
        run(&a, &put(1024, previous), &[&kind, &item]).await;
        run(&a, &put(2048, current), &[&kind, &item]).await;
    }
    for (width, first) in [(1024, "msg:a:changed"), (2048, "msg:a:gone")] {
        let search = format!(
            "SELECT ref FROM memory.search(ARRAY['nothing'], {}, 'm', 50)",
            unit(width, 1)
        );
        let found = query_strs(&a, &search).await;
        assert_eq!((found.len(), found[0].as_str()), (3, first), "{width}");
    }
    for width in [8, 2047, 4096] {
        assert_eq!(
            err_code(a.execute(&put(width, 1), &[&"msg", &gone]).await),
            SqlState::DATA_EXCEPTION
        );
    }
    let both = "SELECT (SELECT count(*) FROM memory.embeddings) || ' ' || (SELECT count(*) FROM memory.embeddings_2048)";
    for (statement, left) in [
        (
            format!("UPDATE talk.messages SET content = 'back' WHERE message_id = {changed}"),
            "2 2",
        ),
        (
            format!("UPDATE talk.messages SET forgotten_at = now() WHERE message_id = {gone}"),
            "1 1",
        ),
        (
            format!("UPDATE memory.pages SET compiled_truth = 'is back' WHERE page_id = {page}"),
            "0 0",
        ),
    ] {
        exec(&owner, &statement).await;
        assert_eq!(query_strs(&owner, both).await, [left], "{statement}");
    }
}

#[tokio::test]
async fn the_index_of_2048_values_answers_as_an_exact_scan_of_the_same_rows() {
    let (_db, o) = open_owner("vectors_hnsw_exact").await;
    // Row i is at cosine distance 0.003 i from the query, by construction: it holds 1 - 0.003 i along the query's axis
    // and the rest along an axis of its own. The gaps are ten times what storing a value as halfvec can move a distance,
    // so the order of the rows is the order of i, both for a scan of the table and for the index, which keeps its own
    // normalized copy of each vector.
    exec(&o, "INSERT INTO memory.embeddings_2048 (kind, item_id, agent_id, model, embedding)
        SELECT 'msg', i, 'a', 'm', (SELECT array_agg(CASE WHEN n = 1 THEN 1 - 0.003 * i
                WHEN n = i + 2 THEN sqrt(1 - (1 - 0.003 * i) ^ 2) ELSE 0 END::real ORDER BY n)::halfvec
            FROM generate_series(1, 2048) AS n)
        FROM generate_series(1, 300) AS i").await;
    let nearest = "SELECT item_id::text FROM memory.embeddings_2048 ORDER BY embedding <=>
        (SELECT array_agg((n = 1)::int::real ORDER BY n)::halfvec(2048) FROM generate_series(1, 2048) AS n) LIMIT 10";
    // Wide enough a search of the graph that 300 rows give the exact ten.
    exec(&o, "SET enable_seqscan = off; SET hnsw.ef_search = 100").await;
    let plan = query_strs(&o, &format!("EXPLAIN {nearest}"))
        .await
        .join("\n");
    assert!(plan.contains("embeddings_2048_hnsw"), "{plan}");
    let indexed = query_strs(&o, nearest).await;
    exec(&o, "SET enable_seqscan = on; SET enable_indexscan = off").await;
    let plan = query_strs(&o, &format!("EXPLAIN {nearest}"))
        .await
        .join("\n");
    assert!(!plan.contains("embeddings_2048_hnsw"), "{plan}");
    let exact = query_strs(&o, nearest).await;
    let built: Vec<String> = (1..=10).map(|i: i32| i.to_string()).collect();
    assert_eq!(exact, built);
    assert_eq!(indexed, exact);
}

#[tokio::test]
async fn rows_at_the_same_2048_distance_come_back_in_one_order_and_a_nearly_as_near_row_keeps_its_place()
 {
    let (db, owner) = open_owner("vectors_2048_ties").await;
    db.lina_core(&["agent", "set", "a", "--model", "test-model"]);
    let a = agent(&db, "a").await;
    // Cosine distance `d` from the query (axis 1), the rest of the vector along an axis of the row's own.
    let at = |d: f64, axis: i32| {
        format!(
            "SELECT memory.put_vector('msg', $1, 'm', (SELECT array_agg(CASE WHEN n = 1 THEN {c} WHEN n = {axis} THEN {s} ELSE 0 END::real ORDER BY n)::vector FROM generate_series(1, 2048) AS n), md5('the parcel is at the neighbour'))",
            c = 1.0 - d,
            s = (1.0 - (1.0 - d).powi(2)).sqrt()
        )
    };
    // Three rows hold one vector, stored in an order that is neither their ids' nor their refs'. A row whose ref sorts
    // before them sits one step further, a step halfvec keeps apart.
    for uid in ["a:tie-b", "a:tie-c", "a:tie-a"] {
        run(
            &a,
            &at(0.003, 10),
            &[&message(&owner, uid, Some("a"), "agent").await],
        )
        .await;
    }
    run(
        &a,
        &at(0.006, 11),
        &[&message(&owner, "a:aaa-near", Some("a"), "agent").await],
    )
    .await;
    for i in 0..20 {
        let item = message(&owner, &format!("a:far-{i:02}"), Some("a"), "agent").await;
        run(&a, &at(0.009 + 0.003 * f64::from(i), 12 + i), &[&item]).await;
    }
    let query = "(SELECT array_agg((n = 1)::int::real ORDER BY n)::vector FROM generate_series(1, 2048) AS n)";
    let search = format!("SELECT ref FROM memory.search(ARRAY['nothing'], {query}, 'm', 50)");
    let leg = format!(
        "EXPLAIN SELECT item_id FROM memory.embeddings_2048 ORDER BY embedding <=> {query}::halfvec(2048) LIMIT 50"
    );
    let mut seen = Vec::new();
    for (setting, indexed) in [
        ("SET enable_seqscan = off; SET enable_indexscan = on", true),
        ("SET enable_seqscan = on; SET enable_indexscan = off", false),
    ] {
        exec(&a, setting).await;
        exec(&owner, setting).await;
        let plan = query_strs(&owner, &leg).await.join("\n");
        assert_eq!(plan.contains("embeddings_2048_hnsw"), indexed, "{plan}");
        for _ in 0..10 {
            seen.push(query_strs(&a, &search).await);
        }
    }
    let first = &seen[0];
    assert_eq!(
        first[..4],
        [
            "msg:a:tie-a",
            "msg:a:tie-b",
            "msg:a:tie-c",
            "msg:a:aaa-near"
        ]
    );
    assert_eq!(first.len(), 24);
    assert!(seen.iter().all(|found| found == first));
}

#[tokio::test]
async fn a_line_leaving_current_or_contested_loses_its_vectors_at_both_widths() {
    let (db, owner) = open_owner("vectors_inactive_lines").await;
    db.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let alpha = agent(&db, "alpha").await;
    let page: String = one(&alpha, "SELECT memory.page_of('person:owner', false)", &[]).await;
    let source: i64 = one(
        &owner,
        "INSERT INTO talk.messages (uid, source, agent_id, scope, role, speaker, content, content_sha256)
            VALUES ('alpha:src', 'agent', 'alpha', 'agent', 'user', 'owner', 'fact source', 'x')
            RETURNING message_id",
        &[],
    )
    .await;
    let remember = "SELECT line_id FROM memory.remember_line($1, current_date, $2, $3, $4, NULL)";
    let first: i64 = one(
        &alpha,
        remember,
        &[&page, &"the kayak is in the shed", &source, &None::<i64>],
    )
    .await;
    let east: i64 = one(
        &alpha,
        "SELECT memory.add_line($1, NULL, current_date, 'the den is east', ARRAY[$2::bigint])",
        &[&page, &source],
    )
    .await;
    let west: i64 = one(
        &alpha,
        "SELECT memory.add_line($1, NULL, current_date, 'the den is west', ARRAY[$2::bigint])",
        &[&page, &source],
    )
    .await;
    run(
        &alpha,
        "SELECT memory.contest_lines($1, $2, ARRAY[$3::bigint])",
        &[&east, &west, &source],
    )
    .await;
    let put = |width: i32| {
        format!(
            "SELECT memory.put_vector('line', $1, 'm',
                (SELECT array_agg((n = 1)::int::real ORDER BY n)::vector FROM generate_series(1, {width}) AS n),
                md5((SELECT text FROM memory.lines WHERE line_id = $1)))"
        )
    };
    for line in [first, east, west] {
        run(&alpha, &put(1024), &[&line]).await;
        run(&alpha, &put(2048), &[&line]).await;
    }
    let count_both = async |line: i64| -> (i64, i64) {
        (
            one(
                &owner,
                "SELECT count(*) FROM memory.embeddings WHERE kind = 'line' AND item_id = $1",
                &[&line],
            )
            .await,
            one(
                &owner,
                "SELECT count(*) FROM memory.embeddings_2048 WHERE kind = 'line' AND item_id = $1",
                &[&line],
            )
            .await,
        )
    };
    for line in [first, east, west] {
        assert_eq!(count_both(line).await, (1, 1), "before change for {line}");
    }
    let _replacement: i64 = one(
        &alpha,
        remember,
        &[&page, &"the kayak is on the trailer", &source, &Some(first)],
    )
    .await;
    assert!(
        one::<bool>(
            &alpha,
            "SELECT memory.end_line($1, 'cancelled', ARRAY[$2::bigint])",
            &[&east, &source],
        )
        .await
    );
    assert_eq!(count_both(first).await, (0, 0), "replaced line vectors");
    assert_eq!(count_both(east).await, (0, 0), "ended line vectors");
    assert_eq!(
        count_both(west).await,
        (1, 1),
        "partner returned to current keeps vectors"
    );
}
