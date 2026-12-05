//! Linking proposals (lina#1845): an intake links no account and proposes, on one linking to-do of the person's, only
//! the pairs that share a phone, a mail or a name and that the person talked with lately, at most twenty. The answer
//! the same person links a pair, different people keeps it from being proposed again, and a split leaves the roster as
//! it was before the merge.

mod support;

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};

const EXPORT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/channels/two-channels.jsonl"
);

/// Every proposal by its number: the two accounts as channel:key, and the evidence.
const PAIRS: &str = "SELECT p.n, a.channel || ':' || a.key, b.channel || ':' || b.key, p.evidence
     FROM roster.proposals p
     JOIN channel.accounts a ON a.account_id = p.account_a
     JOIN channel.accounts b ON b.account_id = p.account_b
     ORDER BY p.n";

type Pair = (i32, String, String, Value);

/// A fresh store whose person has a LINA agent to keep the linking to-do, and the owner's client of it.
async fn store(name: &str) -> (support::Database, Client) {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    database.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let (client, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    (database, client)
}

fn keep(database: &support::Database, export: &str) -> String {
    database.lina_core(&["keep", "channels", export])
}

fn answer(database: &support::Database, pair: &str, answer: &str) -> String {
    database
        .lina_core(&["roster", "answer", pair, answer])
        .trim()
        .to_owned()
}

async fn pairs(client: &Client) -> Vec<Pair> {
    client
        .query(PAIRS, &[])
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
        .collect()
}

/// Every linking to-do, oldest first: its state and its material.
async fn todos(client: &Client) -> Vec<(String, String)> {
    client
        .query(
            "SELECT state, material FROM work.todos WHERE once_key = 'linking' ORDER BY created_at",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect()
}

fn mira(n: i32) -> Pair {
    (
        n,
        "talk:t-mira".to_owned(),
        "sms:+15550111".to_owned(),
        json!({"phone": "+15550111"}),
    )
}

fn tavi(n: i32) -> Pair {
    (
        n,
        "talk:t-tavi".to_owned(),
        "sms:+15550122".to_owned(),
        json!({"name": "Tavi Orrin"}),
    )
}

#[tokio::test]
async fn an_intake_links_nothing_and_proposes_only_the_pairs_it_has_evidence_for() {
    let (database, client) = store("linking_proposed").await;
    let lines = fs::read_to_string(EXPORT).unwrap().lines().count();

    assert_eq!(
        keep(&database, EXPORT).trim(),
        format!("lina-core: read {lines} messages, wrote {lines} rows")
    );
    let links: i64 = client
        .query_one("SELECT count(*) FROM roster.links", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(links, 0);
    // Kes shares nothing, Odo wrote outside the recent window and Front Desk where the person never writes.
    assert_eq!(pairs(&client).await, vec![mira(1), tavi(2)]);
    let todos = todos(&client).await;
    assert_eq!(todos.len(), 1);
    assert_eq!(todos[0].0, "open");
    assert!(
        todos[0]
            .1
            .contains("1. Mira Solen (talk) / Mira S. (sms): phone +15550111"),
        "{}",
        todos[0].1
    );
}

#[tokio::test]
async fn the_same_person_links_the_pair_and_a_split_leaves_no_trace_of_the_merge() {
    let (database, client) = store("linking_same_split").await;
    keep(&database, EXPORT);

    assert_eq!(
        answer(&database, "1", "same"),
        "lina-core: pair 1: the same person"
    );
    let linked: Vec<(String, i64)> = client
        .query(
            "SELECT a.channel || ':' || a.key, l.person_id FROM roster.links l
             JOIN channel.accounts a USING (account_id) ORDER BY 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    let person = linked[0].1;
    assert_eq!(
        linked,
        vec![
            ("sms:+15550111".to_owned(), person),
            ("talk:t-mira".to_owned(), person)
        ]
    );

    assert_eq!(
        database
            .lina_core(&["roster", "split", "talk", "t-mira"])
            .trim(),
        "lina-core: split the account from its person"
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
    assert_eq!(pairs(&client).await, vec![tavi(2)]);

    answer(&database, "2", "later");
    keep(&database, EXPORT);
    assert_eq!(pairs(&client).await, vec![tavi(1)]);
}

#[tokio::test]
async fn different_people_is_kept_and_the_pair_is_not_proposed_again() {
    let (database, client) = store("linking_different").await;
    keep(&database, EXPORT);

    assert_eq!(
        answer(&database, "1", "different"),
        "lina-core: pair 1: different people"
    );
    let answers: Vec<(String, String, String)> = client
        .query(
            "SELECT a.channel || ':' || a.key, b.channel || ':' || b.key, r.answer FROM roster.answers r
             JOIN channel.accounts a ON a.account_id = r.account_a
             JOIN channel.accounts b ON b.account_id = r.account_b",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect();
    assert_eq!(
        answers,
        vec![(
            "talk:t-mira".to_owned(),
            "sms:+15550111".to_owned(),
            "different".to_owned()
        )]
    );
    assert_eq!(
        answer(&database, "2", "later"),
        "lina-core: pair 2: not now"
    );
    assert_eq!(todos(&client).await[0].0, "done");

    keep(&database, EXPORT);
    let todos = todos(&client).await;
    assert_eq!(todos.len(), 2);
    assert_eq!(todos[1].0, "open");
    assert!(!todos[1].1.contains("Mira"), "{}", todos[1].1);
    assert_eq!(pairs(&client).await, vec![tavi(1)]);
}

fn phone(friend: i32) -> String {
    format!("+155503{friend:02}")
}

/// Twenty-five invented friends, each with a talk and an sms account that share a phone. Friend i writes i messages
/// in their talk room, which the person answers once, all in one month.
fn twenty_five_friends() -> String {
    let mut lines = Vec::new();
    for friend in 1..=25 {
        let room = format!("r-friend-{friend:02}");
        for message in 0..friend {
            lines.push(json!({
                "channel": "talk", "account": "t-me", "room": room, "id": format!("f{message}"),
                "sender": format!("t-friend-{friend:02}"), "sender_name": format!("Friend {friend:02}"),
                "sender_phone": phone(friend), "ts": format!("2026-10-{friend:02}T09:{message:02}:00Z"),
                "text": "Are we still on for Friday?",
            }));
        }
        lines.push(json!({
            "channel": "talk", "account": "t-me", "room": room, "id": "reply", "sender": "t-me",
            "ts": format!("2026-10-{friend:02}T10:00:00Z"), "text": "Yes, see you then.",
        }));
        lines.push(json!({
            "channel": "sms", "account": "+15550300", "room": phone(friend), "id": "s1",
            "sender": phone(friend), "sender_phone": phone(friend),
            "ts": format!("2026-10-{friend:02}T11:00:00Z"), "text": "Running late.",
        }));
    }
    lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn one_linking_todo_holds_at_most_twenty_pairs_the_most_frequent_first() {
    let (database, client) = store("linking_twenty").await;
    let export = Path::new(env!("CARGO_TARGET_TMPDIR")).join("linking_twenty.jsonl");
    fs::write(&export, twenty_five_friends()).unwrap();
    let export = export.to_str().unwrap();
    let twenty: Vec<Pair> = (1..=20)
        .map(|n| {
            let friend = 26 - n;
            (
                n,
                format!("talk:t-friend-{friend:02}"),
                format!("sms:{}", phone(friend)),
                json!({"phone": phone(friend)}),
            )
        })
        .collect();

    keep(&database, export);
    assert_eq!(pairs(&client).await, twenty);
    assert_eq!(todos(&client).await.len(), 1);

    keep(&database, export);
    assert_eq!(pairs(&client).await, twenty);
    let todos = todos(&client).await;
    assert_eq!(todos.len(), 1);
    assert_eq!(todos[0].0, "open");
}

/// An export where each account writes once in a room of its channel and the person answers. An account is its
/// channel, the person's own account there, its key, and the phone, mail and name it shows.
fn accounts(accounts: &[[&str; 6]]) -> String {
    fn given(value: &str) -> Option<&str> {
        (!value.is_empty()).then_some(value)
    }
    let mut lines = Vec::new();
    for [channel, own, key, phone, mail, name] in accounts {
        lines.push(json!({
            "channel": channel, "account": own, "room": key, "id": "1", "sender": key,
            "sender_phone": given(phone), "sender_mail": given(mail), "sender_name": given(name),
            "ts": "2026-10-05T09:00:00Z", "text": "See you at noon.",
        }));
        lines.push(json!({
            "channel": channel, "account": own, "room": key, "id": "2", "sender": own,
            "ts": "2026-10-05T09:05:00Z", "text": "I'll be there.",
        }));
    }
    lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

/// One invented person with three accounts that share a phone, so one to-do holds all three pairs of them.
fn three_accounts() -> String {
    accounts(&[
        ["talk", "t-me", "t-ana", "+15550401", "", ""],
        ["sms", "+15550400", "+15550401", "+15550401", "", ""],
        [
            "mail",
            "me@example.test",
            "ana@example.test",
            "+15550401",
            "",
            "",
        ],
    ])
}

#[tokio::test]
async fn the_answers_to_three_pairs_of_one_person_never_contradict_the_roster() {
    let export = Path::new(env!("CARGO_TARGET_TMPDIR")).join("linking_three.jsonl");
    fs::write(&export, three_accounts()).unwrap();
    let export = export.to_str().unwrap();
    let people = async |client: &Client| -> Vec<i64> {
        client
            .query(
                "SELECT count(*) FROM roster.links GROUP BY person_id ORDER BY 1",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect()
    };

    // Two answers of the same person link all three, so the third pair is answered and the to-do ends.
    let (database, client) = store("linking_three_same").await;
    keep(&database, export);
    assert_eq!(pairs(&client).await.len(), 3);
    answer(&database, "1", "same");
    answer(&database, "2", "same");
    assert_eq!(people(&client).await, vec![3]);
    assert_eq!(pairs(&client).await, vec![]);
    assert_eq!(todos(&client).await[0].0, "done");

    // After different people for one pair, the answer that would join those two under one person is refused.
    let (database, client) = store("linking_three_apart").await;
    keep(&database, export);
    answer(&database, "1", "different");
    answer(&database, "2", "same");
    let refused = Command::new(env!("CARGO_BIN_EXE_lina-core"))
        .args(["roster", "answer", "3", "same"])
        .env("LINA_STORE_OWNER_DSN", database.owner_dsn())
        .env("LINA_STORE_DSN", database.app_dsn())
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert_eq!(
        String::from_utf8_lossy(&refused.stderr).trim(),
        "lina-core: the pair 3 would put two accounts answered as different people under one person; \
         answer it different or later"
    );
    assert_eq!(people(&client).await, vec![2]);
    assert_eq!(pairs(&client).await.len(), 1);
    assert_eq!(todos(&client).await[0].0, "open");
}

#[tokio::test]
async fn a_page_of_a_person_joined_into_another_names_the_kept_person() {
    // Pair 1 is talk and sms by the phone, pair 2 talk and mail by the name, pair 3 mail and chat by the mail.
    let export = Path::new(env!("CARGO_TARGET_TMPDIR")).join("linking_joined.jsonl");
    let four = accounts(&[
        ["talk", "t-me", "t-ana", "+15550401", "", "Ana Voss"],
        ["sms", "+15550400", "+15550401", "+15550401", "", ""],
        [
            "mail",
            "me@example.test",
            "ana@example.test",
            "",
            "ana@example.test",
            "Ana Voss",
        ],
        ["chat", "c-me", "c-ana", "", "ana@example.test", ""],
    ]);
    fs::write(&export, four).unwrap();
    let (database, client) = store("linking_joined").await;
    keep(&database, export.to_str().unwrap());
    answer(&database, "1", "same");
    answer(&database, "3", "same");
    let people: Vec<i64> = client
        .query(
            "SELECT person_id FROM roster.people WHERE NOT owner ORDER BY 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    let [kept, joined] = people[..] else {
        panic!("two people before the join, got {people:?}");
    };
    let page = json!([{
        "slug": "ana-voss", "path": "people/Ana Voss.md", "type": "person", "title": "Ana Voss",
        "compiled": "A friend from the climbing gym.\n", "sha256": "a1", "person": format!("roster:{joined}"),
        "lines": [],
    }]);
    let index = async || {
        client
            .execute("SELECT brain.index('head', $1)", &[&page])
            .await
            .unwrap();
        client
            .query_one(
                "SELECT roster_person FROM brain.pages WHERE slug = 'ana-voss'",
                &[],
            )
            .await
            .unwrap()
            .get::<_, Option<i64>>(0)
    };
    assert_eq!(index().await, Some(joined));

    answer(&database, "2", "same");
    let linked: Vec<i64> = client
        .query("SELECT DISTINCT person_id FROM roster.links", &[])
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(linked, vec![kept]);
    let page_of = client
        .query_one(
            "SELECT roster_person FROM brain.pages WHERE slug = 'ana-voss'",
            &[],
        )
        .await
        .unwrap()
        .get::<_, Option<i64>>(0);
    assert_eq!(page_of, Some(kept));
    // The file still says the joined person's id; a page row written again reads it as the kept person.
    client
        .execute(
            "UPDATE brain.pages SET marked_person = NULL WHERE slug = 'ana-voss'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(index().await, Some(kept));
}
