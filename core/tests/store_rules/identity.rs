use tokio_postgres::Client;

use crate::{exec, open_owner, q3};

async fn speakers(owner: &Client) -> Vec<(String, String, Option<String>)> {
    q3(
        owner,
        "SELECT uid, speaker, speaker_ref FROM talk.messages ORDER BY uid",
        &[],
    )
    .await
}

fn speaker(uid: &str, kind: &str, reference: Option<&str>) -> (String, String, Option<String>) {
    (uid.into(), kind.into(), reference.map(str::to_owned))
}

#[tokio::test]
async fn a_row_written_without_a_speaker_gets_the_kind_its_stored_fields_decide() {
    let (_db, owner) = open_owner("identity_speaker_trigger").await;
    exec(&owner, "INSERT INTO talk.messages (uid, source, agent_id, role, content, author, content_sha256) VALUES ('messages:x2', 'messages', NULL, 'user', 'hi', 'line:u-5', 'x'), ('honcho:w:m2', 'agent', 'w', 'user', 'hi', NULL, 'x')").await;
    assert_eq!(
        speakers(&owner).await,
        [
            speaker("honcho:w:m2", "unknown", None),
            speaker("messages:x2", "outside", Some("line:u-5"))
        ]
    );
}
