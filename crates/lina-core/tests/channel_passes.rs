//! Passes of a channel source (lina#1876): `lina-core keep channels pass` and `failed` record each pass, and the goal
//! driver writes one notice for a failed pass of a switched-on channel and one for a day without a good pass. A quiet
//! channel, with good passes that found nothing, gives none; a channel that is not switched on gives none.

use std::time::{Duration, Instant};

use lina_mock_magpie as magpie;
use magpie::{Magpie, Reply};
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};

mod server;
mod support;

use server::{Core, GOAL_DRIVER_ON, TOKEN};
use support::Database;

const SENTENCE: &str = "talk on mac-a could not be read: no access.";

/// An owner connection to the database.
async fn owner(database: &Database) -> Client {
    let (client, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
}

/// A database whose person has a LINA agent, with the channel `talk` switched `on` three days ago (`None`: no key) so
/// a silence of a day can have begun.
async fn start(name: &str, on: Option<bool>) -> (Database, Client) {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    database.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let client = owner(&database).await;
    let channels = on.map_or(json!({}), |on| json!({"talk": on}));
    client
        .execute(
            "INSERT INTO work.settings (rev, at, by, base, settings)
             VALUES (1, now() - interval '3 days', '{\"kind\": \"cli\"}', 0, $1)",
            &[&json!({"channels": channels})],
        )
        .await
        .unwrap();
    (database, client)
}

/// An RFC 3339 time this long ago, by the store's clock.
async fn ago(client: &Client, interval: &str) -> String {
    let sql = format!(
        "SELECT to_char((now() - interval '{interval}') AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')"
    );
    client.query_one(&sql, &[]).await.unwrap().get(0)
}

fn pass(database: &Database, at: &str, messages: &str) {
    let said = database.lina_core(&["keep", "channels", "pass", "talk", "mac-a", at, messages]);
    assert_eq!(said.trim(), "lina-core: kept a pass of talk on mac-a");
}

fn failed(database: &Database, at: &str, code: &str) {
    let said = database.lina_core(&["keep", "channels", "failed", "talk", "mac-a", at, code]);
    assert_eq!(
        said.trim(),
        "lina-core: kept a failed pass of talk on mac-a"
    );
}

/// The notices written so far, oldest first: (kind, data, sentence).
async fn notices(client: &Client) -> Vec<(String, Value, Option<String>)> {
    client
        .query(
            "SELECT kind, data, sentence FROM work.notices ORDER BY at, notice_id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect()
}

/// Waits until the sentence of the first `count` notices is kept, which is after their pass, so one more pass has
/// looked for notices since each was written.
async fn until_told(client: &Client, count: usize) -> Vec<(String, Value, Option<String>)> {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let read = notices(client).await;
        if read.len() >= count && read.iter().all(|(_, _, sentence)| sentence.is_some()) {
            return read;
        }
        assert!(
            Instant::now() < deadline,
            "no notice with a sentence: {read:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Lets several passes of the driver look, then returns the notices.
async fn settled(client: &Client) -> Vec<(String, Value, Option<String>)> {
    tokio::time::sleep(Duration::from_secs(4)).await;
    notices(client).await
}

fn asked(magpie: &Magpie) -> String {
    magpie
        .requests()
        .iter()
        .map(|request| request.body.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn a_failed_pass_is_one_notice_until_a_good_pass_and_the_row_holds_both() {
    let (database, client) = start("channel_pass_failed", Some(true)).await;
    let now = ago(&client, "0 seconds").await;
    pass(&database, &now, "3");
    let magpie = Magpie::start(vec![
        Reply::Stream(vec![SENTENCE.into()], None),
        Reply::Stream(vec![SENTENCE.into()], None),
    ]);
    let _core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    assert!(settled(&client).await.is_empty());

    failed(&database, &ago(&client, "0 seconds").await, "no_access");
    let read = until_told(&client, 1).await;
    assert_eq!(
        read,
        [(
            "channel_failing".to_owned(),
            json!({"channel": "talk", "machine": "mac-a", "code": "no_access"}),
            Some(SENTENCE.to_owned())
        )]
    );
    let body = asked(&magpie);
    for word in ["talk", "mac-a", "no access"] {
        assert!(body.contains(word), "{word}: {body}");
    }
    assert!(!body.contains("no_access"), "{body}");
    assert!(!body.contains('`'), "{body}");
    assert!(!body.contains("You are Alpha"), "{body}");

    // The same fault again is not told again.
    failed(&database, &ago(&client, "0 seconds").await, "no_access");
    assert_eq!(settled(&client).await.len(), 1);

    // After a good pass, a new failed pass is told once more.
    pass(&database, &ago(&client, "0 seconds").await, "0");
    tokio::time::sleep(Duration::from_millis(1100)).await;
    failed(&database, &ago(&client, "0 seconds").await, "no_access");
    assert_eq!(until_told(&client, 2).await.len(), 2);
    assert_eq!(settled(&client).await.len(), 2);

    let row = client
        .query_one(
            "SELECT good_messages, failed_code, good_at < failed_at, told FROM channel.passes
             WHERE channel = 'talk' AND machine = 'mac-a'",
            &[],
        )
        .await
        .unwrap();
    let held: (i32, String, bool, bool) = (row.get(0), row.get(1), row.get(2), row.get(3));
    assert_eq!(held, (0, "no_access".to_owned(), true, true));
}

#[tokio::test]
async fn a_notice_without_a_kept_sentence_reads_as_the_cores_sentence() {
    let (database, client) = start("channel_pass_core_sentence", Some(true)).await;
    // Two lines are not one sentence, so none is kept.
    let magpie = Magpie::start(vec![Reply::Stream(vec!["Could not.\nRead.".into()], None)]);
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    // A good pass first, so the channel is not silent as well.
    pass(&database, &ago(&client, "1 minute").await, "1");
    failed(&database, &ago(&client, "0 seconds").await, "no_access");
    until_told(&client, 1).await;

    let url = format!("{}/notices", core.agents.strip_suffix("/agents").unwrap());
    let read: Value = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(url)
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(read["notices"][0]["kind"], "channel_failing");
    assert_eq!(read["notices"][0]["sentence"], SENTENCE);
}

#[tokio::test]
async fn a_channel_with_no_good_pass_for_a_day_is_one_notice() {
    let (database, client) = start("channel_pass_silent", Some(true)).await;
    let two_days = ago(&client, "2 days").await;
    pass(&database, &two_days, "5");
    let sentence = "talk has not been read since a while.";
    let magpie = Magpie::start(vec![
        Reply::Stream(vec![sentence.into()], None),
        Reply::Stream(vec![sentence.into()], None),
    ]);
    let _core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);

    let read = until_told(&client, 1).await;
    let since = client
        .query_one(
            "SELECT extract(epoch FROM good_at)::bigint FROM channel.passes",
            &[],
        )
        .await
        .unwrap()
        .get::<_, i64>(0);
    assert_eq!(
        read,
        [(
            "channel_silent".to_owned(),
            json!({"channel": "talk", "since": since}),
            Some(sentence.to_owned())
        )]
    );
    let body = asked(&magpie);
    assert!(body.contains("talk"), "{body}");
    assert!(body.contains("not read since"), "{body}");
    assert_eq!(settled(&client).await.len(), 1);
}

#[tokio::test]
async fn a_quiet_channel_with_good_passes_that_found_nothing_gives_no_notice() {
    let (database, client) = start("channel_pass_quiet", Some(true)).await;
    pass(&database, &ago(&client, "20 hours").await, "0");
    pass(&database, &ago(&client, "1 hour").await, "0");
    let magpie = Magpie::start(vec![]);
    let _core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);

    assert!(settled(&client).await.is_empty());
    assert!(magpie.requests().is_empty(), "{}", asked(&magpie));
}

#[tokio::test]
async fn a_channel_that_is_not_switched_on_gives_no_notice() {
    for (name, on) in [
        ("channel_pass_off", Some(false)),
        ("channel_pass_unset", None),
    ] {
        let (database, client) = start(name, on).await;
        pass(&database, &ago(&client, "2 days").await, "5");
        failed(&database, &ago(&client, "1 hour").await, "no_access");
        let magpie = Magpie::start(vec![]);
        let _core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);

        assert!(settled(&client).await.is_empty(), "{name}");
        // Nothing was marked either, so switching it on while the fault lasts tells it.
        let told: bool = client
            .query_one("SELECT told FROM channel.passes", &[])
            .await
            .unwrap()
            .get(0);
        assert!(!told, "{name}");
        assert!(magpie.requests().is_empty(), "{name}");
    }
}

#[tokio::test]
async fn a_bad_argument_writes_nothing_and_names_the_argument() {
    let (database, client) = start("channel_pass_bad", Some(true)).await;
    let run = |args: &[&str]| {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_lina-core"))
            .args(args)
            .env("LINA_STORE_OWNER_DSN", database.owner_dsn())
            .env("LINA_STORE_DSN", database.app_dsn())
            .output()
            .unwrap();
        assert!(!output.status.success(), "{args:?}");
        String::from_utf8(output.stderr).unwrap()
    };
    let at = "2026-12-04T10:00:00Z";
    let base = ["keep", "channels"];
    for (args, named) in [
        (["pass", "talk", "mac-a", "yesterday", "1"], "<at>"),
        (
            ["pass", "talk", "mac-a", "2026-12-04T10:00:00", "1"],
            "<at>",
        ),
        (["pass", "talk", "mac-a", at, "-1"], "<messages>"),
        (["pass", "talk", "mac-a", at, "two"], "<messages>"),
        (["pass", "", "mac-a", at, "1"], "<channel>"),
        (["pass", "talk", "", at, "1"], "<machine>"),
        (["failed", "talk", "mac-a", at, "No Access"], "<code>"),
        (["failed", "talk", "mac-a", at, "1st"], "<code>"),
    ] {
        let all: Vec<&str> = base.iter().chain(args.iter()).copied().collect();
        let said = run(&all);
        assert!(said.contains(named), "{args:?}: {said}");
    }
    let rows: i64 = client
        .query_one("SELECT count(*) FROM channel.passes", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(rows, 0);
}
