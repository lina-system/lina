//! The rules of schema ctx (migrations 0007, 0008, 0011, 0012): LCM-X's tables on the store, read as lina_app.

use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::{agent, connect, support};

/// Places `texts` as the agent's LCM-X messages 1..=n of session s1, each over its own memory.messages row.
async fn place(client: &Client, texts: &[String]) {
    client
        .execute(
            "WITH texts AS (SELECT t, n FROM unnest($1::text[]) WITH ORDINALITY AS u(t, n)),
                  rows AS (INSERT INTO memory.messages (uid, source, agent_id, session_id, role, content,
                                                       content_sha256, ts)
                           SELECT 'agent:' || public.lina_current_agent() || ':' || n, 'agent',
                                  public.lina_current_agent(), 's1', 'user', t,
                                  encode(sha256(convert_to(t, 'UTF8')), 'hex'), now()
                           FROM texts
                           RETURNING uid, content_sha256)
             INSERT INTO ctx.lcm_messages (store_id, session_id, text_uid, content_sha256, timestamp)
             SELECT split_part(uid, ':', 3)::bigint, 's1', uid, content_sha256, extract(epoch FROM now())
             FROM rows",
            &[&texts],
        )
        .await
        .unwrap();
}

/// An agent holding 1,500 filler messages and then three of `hits` (store ids 1501 to 1503), with the statistics
/// autovacuum and LCM-X's own ANALYZE keep on a real store: without them the planner guesses a few rows and an index
/// says nothing either way.
async fn filled(database: &support::Database, id: &str, hits: &str) -> Client {
    let client = agent(database, id).await;
    let texts: Vec<String> = (0..1500)
        .map(|n| format!("filler row {n} about nothing much"))
        .chain(std::iter::repeat_n(hits.to_owned(), 3))
        .collect();
    place(&client, &texts).await;
    connect(&database.owner_dsn())
        .await
        .batch_execute("ANALYZE memory.messages, ctx.lcm_messages")
        .await
        .unwrap();
    client
}

#[tokio::test]
async fn ctx_sqlite_master_lists_every_ctx_table_but_the_stores_own() {
    let database = support::database("ctx_sqlite_master");
    let owner = connect(&database.owner_dsn()).await;
    let mut ctx_tables: Vec<String> = owner
        .query(
            "SELECT table_name::text FROM information_schema.tables WHERE table_schema = 'ctx'
               AND table_name <> ALL(ARRAY['sqlite_master', 'lcm_messages', 'lcm_id_sequences',
                                           'lcm_summary_vector_keys', 'lcm_chunk_vectors_pending',
                                           'lcm_data_version'])",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();

    let agent = agent(&database, "doctor").await;
    let listed: Vec<String> = agent
        .query(
            "SELECT name FROM ctx.sqlite_master WHERE type = 'table' ORDER BY name COLLATE \"C\"",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    ctx_tables.sort();
    assert_eq!(listed, ctx_tables);
    // LCM-X's /lcm doctor reports a store without these as broken.
    for required in [
        "messages",
        "metadata",
        "summary_nodes",
        "lcm_lifecycle_state",
        "lcm_migration_state",
        "messages_fts",
        "nodes_fts",
    ] {
        assert!(listed.iter().any(|name| name == required), "{required}");
    }
}

#[tokio::test]
async fn lina_app_analyzes_ctx_and_vec_tables_and_no_other_relation() {
    let database = support::database("ctx_lcm_analyze");
    let owner = connect(&database.owner_dsn()).await;
    let analyzed = async |table: &str| -> bool {
        owner
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_user_tables
                                WHERE schemaname || '.' || relname = $1 AND last_analyze IS NOT NULL)",
                &[&table],
            )
            .await
            .unwrap()
            .get(0)
    };
    let agent = agent(&database, "analyze").await;

    for table in ["ctx.lcm_messages", "vec.chunks"] {
        agent
            .execute("SELECT ctx.lcm_analyze($1::text::regclass)", &[&table])
            .await
            .unwrap();
        assert!(analyzed(table).await, "{table}");
    }
    for other in ["memory.messages", "pg_catalog.pg_class", "ctx.messages_fts"] {
        let refused = agent
            .execute("SELECT ctx.lcm_analyze($1::text::regclass)", &[&other])
            .await
            .unwrap_err();
        assert_eq!(
            refused.code(),
            Some(&SqlState::INSUFFICIENT_PRIVILEGE),
            "{other}"
        );
    }
    assert!(!analyzed("memory.messages").await);
}

