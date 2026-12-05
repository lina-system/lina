//! Channel messages (lina#1468): `lina-core keep channels` takes in an invented export of two channels. Each message
//! is stored once, a second read writes nothing, a changed message updates its own row, and intake links no account
//! to a person. A wiki page marked for a roster person carries that row's id and its going leaves the roster as it
//! was; a room left out stores nothing and forgets what it held.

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

/// Every row of `table` as JSON text, sorted.
async fn rows(client: &Client, table: &str) -> Vec<String> {
    client
        .query(
            &format!("SELECT to_jsonb(t)::text FROM {table} AS t ORDER BY 1"),
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect()
}

/// The page files as the core hands them to brain.index: one person page marked `person`, with one line, when given.
fn pages(person: Option<&str>) -> Value {
    Value::Array(
        person
            .map(|person| {
                json!({
                    "slug": "mira-solen", "path": "people/Mira Solen.md", "type": "person", "title": "Mira Solen",
                    "compiled": "A friend from the hiking group.\n", "sha256": "a1", "person": person,
                    "lines": [{"at": "2026-11-14", "grade": "agent", "text": "Mira leads the weekend hikes.",
                               "ref": null}],
                })
            })
            .into_iter()
            .collect(),
    )
}

/// The roster id a page carries, and the ids its lines carry through it; None when the page is gone.
async fn carried(client: &Client, slug: &str) -> Option<(Option<i64>, Option<Vec<i64>>)> {
    client
        .query_opt(
            "SELECT p.roster_person, (SELECT array_agg(DISTINCT q.roster_person) FROM brain.lines AS l
                                      JOIN brain.pages AS q ON q.slug = l.page_slug WHERE l.page_slug = p.slug)
             FROM brain.pages AS p WHERE p.slug = $1",
            &[&slug],
        )
        .await
        .unwrap()
        .map(|row| (row.get(0), row.get(1)))
}

#[tokio::test]
async fn a_page_and_its_line_carry_the_roster_id_and_a_gone_page_leaves_the_roster_as_it_was() {
    let database = support::database("channel_roster_page");
    database.lina_core(&["keep", "channels", EXPORT]);
    let client = owner(&database).await;
    let mira: i64 = client
        .query_one(
            "INSERT INTO roster.people (name) VALUES ('Mira Solen') RETURNING person_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    client
        .execute(
            "INSERT INTO roster.links (account_id, person_id)
             SELECT account_id, $1 FROM channel.accounts WHERE channel = 'talk' AND key = 't-mira'",
            &[&mira],
        )
        .await
        .unwrap();
    let roster = async || {
        (
            rows(&client, "roster.people").await,
            rows(&client, "roster.links").await,
        )
    };
    let before = roster().await;
    let index = async |pages: Value| {
        client
            .execute("SELECT brain.index('head', $1)", &[&pages])
            .await
            .unwrap();
    };

    index(pages(Some(&format!("roster:{mira}")))).await;
    client
        .execute("SELECT brain.person_page('owner', false)", &[])
        .await
        .unwrap();
    assert_eq!(
        carried(&client, "mira-solen").await.unwrap(),
        (Some(mira), Some(vec![mira]))
    );
    let own: i64 = client
        .query_one("SELECT person_id FROM roster.people WHERE owner", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        carried(&client, "person:owner").await.unwrap(),
        (Some(own), None)
    );

    index(pages(None)).await;
    assert_eq!(carried(&client, "mira-solen").await, None);
    let lines: i64 = client
        .query_one(
            "SELECT count(*) FROM brain.lines WHERE page_slug = 'mira-solen'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(lines, 0);
    assert_eq!(roster().await, before);
}

#[tokio::test]
async fn a_left_out_room_forgets_its_messages_and_their_lines_and_stores_nothing_at_the_next_intake()
 {
    let database = support::database("channel_left_out");
    let lines = fs::read_to_string(EXPORT).unwrap().lines().count();
    database.lina_core(&["keep", "channels", EXPORT]);
    let client = owner(&database).await;
    let in_notice = |message: &&Message| message.1 == "talk" && message.2 == "r-notice";
    let before = messages(&client).await;
    let notice = before.iter().find(in_notice).unwrap().0;
    let line: Option<i64> = client
        .query_one(
            "SELECT brain.add_channel_line(NULL, 'Front Desk', '2026-11-18', 'The water is off on Tuesday morning.', $1)",
            &[&notice],
        )
        .await
        .unwrap()
        .get(0);
    assert!(line.is_some());

    database.lina_core(&["keep", "channels", "leave-out", "talk", "t-rin", "r-notice"]);
    let after = messages(&client).await;
    assert!(!after.iter().any(|message| in_notice(&message)));
    let kept: Vec<Message> = before
        .iter()
        .filter(|message| !in_notice(message))
        .cloned()
        .collect();
    assert_eq!(after, kept);
    let lines_left: i64 = client
        .query_one("SELECT count(*) FROM brain.lines", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(lines_left, 0);

    let accounts = rows(&client, "channel.accounts").await;
    assert_eq!(
        database.lina_core(&["keep", "channels", EXPORT]).trim(),
        format!("lina-core: read {lines} messages, wrote 0 rows")
    );
    assert_eq!(messages(&client).await, kept);
    assert_eq!(rows(&client, "channel.accounts").await, accounts);
}
