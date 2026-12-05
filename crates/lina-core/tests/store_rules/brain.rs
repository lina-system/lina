//! The brain's store rules (migrations 0014, 0019, 0021): what is shared, what is an agent's own, and what only the
//! owner writes.

use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::{connect, support};

const BRAIN: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../services/store/migrations/0014_brain.sql"
));
const PROPOSALS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../services/store/migrations/0019_brain_proposals.sql"
));
const VECTOR: &str = "('[1' || repeat(',0', 1023) || ']')::vector";

async fn texts(client: &Client, sql: &str) -> Vec<String> {
    client
        .query(sql, &[])
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect()
}

async fn refused(client: &Client, sql: &str) -> SqlState {
    client
        .batch_execute(sql)
        .await
        .unwrap_err()
        .code()
        .unwrap()
        .clone()
}

#[tokio::test]
async fn migration_0014_applies_on_a_store_holding_memory_and_vector_rows_keeps_them_and_runs_again()
 {
    let database = support::database("brain_0014_populated");
    let owner = connect(&database.owner_dsn()).await;
    owner
        .batch_execute(&format!(
            "INSERT INTO memory.messages (uid, source, agent_id, role, content, content_sha256)
             VALUES ('agent:alpha:1', 'agent', 'alpha', 'user', 'hello',
                     encode(sha256(convert_to('hello', 'UTF8')), 'hex'));
             INSERT INTO vec.embeddings (kind, item_id, agent_id, model, dim, embedding)
             VALUES ('chunk', 1, 'alpha', 'm', 1024, {VECTOR});
             -- The store as it stood before 0014: no brain.
             DROP SCHEMA brain CASCADE;"
        ))
        .await
        .unwrap();
    let rows = "SELECT message_id::text || '|' || uid || '|' || content FROM memory.messages
                UNION ALL SELECT kind || '|' || agent_id FROM vec.embeddings";
    let before = texts(&owner, rows).await;

    owner.batch_execute(BRAIN).await.unwrap();
    owner.batch_execute(BRAIN).await.unwrap();

    assert_eq!(texts(&owner, rows).await, before);
    assert_eq!(
        texts(&owner, "SELECT count(*)::text FROM brain.pages").await,
        ["0"]
    );
}

#[tokio::test]
async fn migration_0019_keeps_an_older_proposal_in_its_new_shape_and_runs_again() {
    let database = support::database("brain_0019_older_proposal");
    let owner = connect(&database.owner_dsn()).await;
    let tables = "SELECT tablename::text FROM pg_tables WHERE schemaname = 'brain' ORDER BY 1";
    let before = texts(&owner, tables).await;
    // 0014's body gives the dropped table back in the shape it had before 0019.
    owner
        .batch_execute("DROP TABLE brain.proposals CASCADE")
        .await
        .unwrap();
    owner.batch_execute(BRAIN).await.unwrap();
    owner
        .batch_execute(
            "INSERT INTO brain.proposals (agent_id, kind, page_slug) VALUES ('alpha', 'merge', 'mina')",
        )
        .await
        .unwrap();

    owner.batch_execute(PROPOSALS).await.unwrap();
    owner.batch_execute(PROPOSALS).await.unwrap();

    assert_eq!(
        texts(
            &owner,
            "SELECT concat_ws('|', agent_id, phase, kind, target, status, grade) FROM brain.proposals"
        )
        .await,
        ["alpha|merge|merge|mina|proposed|external"]
    );
    assert_eq!(texts(&owner, tables).await, before);
}

#[tokio::test]
async fn a_page_frontmatter_holding_a_status_and_a_proposal_of_an_unknown_status_are_refused() {
    let database = support::database("brain_checks");
    let owner = connect(&database.owner_dsn()).await;

    assert_eq!(
        refused(
            &owner,
            r#"INSERT INTO brain.pages (slug, page_id, path, type, title, compiled_truth, content_sha256, frontmatter)
               VALUES ('x', 8, 'x.md', 'concept', 'x', '', 'x', '{"status": "open"}')"#
        )
        .await,
        SqlState::CHECK_VIOLATION
    );
    assert_eq!(
        refused(
            &owner,
            "INSERT INTO brain.proposals (agent_id, phase, kind, status) VALUES ('beta', 'x', 'x', 'open')"
        )
        .await,
        SqlState::CHECK_VIOLATION
    );
}

