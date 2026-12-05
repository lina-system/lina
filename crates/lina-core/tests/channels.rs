//! Channel messages (lina#1468): `lina-core keep channels` takes in an invented export of two channels. Each message
//! is stored once, a second read writes nothing, a changed message updates its own row, and intake links no account
//! to a person.

mod support;

use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};

const EXPORT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/channels/two-channels.jsonl"
);

/// Every message as a reader of the store sees it, in message_id order.
const MESSAGES: &str =
    "SELECT m.message_id, own.channel, r.key, m.key, s.key, m.ts::text, m.text, m.attachments
     FROM channel.messages m
     JOIN channel.rooms r USING (room_id)
     JOIN channel.accounts own ON own.account_id = r.account_id
     JOIN channel.accounts s ON s.account_id = m.sender
     ORDER BY m.message_id";

type Message = (i64, String, String, String, String, String, String, Value);

async fn owner(database: &support::Database) -> Client {
    let (client, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
}

async fn messages(client: &Client) -> Vec<Message> {
    client
        .query(MESSAGES, &[])
        .await
        .unwrap()
        .iter()
        .map(|row| {
            (
                row.get(0),
                row.get(1),
                row.get(2),
                row.get(3),
                row.get(4),
                row.get(5),
                row.get(6),
                row.get(7),
            )
        })
        .collect()
}

#[tokio::test]
async fn an_export_taken_in_twice_stores_each_message_once_and_a_change_updates_its_row() {
    let database = support::database("channel_intake");
    let export = fs::read_to_string(EXPORT).unwrap();
    let lines = export.lines().count();
    let keep = |path: &str| database.lina_core(&["keep", "channels", path]);

    assert_eq!(
        keep(EXPORT).trim(),
        format!("lina-core: read {lines} messages, wrote {lines} rows")
    );
    let client = owner(&database).await;
    let first = messages(&client).await;
    assert_eq!(first.len(), lines);
    let channels = client
        .query_one(
            "SELECT count(DISTINCT a.channel) FROM channel.messages JOIN channel.rooms USING (room_id)
             JOIN channel.accounts a USING (account_id)",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(channels.get::<_, i64>(0), 2);
    let read = client
        .query_one(
            "SELECT own.channel, own.key, r.key, s.key, s.name, m.ts = '2026-11-12T19:04:00+09:00', m.text
             FROM channel.messages m JOIN channel.rooms r USING (room_id)
             JOIN channel.accounts own ON own.account_id = r.account_id
             JOIN channel.accounts s ON s.account_id = m.sender
             WHERE r.key = 'r-mira' AND m.key = 'm1'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        (
            read.get::<_, String>(0),
            read.get::<_, String>(1),
            read.get::<_, String>(2),
            read.get::<_, String>(3),
            read.get::<_, String>(4),
            read.get::<_, bool>(5),
            read.get::<_, String>(6),
        ),
        (
            "talk".to_owned(),
            "t-rin".to_owned(),
            "r-mira".to_owned(),
            "t-mira".to_owned(),
            "Mira Solen".to_owned(),
            true,
            "이번 주말에 시간 괜찮아?".to_owned(),
        )
    );

    assert_eq!(
        keep(EXPORT).trim(),
        format!("lina-core: read {lines} messages, wrote 0 rows")
    );
    assert_eq!(messages(&client).await, first);

    let changed = Path::new(env!("CARGO_TARGET_TMPDIR")).join("channel_intake_changed.jsonl");
    fs::write(
        &changed,
        export.replace("이번 주말에 시간 괜찮아?", "이번 주 일요일은 어때?"),
    )
    .unwrap();
    assert_eq!(
        keep(changed.to_str().unwrap()).trim(),
        format!("lina-core: read {lines} messages, wrote 1 rows")
    );
    let after = messages(&client).await;
    assert_eq!(after.len(), lines);
    let before = first.iter().find(|message| message.3 == "m1").unwrap();
    let now = after.iter().find(|message| message.3 == "m1").unwrap();
    assert_eq!(
        (now.0, now.6.as_str()),
        (before.0, "이번 주 일요일은 어때?")
    );

    let attached: Vec<&Message> = after
        .iter()
        .filter(|message| message.7 != json!([]))
        .collect();
    assert_eq!(attached.len(), 1);
    assert_eq!(
        attached[0].7,
        json!([{"name": "trail-map.pdf", "kind": "file"}])
    );

    let roster = client
        .query_one(
            "SELECT (SELECT count(*) FROM roster.links), (SELECT array_agg(owner) FROM roster.people)",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        (roster.get::<_, i64>(0), roster.get::<_, Vec<bool>>(1)),
        (0, vec![true])
    );
}
