//! The brain's lines and its private and shared pages (lina#1032), at the store: an agent reads the shared pages and
//! lines and its own private ones, never another agent's, and the reshape moves the timeline rows into lines.

mod support;

use std::process::Command;

use lina_core::store::{AgentId, Store, StoreError, Transaction};
use support::Database;
use tokio_postgres::types::FromSql;
use tokio_postgres::{Client, NoTls};

/// A connection as the store's owner, which row-level security does not limit.
async fn owner(database: &Database) -> Client {
    let (owner, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    owner
}

/// What one agent reads of the brain: its search for the person and the peach, and what `open` reads, the rows of
/// the three tables. Sorted, so the order of the rows does not matter.
#[derive(Debug, PartialEq)]
struct Seen {
    backend: i32,
    found: Vec<String>,
    pages: Vec<String>,
    lines: Vec<i64>,
    sources: Vec<i64>,
}

/// The first column of what `sql` returns, sorted.
async fn sorted<T: for<'a> FromSql<'a> + Ord>(
    transaction: &Transaction<'_>,
    sql: &str,
) -> Result<Vec<T>, StoreError> {
    let mut values: Vec<T> = transaction
        .query(sql, &[])
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect();
    values.sort();
    Ok(values)
}

async fn seen(store: &Store, agent: &AgentId) -> Seen {
    store
        .scoped(agent, async |transaction| {
            Ok(Seen {
                backend: transaction
                    .query_one("SELECT pg_backend_pid()", &[])
                    .await?
                    .get(0),
                found: sorted(
                    transaction,
                    "SELECT ref FROM memory.search(ARRAY['복숭아', 'owner'], 50)",
                )
                .await?,
                pages: sorted(transaction, "SELECT slug FROM brain.pages").await?,
                lines: sorted(transaction, "SELECT line_id FROM brain.lines").await?,
                sources: sorted(transaction, "SELECT line_id FROM brain.line_sources").await?,
            })
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn on_one_connection_an_agent_reads_the_shared_page_and_line_and_nothing_of_another_agents_private_ones()
 {
    let database = support::database("brain_private");
    for agent in ["a", "b"] {
        database.lina_core(&["agent", "set", agent, "--model", "test-model"]);
    }
    owner(&database)
        .await
        .execute(
            "INSERT INTO memory.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts)
             VALUES ('a:peach', 'agent', 'a', 'user', 'owner', 'agent', '복숭아를 좋아해', 'x', now())",
            &[],
        )
        .await
        .unwrap();
    // One connection, so every scope below runs on the same backend process.
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let (a, b) = (AgentId::new("a"), AgentId::new("b"));

    let (backend, shared, private) = store
        .scoped(&a, async |transaction| {
            let mut lines = Vec::new();
            for (private, text) in [(false, "복숭아를 좋아한다"), (true, "우리는 복숭아 농장에 갔다")] {
                let line: i64 = transaction
                    .query_one(
                        "SELECT brain.add_line(brain.person_page('owner', $1), NULL, current_date, $2,
                                               ARRAY(SELECT message_id FROM memory.messages WHERE uid = 'a:peach'))",
                        &[&private, &text],
                    )
                    .await?
                    .get(0);
                lines.push(line);
            }
            let backend: i32 = transaction
                .query_one("SELECT pg_backend_pid()", &[])
                .await?
                .get(0);
            Ok((backend, lines[0], lines[1]))
        })
        .await
        .unwrap();

    assert_eq!(
        seen(&store, &b).await,
        Seen {
            backend,
            found: vec![format!("line:{shared}"), "page:person:owner".to_owned()],
            pages: vec!["person:owner".to_owned()],
            lines: vec![shared],
            sources: vec![shared],
        }
    );
    assert_eq!(
        seen(&store, &a).await,
        Seen {
            backend,
            found: vec![
                format!("line:{shared}"),
                format!("line:{private}"),
                "msg:a:peach".to_owned(),
                "page:person:owner".to_owned(),
                "page:person:owner@a".to_owned(),
            ],
            pages: vec!["person:owner".to_owned(), "person:owner@a".to_owned()],
            lines: vec![shared, private],
            sources: vec![shared, private],
        }
    );
}

/// The Rollback of 0074_brain_lines.sql, after memory.search is as in 0068 again.
const ROLLBACK: &str = "DROP FUNCTION brain.person_page(text, boolean), brain.add_line(text, text, date, text, bigint[]),
        brain.index(text, jsonb);
    DROP TABLE brain.line_sources, brain.lines;
    DROP FUNCTION brain.line_sources_drop_line();
    DROP INDEX brain.pages_grams;
    DELETE FROM brain.pages WHERE root_id IS NULL;
    ALTER TABLE brain.pages NO FORCE ROW LEVEL SECURITY, DISABLE ROW LEVEL SECURITY, DROP COLUMN agent_id CASCADE,
        DROP COLUMN person, DROP COLUMN compiled_at, ALTER COLUMN page_id DROP DEFAULT,
        ALTER COLUMN root_id SET NOT NULL, ALTER COLUMN path SET NOT NULL, ALTER COLUMN content_sha256 SET NOT NULL;
    DROP SEQUENCE brain.page_ids;
    DELETE FROM memory.refine_marks WHERE refiner = 'index';";

/// The migration whose memory.search the Rollback recreates first.
const SUMMARIES: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../services/store/migrations/0068_memory_summaries.sql"
));

#[tokio::test]
async fn the_reshape_moves_the_timeline_into_lines_and_gives_a_line_citing_a_stored_message_its_source()
 {
    let database = support::database("brain_reshape");
    let owner = owner(&database).await;
    let search = &SUMMARIES[SUMMARIES
        .find("CREATE OR REPLACE FUNCTION memory.search")
        .unwrap()..];
    owner.batch_execute(search).await.unwrap();
    owner.batch_execute(ROLLBACK).await.unwrap();
    owner
        .batch_execute(
            "DELETE FROM memory.schema_migrations WHERE version = '0074';
            INSERT INTO memory.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts)
                VALUES ('a:peach', 'agent', 'a', 'user', 'owner', 'agent', '복숭아를 좋아해', 'x', now());
            WITH root AS (INSERT INTO brain.roots (path, mapping) VALUES ('wiki', '{}') RETURNING root_id),
            page AS (
                INSERT INTO brain.pages (slug, page_id, root_id, path, type, title, compiled_truth, content_sha256)
                SELECT 'peach', 7, root_id, 'peach.md', 'concept', 'Peach', 'A fruit.', 'x' FROM root
                RETURNING root_id)
            INSERT INTO brain.timeline (page_slug, root_id, path, line, entry_date, grade, source_ref, text)
            SELECT 'peach', root_id, 'peach.md', entry.line, entry.at::date, entry.grade, entry.ref, entry.text
            FROM page, (VALUES (8, '2026-01-02', 'owner', 'msg:a:peach', 'likes peaches'),
                               (9, '2026-01-03', 'agent', 'page:plum', 'saw a plum'),
                               (10, NULL, 'external', NULL, 'heard of a farm'))
                AS entry (line, at, grade, ref, text);",
        )
        .await
        .unwrap();

    let migrated = Command::new(env!("CARGO_BIN_EXE_lina-core"))
        .arg("migrate")
        .env("LINA_STORE_OWNER_DSN", database.owner_dsn())
        .output()
        .unwrap();
    assert!(migrated.status.success(), "{migrated:?}");

    let today: String = owner
        .query_one("SELECT current_date::text", &[])
        .await
        .unwrap()
        .get(0);
    let lines: Vec<(String, String, String, bool)> = owner
        .query(
            "SELECT text, grade, at::text, in_file FROM brain.lines WHERE page_slug = 'peach' ORDER BY at",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
        .collect();
    let line = |text: &str, grade: &str, at: &str| {
        (text.to_owned(), grade.to_owned(), at.to_owned(), true)
    };
    assert_eq!(
        lines,
        [
            line("likes peaches", "owner", "2026-01-02"),
            line("saw a plum", "agent", "2026-01-03"),
            line("heard of a farm", "external", &today),
        ]
    );
    let sourced: Vec<(String, String)> = owner
        .query(
            "SELECT l.text, m.uid FROM brain.line_sources AS s
             JOIN brain.lines AS l USING (line_id) JOIN memory.messages AS m USING (message_id)",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    assert_eq!(
        sourced,
        [("likes peaches".to_owned(), "a:peach".to_owned())]
    );
}
