use tokio_postgres::Client;

use crate::{check, exec, open_owner, q2, q3, query_strs, r2, r4};

const IDENTITY: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../services/store/migrations/0006_identity.sql"
));
const SPEAKER: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../services/store/migrations/0013_speaker.sql"
));

async fn speakers(owner: &Client) -> Vec<(String, String, Option<String>)> {
    q3(
        owner,
        "SELECT uid, speaker, speaker_ref FROM memory.messages ORDER BY uid",
        &[],
    )
    .await
}

fn speaker(uid: &str, kind: &str, reference: Option<&str>) -> (String, String, Option<String>) {
    (uid.into(), kind.into(), reference.map(str::to_owned))
}

#[tokio::test]
async fn the_identity_migration_runs_again_on_a_migrated_store_without_change() {
    let (_db, owner) = open_owner("identity_0006_again").await;
    let q = "SELECT table_name::text FROM information_schema.tables WHERE table_schema = 'memory' ORDER BY table_name";
    let before = query_strs(&owner, q).await;
    exec(&owner, IDENTITY).await;
    exec(&owner, IDENTITY).await;
    check! {
        before.contains(&"identities".into()) && before.contains(&"identity_keys".into()) => true;
        query_strs(&owner, q).await => before;
    }
}

#[tokio::test]
async fn the_speaker_migration_backfills_old_rows_by_their_stored_fields_alone_and_runs_again() {
    let (_db, owner) = open_owner("identity_0013_backfill").await;
    exec(&owner, "ALTER TABLE memory.messages DISABLE TRIGGER messages_speaker_by_rule; ALTER TABLE memory.messages ALTER COLUMN speaker DROP NOT NULL;
        INSERT INTO memory.messages (uid, source, agent_id, role, tool_name, author, native, content, content_sha256) VALUES
        ('agent:p:u1', 'agent', 'p', 'user', NULL, NULL, '{}', 'x', 'x'), ('agent:p:a1', 'agent', 'p', 'assistant', NULL, NULL, '{}', 'x', 'x'),
        ('agent:p:t1', 'agent', 'p', 'tool', 'web_search', NULL, '{}', 'x', 'x'), ('agent:p:s1', 'agent', 'p', 'user', NULL, NULL, '{\"_compressed_summary\": true}', 'x', 'x'),
        ('messages:x1', 'messages', NULL, 'user', NULL, 'kakao:k-1', '{}', 'x', 'x'),
        ('heart:p:h1', 'heart', 'p', NULL, NULL, NULL, '{\"evidence\": [\"agent:p:u1\", \"agent:p:a1\"]}', 'x', 'x'),
        ('honcho:w:m1', 'agent', 'w', 'user', NULL, NULL, '{}', 'x', 'x')").await;
    exec(&owner, SPEAKER).await;
    let first = speakers(&owner).await;
    exec(&owner, SPEAKER).await;
    let want = [
        speaker("agent:p:a1", "agent", Some("agent:p")),
        speaker("agent:p:s1", "agent", Some("agent:p")),
        speaker("agent:p:t1", "outside", Some("tool:web_search")),
        speaker("agent:p:u1", "unknown", None),
        speaker("heart:p:h1", "agent", Some("agent:p")),
        speaker("honcho:w:m1", "unknown", None),
        speaker("messages:x1", "outside", Some("kakao:k-1")),
    ];
    let q_auth = "SELECT k.source, k.key, k.identity_id, i.kind FROM memory.identity_keys AS k JOIN memory.identities AS i USING (identity_id)";
    check! {
        speakers(&owner).await => first;
        first => want;
        r2::<String, Vec<String>>(&owner, "SELECT uid, source_speakers FROM memory.message_source_speakers", &[]).await => ("heart:p:h1".into(), vec!["agent".into(), "unknown".into()]);
        r4::<String, String, String, String>(&owner, q_auth, &[]).await => ("messenger_author".into(), "kakao:k-1".into(), "person:09450cf4ca5ea3b332bb".into(), "person".into());
    }
}

#[tokio::test]
async fn a_row_written_without_a_speaker_gets_the_kind_its_stored_fields_decide() {
    let (_db, owner) = open_owner("identity_speaker_trigger").await;
    exec(&owner, "INSERT INTO memory.messages (uid, source, agent_id, role, content, author, content_sha256) VALUES ('messages:x2', 'messages', NULL, 'user', 'hi', 'line:u-5', 'x'), ('honcho:w:m2', 'agent', 'w', 'user', 'hi', NULL, 'x')").await;
    assert_eq!(
        speakers(&owner).await,
        [
            speaker("honcho:w:m2", "unknown", None),
            speaker("messages:x2", "outside", Some("line:u-5"))
        ]
    );
}

#[tokio::test]
async fn a_summary_keeps_the_speakers_of_every_message_under_it_through_each_condensed_level() {
    let (_db, owner) = open_owner("identity_summary_speakers").await;
    exec(&owner, "INSERT INTO memory.messages (uid, source, agent_id, role, speaker, content, content_sha256) VALUES ('agent:p:u9', 'agent', 'p', 'user', 'owner', 'x', 'x'), ('agent:p:a9', 'agent', 'p', 'assistant', NULL, 'x', 'x');
        INSERT INTO ctx.lcm_messages (agent_id, store_id, session_id, text_uid, content_sha256, timestamp) VALUES ('p', 1, 's', 'agent:p:u9', 'x', 0), ('p', 2, 's', 'agent:p:a9', 'x', 0);
        INSERT INTO ctx.summary_nodes (agent_id, node_id, session_id, depth, summary, source_ids, source_type, created_at) VALUES ('p', 10, 's', 0, 'x', '[1]', 'messages', 0), ('p', 11, 's', 0, 'x', '[2]', 'messages', 0), ('p', 12, 's', 1, 'x', '[10, 11]', 'nodes', 0)").await;
    let nodes: Vec<(i64, Vec<String>)> = q2(
        &owner,
        "SELECT node_id, source_speakers FROM ctx.summary_speakers ORDER BY node_id",
        &[],
    )
    .await;
    assert_eq!(
        nodes,
        [
            (10, vec!["owner".into()]),
            (11, vec!["agent".into()]),
            (12, vec!["agent".into(), "owner".into()])
        ]
    );
}
