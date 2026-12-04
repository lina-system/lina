use tokio_postgres::Client;

use crate::{connect, support};

const IDENTITY: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../services/store/migrations/0006_identity.sql"
));
const SPEAKER: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../services/store/migrations/0013_speaker.sql"
));

async fn speakers(owner: &Client) -> Vec<(String, String, Option<String>)> {
    owner
        .query(
            "SELECT uid, speaker, speaker_ref FROM memory.messages ORDER BY uid",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect()
}

fn speaker(uid: &str, kind: &str, reference: Option<&str>) -> (String, String, Option<String>) {
    (
        uid.to_owned(),
        kind.to_owned(),
        reference.map(str::to_owned),
    )
}

#[tokio::test]
async fn the_identity_migration_runs_again_on_a_migrated_store_without_change() {
    let database = support::database("identity_0006_again");
    let owner = connect(&database.owner_dsn()).await;
    let tables = async || -> Vec<String> {
        owner
            .query(
                "SELECT table_name::text FROM information_schema.tables
                 WHERE table_schema = 'memory' ORDER BY table_name",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect()
    };
    let before = tables().await;

    owner.batch_execute(IDENTITY).await.unwrap();
    owner.batch_execute(IDENTITY).await.unwrap();

    assert!(
        before.contains(&"identities".to_owned()) && before.contains(&"identity_keys".to_owned())
    );
    assert_eq!(tables().await, before);
}

#[tokio::test]
async fn the_speaker_migration_backfills_old_rows_by_their_stored_fields_alone_and_runs_again() {
    let database = support::database("identity_0013_backfill");
    let owner = connect(&database.owner_dsn()).await;
    // Rows as a store held them before 0013: no speaker, and no trigger to give them one.
    owner
        .batch_execute(
            "ALTER TABLE memory.messages DISABLE TRIGGER messages_speaker_by_rule;
             ALTER TABLE memory.messages ALTER COLUMN speaker DROP NOT NULL;
             INSERT INTO memory.messages (uid, source, agent_id, role, tool_name, author, native, content, content_sha256)
             VALUES ('agent:p:u1', 'agent', 'p', 'user', NULL, NULL, '{}', 'x', 'x'),
                    ('agent:p:a1', 'agent', 'p', 'assistant', NULL, NULL, '{}', 'x', 'x'),
                    ('agent:p:t1', 'agent', 'p', 'tool', 'web_search', NULL, '{}', 'x', 'x'),
                    ('agent:p:s1', 'agent', 'p', 'user', NULL, NULL, '{\"_compressed_summary\": true}', 'x', 'x'),
                    ('messages:x1', 'messages', NULL, 'user', NULL, 'kakao:k-1', '{}', 'x', 'x'),
                    ('heart:p:h1', 'heart', 'p', NULL, NULL, NULL,
                     '{\"evidence\": [\"agent:p:u1\", \"agent:p:a1\"]}', 'x', 'x'),
                    ('honcho:w:m1', 'agent', 'w', 'user', NULL, NULL, '{}', 'x', 'x')",
        )
        .await
        .unwrap();

    owner.batch_execute(SPEAKER).await.unwrap();
    let first = speakers(&owner).await;
    owner.batch_execute(SPEAKER).await.unwrap();

    assert_eq!(first, speakers(&owner).await);
    // A user turn's route is not stored, so its speaker stays unknown until lina-memory fills it.
    assert_eq!(
        first,
        [
            speaker("agent:p:a1", "agent", Some("agent:p")),
            speaker("agent:p:s1", "agent", Some("agent:p")),
            speaker("agent:p:t1", "outside", Some("tool:web_search")),
            speaker("agent:p:u1", "unknown", None),
            speaker("heart:p:h1", "agent", Some("agent:p")),
            speaker("honcho:w:m1", "unknown", None),
            speaker("messages:x1", "outside", Some("kakao:k-1")),
        ]
    );
    let derived = owner
        .query_one(
            "SELECT uid, source_speakers FROM memory.message_source_speakers",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        (derived.get(0), derived.get(1)),
        (
            "heart:p:h1".to_owned(),
            vec!["agent".to_owned(), "unknown".to_owned()]
        )
    );
    let author = owner
        .query_one(
            "SELECT k.source, k.key, k.identity_id, i.kind
             FROM memory.identity_keys AS k JOIN memory.identities AS i USING (identity_id)",
            &[],
        )
        .await
        .unwrap();
    // The id lina-memory's derived_id gives the handle, so the plugin and the backfill name the same person.
    assert_eq!(
        (author.get(0), author.get(1), author.get(2), author.get(3)),
        (
            "messenger_author".to_owned(),
            "kakao:k-1".to_owned(),
            "person:09450cf4ca5ea3b332bb".to_owned(),
            "person".to_owned()
        )
    );
}

#[tokio::test]
async fn a_row_written_without_a_speaker_gets_the_kind_its_stored_fields_decide() {
    let database = support::database("identity_speaker_trigger");
    let owner = connect(&database.owner_dsn()).await;

    owner
        .batch_execute(
            "INSERT INTO memory.messages (uid, source, agent_id, role, content, author, content_sha256)
             VALUES ('messages:x2', 'messages', NULL, 'user', 'hi', 'line:u-5', 'x'),
                    ('honcho:w:m2', 'agent', 'w', 'user', 'hi', NULL, 'x')",
        )
        .await
        .unwrap();

    assert_eq!(
        speakers(&owner).await,
        [
            speaker("honcho:w:m2", "unknown", None),
            speaker("messages:x2", "outside", Some("line:u-5")),
        ]
    );
}

#[tokio::test]
async fn a_summary_keeps_the_speakers_of_every_message_under_it_through_each_condensed_level() {
    let database = support::database("identity_summary_speakers");
    let owner = connect(&database.owner_dsn()).await;

    owner
        .batch_execute(
            "INSERT INTO memory.messages (uid, source, agent_id, role, speaker, content, content_sha256)
             VALUES ('agent:p:u9', 'agent', 'p', 'user', 'owner', 'x', 'x'),
                    ('agent:p:a9', 'agent', 'p', 'assistant', NULL, 'x', 'x');
             INSERT INTO ctx.lcm_messages (agent_id, store_id, session_id, text_uid, content_sha256, timestamp)
             VALUES ('p', 1, 's', 'agent:p:u9', 'x', 0), ('p', 2, 's', 'agent:p:a9', 'x', 0);
             INSERT INTO ctx.summary_nodes (agent_id, node_id, session_id, depth, summary, source_ids, source_type,
                                            created_at)
             VALUES ('p', 10, 's', 0, 'x', '[1]', 'messages', 0),
                    ('p', 11, 's', 0, 'x', '[2]', 'messages', 0),
                    ('p', 12, 's', 1, 'x', '[10, 11]', 'nodes', 0)",
        )
        .await
        .unwrap();

    let nodes: Vec<(i64, Vec<String>)> = owner
        .query(
            "SELECT node_id, source_speakers FROM ctx.summary_speakers ORDER BY node_id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    assert_eq!(
        nodes,
        [
            (10, vec!["owner".to_owned()]),
            (11, vec!["agent".to_owned()]),
            (12, vec!["agent".to_owned(), "owner".to_owned()]),
        ]
    );
}
