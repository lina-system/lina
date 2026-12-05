//! Channel messages and extract (lina#1468): the backlog of an export is stored with no model request, and a message
//! that arrives afterwards in a room the person writes in is given to extract once, inside the quoted block, and
//! becomes one external line whose source is that message.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::magpie::{Magpie, Reply, Request};
use crate::server::Core;
use crate::support::{self, Database};

use super::{alpha, owner, post};

const EXPORT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/channels/two-channels.jsonl"
);

/// The opening of extract's system message.
const EXTRACT: &str = "You read one message from an outside source";

/// The extract requests the mock recorded.
fn extracts(magpie: &Magpie) -> Vec<Request> {
    magpie
        .requests()
        .into_iter()
        .filter(|request| {
            request.body["messages"][0]["content"]
                .as_str()
                .is_some_and(|system| system.starts_with(EXTRACT))
        })
        .collect()
}

/// The quoted block an extract request asks about.
fn quoted(request: &Request) -> &str {
    request.body["messages"][1]["content"].as_str().unwrap()
}

/// A valid item for the message an extract request names, and a short answer to a turn.
fn answer(request: &Request) -> Reply {
    let Some(system) = request.body["messages"][0]["content"].as_str() else {
        return Reply::Stream(vec!["Noted.".into()], None);
    };
    if !system.starts_with(EXTRACT) {
        return Reply::Stream(vec!["Noted.".into()], None);
    }
    let (_, rest) = quoted(request).split_once("source: ").unwrap();
    let (reference, _) = rest.split_once(" |").unwrap();
    let item = json!({"who": "Mira Solen", "when": "2026-12-01", "what": format!("Mira wrote {reference}."),
                      "source_id": reference});
    Reply::Stream(vec![item.to_string()], None)
}

/// Takes in messages that arrive now, each (room, id, sender, text) on the person's talk account.
fn arrive(database: &Database, name: &str, messages: &[(&str, &str, &str, &str)]) {
    let lines: Vec<String> = messages
        .iter()
        .map(|(room, id, sender, text)| {
            json!({"channel": "talk", "account": "t-rin", "room": room, "id": id, "sender": sender,
                   "ts": DateTime::<Utc>::from(SystemTime::now()).to_rfc3339(), "text": text})
            .to_string()
        })
        .collect();
    let file = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.jsonl"));
    fs::write(&file, lines.join("\n")).unwrap();
    database.lina_core(&["keep", "channels", file.to_str().unwrap()]);
}

/// The id of the message `id` of room `room`.
async fn message_id(database: &Database, room: &str, id: &str) -> i64 {
    owner(database)
        .await
        .query_one(
            "SELECT m.message_id FROM channel.messages AS m JOIN channel.rooms AS r USING (room_id)
             WHERE r.key = $1 AND m.key = $2",
            &[&room, &id],
        )
        .await
        .unwrap()
        .get(0)
}

/// Returns once the channel extract mark reached `message`.
async fn extracted(database: &Database, message: i64) {
    let owner = owner(database).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    let reached =
        "SELECT mark FROM memory.refine_marks WHERE refiner = 'extract' AND subject = 'channel'";
    while owner
        .query_opt(reached, &[])
        .await
        .unwrap()
        .map(|row| row.get::<_, String>(0))
        != Some(message.to_string())
    {
        assert!(
            Instant::now() < deadline,
            "the channel extract mark did not reach message {message}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn the_backlog_makes_no_request_and_a_later_message_in_a_room_the_person_writes_in_is_extracted_once()
 {
    const LATER: &str = "Can you bring the trail map on Saturday?";
    const NOTICE: &str = "The lift is serviced on Thursday afternoon.";
    let database = support::database("talk_channel_extract");
    alpha(&database);
    database.lina_core(&["keep", "channels", EXPORT]);
    let magpie = Magpie::answering(answer);
    let core = Core::start(&database, &magpie);

    arrive(
        &database,
        "talk_channel_extract_later",
        &[
            ("r-notice", "n2", "t-desk", NOTICE),
            ("r-mira", "m5", "t-mira", LATER),
        ],
    );
    post(&core, "alpha", "Hello.").await;
    let later = message_id(&database, "r-mira", "m5").await;
    extracted(&database, later).await;

    let sent = extracts(&magpie);
    assert_eq!(sent.len(), 1);
    let block = quoted(&sent[0]);
    assert!(
        block.contains(&format!("[1] source: chan:{later} |"))
            && block.contains(&format!("> {LATER}")),
        "{block}"
    );
    let backlog = fs::read_to_string(EXPORT).unwrap();
    for text in backlog
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["text"].clone())
        .chain([json!(NOTICE)])
    {
        assert!(!block.contains(text.as_str().unwrap()), "{block}");
    }
    let lines: Vec<(String, i64)> = owner(&database)
        .await
        .query(
            "SELECT l.grade, s.message_id FROM brain.lines AS l JOIN brain.line_channel_sources AS s USING (line_id)",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    assert_eq!(lines, [("external".to_owned(), later)]);

    // One more pass, made observable by one more message: the earlier one is not asked again.
    arrive(
        &database,
        "talk_channel_extract_last",
        &[("r-mira", "m6", "t-mira", "See you at the station.")],
    );
    post(&core, "alpha", "Hello again.").await;
    let last = message_id(&database, "r-mira", "m6").await;
    extracted(&database, last).await;
    let sent = extracts(&magpie);
    assert_eq!(sent.len(), 2);
    assert!(
        quoted(&sent[1]).contains(&format!("[1] source: chan:{last} |")),
        "{}",
        quoted(&sent[1])
    );
}
