//! The lexical leg of the one search (lina#1083), at the store: memory.search finds what a plain scan of the caller's
//! own and the shared rows finds, from the gram index, and never a row of another agent.

mod support;

use lina_core::store::{AgentId, Store};
use support::Database;
use tokio_postgres::{Client, NoTls};

/// A database with the agents a and b, whose rows the tests keep apart.
fn database_with_agents(name: &str) -> Database {
    let database = support::database(name);
    for agent in ["a", "b"] {
        database.lina_core(&["agent", "set", agent, "--model", "test-model"]);
    }
    database
}

/// A connection as the store's owner, which row-level security does not limit.
async fn owner(database: &Database) -> Client {
    let (owner, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    owner
}

/// One message row. A shared row belongs to no agent: its agent is `*` and its scope `agents`.
async fn insert(owner: &Client, uid: &str, agent: &str, role: &str, content: &str, nfd: bool) {
    let scope = if agent == "*" { "agents" } else { "agent" };
    owner
        .execute(
            "INSERT INTO memory.messages (uid, source, agent_id, role, scope, content, content_sha256, ts)
             VALUES ($1, 'agent', $2, $3, $4, CASE WHEN $6 THEN normalize($5, NFD) ELSE $5 END, 'x', now())",
            &[&uid, &agent, &role, &scope, &content, &nfd],
        )
        .await
        .unwrap();
}

/// A corpus where each term below matches a few dozen rows, of which only some are the caller's to read, in a table
/// large enough that the planner has a real choice between the gram index and a scan.
async fn corpus(owner: &Client) {
    let rows = [
        ("a:canned", "a", "user", "복숭아통조림을 샀다", false),
        (
            "a:particle",
            "a",
            "assistant",
            "어제 복숭아를 먹었다",
            false,
        ),
        ("a:blossom", "a", "user", "숭아꽃이 핀 길", false),
        ("a:orange", "a", "user", "귤 한 상자와 감귤 농장", false),
        // Folded to NFC, so it is found as the composed text is.
        ("a:decomposed", "a", "user", "복숭아통조림", true),
        ("a:spaced", "a", "user", "복 숭 아 통조림", false),
        ("*:fruit", "*", "user", "복숭아와 귤을 팔았다", false),
        ("b:canned", "b", "user", "복숭아통조림 b의 것", false),
        ("b:orange", "b", "user", "귤 b의 것", false),
        ("b:blossom", "b", "user", "숭아 b의 것", false),
        // A tool row only echoes a tool's output: never searched, a shared one included.
        ("a:tool", "a", "tool", "복숭아 귤 숭아 tool output", false),
        (
            "*:tool",
            "*",
            "tool",
            "복숭아 귤 숭아 shared tool output",
            false,
        ),
        (
            "a:forgotten",
            "a",
            "user",
            "복숭아 귤 숭아 forgotten",
            false,
        ),
    ];
    for (uid, agent, role, content, nfd) in rows {
        insert(owner, uid, agent, role, content, nfd).await;
    }
    owner
        .batch_execute(
            "UPDATE memory.messages SET forgotten_at = now() WHERE uid = 'a:forgotten';
            -- Longer than the gram index holds, with the terms past its 20,000th character.
            INSERT INTO memory.messages (uid, source, agent_id, role, scope, content, content_sha256, ts)
                VALUES ('a:long', 'agent', 'a', 'assistant', 'agent', repeat('x ', 15000) || '복숭아통조림 귤', 'x', now());
            INSERT INTO memory.messages (uid, source, agent_id, role, scope, content, content_sha256, ts)
                SELECT 'bulk:' || who || ':' || i, 'agent', who, 'user', 'agent',
                       i || '번째 귤 복숭아통조림 ' || who, 'x', now()
                FROM generate_series(1, 12) AS i, unnest(ARRAY['a', 'b']) AS who;
            INSERT INTO memory.messages (uid, source, agent_id, role, scope, content, content_sha256, ts)
                SELECT 'filler:' || i, 'agent', CASE WHEN i % 2 = 0 THEN 'a' ELSE 'b' END, 'user', 'agent',
                       repeat(md5(i::text), 4), 'x', now()
                FROM generate_series(1, 6000) AS i;
            ANALYZE memory.messages;",
        )
        .await
        .unwrap();
}

/// The uids of agent a's own and the shared rows that hold `term` once folded, by a scan of the table.
async fn scanned(owner: &Client, term: &str) -> Vec<String> {
    let mut uids: Vec<String> = owner
        .query(
            "SELECT uid FROM memory.messages
             WHERE (agent_id = 'a' OR scope = 'agents') AND role IS DISTINCT FROM 'tool' AND forgotten_at IS NULL
                 AND strpos(lower(normalize(content, NFC)), $1) > 0",
            &[&term],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    uids.sort();
    uids
}

/// The uids memory.search returns for `query` to `agent`, through the app's own connection.
async fn found(store: &Store, agent: &AgentId, query: &str) -> Vec<String> {
    let mut uids: Vec<String> = store
        .scoped(agent, async |transaction| {
            let rows = transaction
                .query(
                    "SELECT ref FROM memory.search(ARRAY[$1]::text[], NULL, NULL, 50)",
                    &[&query],
                )
                .await?;
            Ok(rows
                .iter()
                .map(|row| {
                    let reference: String = row.get(0);
                    reference.strip_prefix("msg:").unwrap().to_owned()
                })
                .collect())
        })
        .await
        .unwrap();
    uids.sort();
    uids
}

#[tokio::test]
async fn a_search_finds_the_rows_a_plain_scan_finds_for_short_terms_compound_words_and_particles() {
    let database = database_with_agents("search_scan");
    let owner = owner(&database).await;
    corpus(&owner).await;
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let agent = AgentId::new("a");

    // The query as typed, and the term it is matched as: a particle is dropped from a word of three characters.
    for (query, term, own) in [
        ("귤", "귤", "a:orange"),
        ("숭아", "숭아", "a:decomposed"),
        ("복숭아를", "복숭아", "a:decomposed"),
    ] {
        let expected = scanned(&owner, term).await;
        assert!(
            (10..50).contains(&expected.len()),
            "{term} should match a few dozen rows"
        );
        // The scan is not vacuous: it holds a shared row and an own row, and none it must hide.
        for visible in ["*:fruit", "a:long", own] {
            assert!(
                expected.contains(&visible.to_owned()),
                "{visible} not in the scan of {term}"
            );
        }
        for hidden in [
            "b:canned",
            "b:orange",
            "b:blossom",
            "a:tool",
            "*:tool",
            "a:forgotten",
        ] {
            assert!(
                !expected.contains(&hidden.to_owned()),
                "{hidden} in the scan of {term}"
            );
        }
        assert_eq!(found(&store, &agent, query).await, expected, "{query}");
    }
}

/// How often the gram index has answered a scan, as the owner's later statement reads it.
async fn index_scans(owner: &Client) -> i64 {
    owner
        .query_one(
            "SELECT idx_scan FROM pg_stat_user_indexes
             WHERE schemaname = 'memory' AND indexrelname = 'messages_grams'",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

#[tokio::test]
async fn a_search_for_a_short_term_a_compound_word_or_a_particle_word_is_answered_from_the_gram_index()
 {
    let database = database_with_agents("search_index");
    let owner = owner(&database).await;
    corpus(&owner).await;
    owner
        .batch_execute("SET lina.agent_id = 'a'")
        .await
        .unwrap();

    for query in ["귤", "숭아", "복숭아를"] {
        let before = index_scans(&owner).await;
        let rows = owner
            .query(
                "SELECT ref FROM memory.search(ARRAY[$1]::text[], NULL, NULL, 50)",
                &[&query],
            )
            .await
            .unwrap();
        assert!(!rows.is_empty(), "{query} found nothing");
        owner
            .batch_execute("SELECT pg_stat_force_next_flush()")
            .await
            .unwrap();
        assert!(
            index_scans(&owner).await > before,
            "{query} was not answered from the gram index"
        );
    }
}

#[tokio::test]
async fn on_one_connection_a_search_never_returns_another_agents_row_but_returns_the_shared_one() {
    let database = database_with_agents("search_scope");
    let owner = owner(&database).await;
    insert(&owner, "a:peach", "a", "user", "복숭아 a의 것", false).await;
    insert(&owner, "b:peach", "b", "user", "복숭아 b의 것", false).await;
    insert(&owner, "*:peach", "*", "user", "복숭아 모두의 것", false).await;
    // One connection, so both scopes below run on the same backend process.
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();

    let read = async |agent: &str| {
        store
            .scoped(&AgentId::new(agent), async |transaction| {
                let backend: i32 = transaction
                    .query_one("SELECT pg_backend_pid()", &[])
                    .await?
                    .get(0);
                let rows = transaction
                    .query(
                        "SELECT ref FROM memory.search(ARRAY['복숭아'], NULL, NULL, 50) ORDER BY ref COLLATE \"C\"",
                        &[],
                    )
                    .await?;
                Ok((
                    backend,
                    rows.iter()
                        .map(|row| row.get::<_, String>(0))
                        .collect::<Vec<_>>(),
                ))
            })
            .await
            .unwrap()
    };
    let (backend_a, as_a) = read("a").await;
    let (backend_b, as_b) = read("b").await;

    assert_eq!(backend_a, backend_b);
    assert_eq!(as_a, ["msg:*:peach", "msg:a:peach"]);
    assert_eq!(as_b, ["msg:*:peach", "msg:b:peach"]);
}

/// A 1024-wide vector as text, zero but for the given values from its first axis on.
fn vector(head: &[f32]) -> String {
    let mut values = vec![0.0_f32; 1024];
    values[..head.len()].copy_from_slice(head);
    format!("{values:?}")
}

#[tokio::test]
async fn on_one_connection_the_vector_leg_never_returns_another_agents_row_but_returns_the_shared_one()
 {
    let database = database_with_agents("search_vector_scope");
    let owner = owner(&database).await;
    insert(&owner, "a:peach", "a", "user", "복숭아 a의 것", false).await;
    insert(&owner, "*:peach", "*", "user", "복숭아 모두의 것", false).await;
    // a's own message that is shared with every agent: b reads it, so b finds it by meaning too.
    owner
        .execute(
            "INSERT INTO memory.messages (uid, source, agent_id, role, scope, content, content_sha256, ts)
             VALUES ('a:plum', 'agent', 'a', 'user', 'agents', '자두 모두가 읽는 a의 것', 'x', now())",
            &[],
        )
        .await
        .unwrap();
    // One connection, so both scopes below run on the same backend process.
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let query = vector(&[1.0]);
    for (uid, embedding) in [
        ("a:peach", &query),
        ("*:peach", &vector(&[0.6, 0.8])),
        ("a:plum", &vector(&[0.0, 1.0])),
    ] {
        let message: i64 = owner
            .query_one(
                "SELECT message_id FROM memory.messages WHERE uid = $1",
                &[&uid],
            )
            .await
            .unwrap()
            .get(0);
        store
            .scoped(&AgentId::new("a"), async |transaction| {
                transaction
                    .execute(
                        "SELECT vec.put('msg', $1, 'm', $2::text::vector, md5(content))
                         FROM memory.messages WHERE message_id = $1",
                        &[&message, embedding],
                    )
                    .await?;
                Ok(())
            })
            .await
            .unwrap();
    }

    // A term no row holds, so every hit comes from the vector leg, in its order.
    let read = async |agent: &str| {
        store
            .scoped(&AgentId::new(agent), async |transaction| {
                let rows = transaction
                    .query(
                        "SELECT ref FROM memory.search(ARRAY['귤'], $1::text::vector, 'm', 50)",
                        &[&query],
                    )
                    .await?;
                Ok(rows
                    .iter()
                    .map(|row| row.get::<_, String>(0))
                    .collect::<Vec<_>>())
            })
            .await
            .unwrap()
    };

    assert_eq!(read("b").await, ["msg:*:peach", "msg:a:plum"]);
    assert_eq!(
        read("a").await,
        ["msg:a:peach", "msg:*:peach", "msg:a:plum"]
    );
}

/// A language collation passes over the punctuation of a reference, so it puts `xa` before `x-b`; byte order puts
/// `x-b` first. The hits below tie on everything before the reference, on each place the search compares one.
#[tokio::test]
async fn hits_that_tie_come_in_the_byte_order_of_their_references_whatever_the_databases_collation()
{
    let database = database_with_agents("search_tie_order");
    let owner = owner(&database).await;
    for (uid, content) in [
        ("a:x-b", "자두 하나"),
        ("a:xa", "자두 둘"),
        ("a:y-b", "귤 하나"),
        ("a:ya", "자두 셋"),
    ] {
        owner
            .execute(
                "INSERT INTO memory.messages (uid, source, agent_id, role, scope, content, content_sha256, ts)
                 VALUES ($1, 'agent', 'a', 'user', 'agent', $2, 'x', '2026-01-01T00:00:00Z')",
                &[&uid, &content],
            )
            .await
            .unwrap();
    }
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let near = vector(&[1.0]);
    let far = vector(&[0.0, 1.0]);
    let search = async |term: &str, query: &str| {
        store
            .scoped(&AgentId::new("a"), async |transaction| {
                for (uid, embedding) in [("a:x-b", &near), ("a:xa", &near), ("a:ya", &far)] {
                    transaction
                        .execute(
                            "SELECT vec.put('msg', message_id, 'm', $2::text::vector, md5(content))
                             FROM memory.messages WHERE uid = $1",
                            &[&uid, embedding],
                        )
                        .await?;
                }
                let rows = transaction
                    .query(
                        "SELECT ref FROM memory.search(ARRAY[$1], $2::text::vector, 'm', 2)",
                        &[&term, &query],
                    )
                    .await?;
                Ok(rows
                    .iter()
                    .map(|row| row.get::<_, String>(0))
                    .collect::<Vec<_>>())
            })
            .await
            .unwrap()
    };

    // No row holds the term and two rows are equally near: the vector leg ranks them by their references.
    assert_eq!(search("포도", &near).await, ["msg:a:x-b", "msg:a:xa"]);
    // One row is first by the term and another first by meaning, so their scores are equal: the final order.
    assert_eq!(search("귤", &far).await, ["msg:a:y-b", "msg:a:ya"]);
}