#[tokio::test]
async fn lcm_like_match_reads_the_trigram_index_under_row_level_security() {
    let database = support::database("ctx_like_match_trigram");
    let alpha = filled(&database, "alpha", "회의록을 정리했다").await;
    // Another agent's copy of the text: the function runs with its owner's rights, past the row policies.
    let beta = agent(&database, "beta").await;
    place(&beta, &["회의록을 정리했다".to_owned()]).await;

    alpha
        .batch_execute("BEGIN; SET LOCAL enable_seqscan = off")
        .await
        .unwrap();
    let mut found: Vec<i64> = alpha
        .query(
            "SELECT ctx.lcm_like_match(ARRAY['%회의록을%', '%정리했다%'])",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    let scans: i64 = alpha
        .query_one(
            "SELECT pg_stat_get_xact_numscans('memory.messages_content_trgm'::regclass)",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    alpha.batch_execute("COMMIT").await.unwrap();
    found.sort();
    assert_eq!(found, [1501, 1502, 1503]);
    assert!(scans > 0);
}

#[tokio::test]
async fn lcm_fts_match_reads_the_porter_index_under_row_level_security() {
    let database = support::database("ctx_fts_match_porter");
    let agent = filled(&database, "recall", "the cobalt incident report").await;

    agent
        .batch_execute("BEGIN; SET LOCAL enable_seqscan = off")
        .await
        .unwrap();
    let mut found: Vec<i64> = agent
        .query(
            "SELECT ctx.lcm_fts_match('messages_fts_stem', to_tsquery('ctx.lcm_porter', 'cobalt'))",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    let scans: i64 = agent
        .query_one(
            "SELECT pg_stat_get_xact_numscans('memory.messages_content_lcm_porter'::regclass)",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    agent.batch_execute("COMMIT").await.unwrap();
    found.sort();
    assert_eq!(found, [1501, 1502, 1503]);
    assert!(scans > 0);
}

#[tokio::test]
async fn an_agent_sees_none_of_another_agents_ctx_messages() {
    let database = support::database("ctx_agent_rows");
    let alpha = agent(&database, "alpha").await;
    place(&alpha, &["alpha only".to_owned()]).await;
    let beta = agent(&database, "beta").await;

    let read = async |client: &Client| -> [i64; 3] {
        let row = client
            .query_one(
                "SELECT (SELECT count(*) FROM ctx.messages WHERE content = 'alpha only'),
                        (SELECT count(*) FROM ctx.lcm_like_match(ARRAY['%alpha only%'])),
                        (SELECT count(*) FROM ctx.lcm_fts_match('messages_fts', to_tsquery('simple', 'alpha')))",
                &[],
            )
            .await
            .unwrap();
        [row.get(0), row.get(1), row.get(2)]
    };
    assert_eq!(read(&alpha).await, [1, 1, 1]);
    assert_eq!(read(&beta).await, [0, 0, 0]);
}

#[tokio::test]
async fn ctx_text_keys_order_and_walk_bytewise() {
    let database = support::database("ctx_bytewise_keys");
    let agent = agent(&database, "bytewise").await;
    let mut keys = [
        "33:0", "331:0", "3310:0", "332:0", "a-b", "a_b", "aB", "Ab", "ab", "a b", "é", "z",
    ]
    .map(str::to_owned);
    agent
        .execute(
            "INSERT INTO ctx.metadata (key, value) SELECT unnest($1::text[]), 'walk'",
            &[&keys.as_slice()],
        )
        .await
        .unwrap();
    keys.sort();

    let ordered: Vec<String> = agent
        .query(
            "SELECT key FROM ctx.metadata WHERE value = 'walk' ORDER BY key",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(ordered, keys);
    // LCM-X pages its keys with `> cursor ORDER BY key LIMIT n`; a locale order would skip or repeat keys.
    let (mut walked, mut cursor) = (Vec::<String>::new(), String::new());
    loop {
        let page: Vec<String> = agent
            .query(
                "SELECT key FROM ctx.metadata WHERE value = 'walk' AND key > $1 ORDER BY key LIMIT 3",
                &[&cursor],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect();
        let Some(last) = page.last() else { break };
        cursor = last.clone();
        walked.extend(page);
    }
    assert_eq!(walked, keys);
}

#[tokio::test]
async fn lcm_x_vectors_are_kept_in_vec_as_1024_wide_float32_and_deleted_with_their_rows() {
    let database = support::database("ctx_lcm_vectors");
    let agent = agent(&database, "vec").await;
    place(&agent, &["첫 문장. 두 번째 문장.".to_owned()]).await;
    agent
        .batch_execute(
            "INSERT INTO ctx.lcm_embedding_profile (identity_hash, provider, model_name, dim, dtype)
             VALUES ('h1', 'openai', 'qwen3-embedding-8b', 1024, 'float32'),
                    ('h8', 'openai', 'qwen3-embedding-8b', 1024, 'int8')",
        )
        .await
        .unwrap();
    const SUMMARY: &str = "ctx.lcm_embedding_vectors (embedded_id, identity_hash, vec)";
    const CHUNK: &str = "ctx.lcm_chunk_vectors (chunk_id, identity_hash, vec)";
    let write = async |into: &str, id: &str, profile: &str, width: i32| {
        agent
            .execute(
                &format!("INSERT INTO {into} VALUES ($1, $2, array_fill(0.5::real, ARRAY[$3::int])::vector)"),
                &[&id, &profile, &width],
            )
            .await
    };
    let embeddings = async || -> Vec<(String, String)> {
        agent
            .query("SELECT kind, model FROM vec.embeddings ORDER BY kind", &[])
            .await
            .unwrap()
            .iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect()
    };

    write(SUMMARY, "7", "h1", 1024).await.unwrap();
    for (profile, width) in [("h1", 8), ("h1", 1536), ("h8", 1024)] {
        let refused = write(SUMMARY, "7", profile, width).await.unwrap_err();
        assert_eq!(
            refused.code(),
            Some(&SqlState::INTEGRITY_CONSTRAINT_VIOLATION),
            "{profile} {width}"
        );
    }
    let read_back: bool = agent
        .query_one(
            "SELECT vec = array_fill(0.5::real, ARRAY[1024])::vector FROM ctx.lcm_embedding_vectors
             WHERE embedded_id = '7' AND identity_hash = 'h1'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(read_back);
    write(CHUNK, "1:1", "h1", 1024).await.unwrap();
    agent
        .batch_execute(
            "INSERT INTO ctx.lcm_chunk_meta (chunk_id, identity_hash, store_id, chunk_index, char_start, char_end,
                                             token_estimate, embedded_at, archived)
             VALUES ('1:1', 'h1', 1, 1, 6, 14, 3, 'now', 0)",
        )
        .await
        .unwrap();
    let model = "qwen3-embedding-8b".to_owned();
    assert_eq!(
        embeddings().await,
        [
            ("chunk".to_owned(), model.clone()),
            ("summary".to_owned(), model)
        ]
    );
    let chunk = agent
        .query_one(
            "SELECT c.source, c.chunk_index, c.text, c.message_ids = ARRAY[m.message_id]
             FROM vec.chunks AS c, memory.messages AS m WHERE m.uid = 'agent:vec:1'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        (
            chunk.get::<_, String>(0),
            chunk.get::<_, i32>(1),
            chunk.get::<_, String>(2),
            chunk.get::<_, bool>(3)
        ),
        ("lcm-x".to_owned(), 1, "두 번째 문장.".to_owned(), true)
    );

    agent
        .batch_execute(
            "DELETE FROM ctx.lcm_embedding_vectors WHERE embedded_id = '7' AND identity_hash = 'h1';
             DELETE FROM ctx.lcm_chunk_vectors WHERE chunk_id = '1:1' AND identity_hash = 'h1'",
        )
        .await
        .unwrap();
    assert_eq!(embeddings().await, []);
}