#[tokio::test]
async fn pages_page_vectors_and_extracted_lines_are_shared_and_read_only_and_proposals_are_an_agents_own()
 {
    let database = support::database("brain_shared_and_own");
    let owner = connect(&database.owner_dsn()).await;
    owner
        .batch_execute(&format!(
            "INSERT INTO brain.pages (slug, page_id, path, type, title, compiled_truth, content_sha256)
             VALUES ('미나', 7, 'people/미나.md', 'person', '미나', '', 'x');
             INSERT INTO vec.embeddings (kind, item_id, agent_id, model, dim, embedding)
             VALUES ('page', 7, '*', 'm', 1024, {VECTOR});
             INSERT INTO brain.proposals (agent_id, phase, kind, target)
             VALUES ('beta', 'consolidate', 'merge', '미나');"
        ))
        .await
        .unwrap();

    let alpha = connect(&database.app_dsn()).await;
    alpha
        .batch_execute("SET lina.agent_id = 'alpha'")
        .await
        .unwrap();
    assert_eq!(
        texts(&alpha, "SELECT slug FROM brain.pages").await,
        ["미나"]
    );
    assert_eq!(
        texts(&alpha, "SELECT kind || '|' || item_id FROM vec.embeddings").await,
        ["page|7"]
    );
    assert!(
        texts(&alpha, "SELECT agent_id FROM brain.proposals")
            .await
            .is_empty()
    );
    alpha
        .batch_execute(
            "INSERT INTO brain.proposals (agent_id, phase, kind) VALUES ('alpha', 'drift', 'timeline')",
        )
        .await
        .unwrap();
    assert_eq!(
        texts(&alpha, "SELECT agent_id FROM brain.proposals").await,
        ["alpha"]
    );
    assert!(
        texts(&alpha, "SELECT source_ref FROM brain.extracted")
            .await
            .is_empty()
    );

    for write in [
        "INSERT INTO brain.pages (slug, page_id, path, type, title, compiled_truth, content_sha256)
         VALUES ('y', 9, 'y.md', 'idea', 'y', '', 'y')"
            .to_owned(),
        format!(
            "INSERT INTO vec.embeddings (kind, item_id, agent_id, model, dim, embedding)
             VALUES ('page', 9, '*', 'm', 1024, {VECTOR})"
        ),
        "INSERT INTO brain.proposals (agent_id, phase, kind) VALUES ('beta', 'drift', 'timeline')"
            .to_owned(),
        "INSERT INTO brain.extracted (source_ref, outcome, page_slug) VALUES ('msg:messages:x', 'written', '미나')"
            .to_owned(),
    ] {
        assert_eq!(
            refused(&alpha, &write).await,
            SqlState::INSUFFICIENT_PRIVILEGE,
            "{write}"
        );
    }
}

#[tokio::test]
async fn a_page_vector_goes_when_its_page_goes_or_its_file_or_its_text_changes() {
    let database = support::database("brain_page_vector");
    let owner = connect(&database.owner_dsn()).await;
    let page_vector = format!(
        "INSERT INTO vec.embeddings (kind, item_id, agent_id, model, dim, embedding)
         VALUES ('page', 7, '*', 'm', 1024, {VECTOR})"
    );
    owner
        .batch_execute(&format!(
            "INSERT INTO brain.pages (slug, page_id, path, type, title, compiled_truth, content_sha256)
             VALUES ('미나', 7, 'people/미나.md', 'person', '미나', '', 'x');
             {page_vector};"
        ))
        .await
        .unwrap();
    let vectors = "SELECT count(*)::text FROM vec.embeddings WHERE kind = 'page'";

    owner
        .batch_execute("UPDATE brain.pages SET path = 'people/mina.md' WHERE slug = '미나'")
        .await
        .unwrap();
    assert_eq!(texts(&owner, vectors).await, ["1"]);
    // The vector is of the title and the compiled truth, so a new title drops it with the same file hash.
    owner
        .batch_execute(
            "UPDATE brain.pages SET title = 'Mina', content_sha256 = 'x' WHERE slug = '미나'",
        )
        .await
        .unwrap();
    assert_eq!(texts(&owner, vectors).await, ["0"]);
    owner.batch_execute(&page_vector).await.unwrap();
    owner
        .batch_execute("UPDATE brain.pages SET content_sha256 = 'y' WHERE slug = '미나'")
        .await
        .unwrap();
    assert_eq!(texts(&owner, vectors).await, ["0"]);
    owner.batch_execute(&page_vector).await.unwrap();
    owner
        .batch_execute("DELETE FROM brain.pages WHERE slug = '미나'")
        .await
        .unwrap();
    assert_eq!(texts(&owner, vectors).await, ["0"]);
}

#[tokio::test]
async fn an_agent_reads_only_its_own_cycle_counters_writes_no_cycle_and_never_touches_the_cycle_lock()
 {
    let database = support::database("brain_cycles");
    let owner = connect(&database.owner_dsn()).await;
    owner
        .batch_execute(
            "INSERT INTO brain.proposals (agent_id, phase, kind, status)
             VALUES ('alpha', 'merge', 'merge', 'accepted'), ('beta', 'drift', 'x', 'rejected');
             INSERT INTO brain.dream_cycles (agent_id, finished_at) VALUES ('alpha', now()), ('beta', now());",
        )
        .await
        .unwrap();

    let beta = connect(&database.app_dsn()).await;
    beta.batch_execute("SET lina.agent_id = 'beta'")
        .await
        .unwrap();
    assert_eq!(
        texts(
            &beta,
            "SELECT concat_ws('|', agent_id, phase, rejected, acceptance_rate) FROM brain.proposal_acceptance"
        )
        .await,
        ["beta|drift|1|0.000"]
    );
    assert_eq!(
        texts(&beta, "SELECT agent_id FROM brain.dream_metrics").await,
        ["beta"]
    );
    for statement in [
        "INSERT INTO brain.dream_cycles (agent_id) VALUES ('beta')",
        "SELECT * FROM brain.cycle_lock",
    ] {
        assert_eq!(
            refused(&beta, statement).await,
            SqlState::INSUFFICIENT_PRIVILEGE,
            "{statement}"
        );
    }
}
