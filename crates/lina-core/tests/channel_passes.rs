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

/// What a command that fails writes to stderr; it fails, or the test does.
fn refused(database: &Database, args: &[&str]) -> String {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_lina-core"))
        .args(args)
        .env("LINA_STORE_OWNER_DSN", database.owner_dsn())
        .env("LINA_STORE_DSN", database.app_dsn())
        .output()
        .unwrap();
    assert!(!output.status.success(), "{args:?}");
    String::from_utf8(output.stderr).unwrap()
}

/// Whether the reader may read: what `held` prints.
fn held(database: &Database) -> String {
    database
        .lina_core(&["keep", "channels", "held", "talk", "mac-a"])
        .trim()
        .to_owned()
}

/// The whole row of `talk` on `mac-a`, as text.
async fn row(client: &Client) -> String {
    client
        .query_one(
            "SELECT p::text FROM channel.passes AS p WHERE channel = 'talk' AND machine = 'mac-a'",
            &[],
        )
        .await
        .unwrap()
        .get(0)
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
    until(client, count, |sentence| !sentence.is_empty()).await
}

/// Waits until the first `count` notices are claimed: the claim stores an empty sentence before the model is asked,
/// and the kept sentence replaces it when the reply lands.
async fn until_claimed(client: &Client, count: usize) -> Vec<(String, Value, Option<String>)> {
    until(client, count, |_| true).await
}

async fn until(
    client: &Client,
    count: usize,
    done: fn(&str) -> bool,
) -> Vec<(String, Value, Option<String>)> {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let read = notices(client).await;
        if read.len() >= count
            && read
                .iter()
                .all(|(_, _, sentence)| sentence.as_deref().is_some_and(done))
        {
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
            json!({"channel": "talk", "machine": "mac-a", "code": "no_access", "held": false}),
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
    until_claimed(&client, 1).await;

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

#[tokio::test]
async fn a_refused_pass_holds_the_channel_with_one_notice_until_the_person_lifts_it() {
    let (database, client) = start("channel_pass_held", Some(true)).await;
    // A kept sentence is one sentence, so the reply folds the hold into it.
    let sentence = "talk on mac-a refused the reader, so reading stops until you lift the hold.";
    let magpie = Magpie::start(vec![Reply::Stream(vec![sentence.into()], None)]);
    let _core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    assert_eq!(held(&database), "not held");

    failed(&database, &ago(&client, "0 seconds").await, "signed_out");
    let read = until_told(&client, 1).await;
    assert_eq!(
        read,
        [(
            "channel_failing".to_owned(),
            json!({"channel": "talk", "machine": "mac-a", "code": "signed_out", "held": true}),
            Some(sentence.to_owned())
        )]
    );
    assert!(asked(&magpie).contains("on hold: until the person lifts it"));
    assert_eq!(held(&database), "held");

    // No further pass: both are refused and no row changes.
    let before = row(&client).await;
    let (now, later) = (
        ago(&client, "0 seconds").await,
        ago(&client, "0 seconds").await,
    );
    let said = refused(
        &database,
        &["keep", "channels", "pass", "talk", "mac-a", &now, "2"],
    );
    assert!(
        said.contains("talk on mac-a is on hold until the person lifts it"),
        "{said}"
    );
    let said = refused(
        &database,
        &[
            "keep",
            "channels",
            "failed",
            "talk",
            "mac-a",
            &later,
            "no_access",
        ],
    );
    assert!(
        said.contains("talk on mac-a is on hold until the person lifts it"),
        "{said}"
    );
    assert_eq!(row(&client).await, before);

    // The channel has been switched on for three days with no good pass, and the hold already told the person.
    assert_eq!(settled(&client).await.len(), 1);

    let said = database.lina_core(&["keep", "channels", "lift", "talk", "mac-a"]);
    assert_eq!(said.trim(), "lina-core: lifted the hold of talk on mac-a");
    assert_eq!(held(&database), "not held");
    let at = ago(&client, "0 seconds").await;
    pass(&database, &at, "2");
    assert_eq!(settled(&client).await.len(), 1);
    // The pass after the lift is taken, not dropped.
    let (taken, held_at): (bool, bool) = {
        let row = client
            .query_one(
                "SELECT good_at = $1::text::timestamptz AND good_messages = 2, held_at IS NULL
                 FROM channel.passes",
                &[&at],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1))
    };
    assert!(taken && held_at);
}

#[tokio::test]
async fn a_refusal_replayed_after_the_lift_neither_holds_again_nor_is_told_again() {
    let (database, client) = start("channel_pass_lift_replay", Some(true)).await;
    let held_sentence =
        "talk on mac-a refused the reader, so reading stops until you lift the hold.";
    let magpie = Magpie::start(vec![
        Reply::Stream(vec![held_sentence.into()], None),
        Reply::Stream(vec![SENTENCE.into()], None),
    ]);
    let _core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);

    pass(&database, &ago(&client, "2 hours").await, "1");
    let refusal = ago(&client, "1 hour").await;
    failed(&database, &refusal, "signed_out");
    until_told(&client, 1).await;
    database.lina_core(&["keep", "channels", "lift", "talk", "mac-a"]);

    // The same report, sent again late: older than the kept mark, so nothing changes.
    failed(&database, &refusal, "signed_out");
    assert_eq!(held(&database), "not held");
    assert_eq!(settled(&client).await.len(), 1);

    // A new fault after the lift is told once.
    failed(
        &database,
        &ago(&client, "0 seconds").await,
        "store_unreadable",
    );
    let read = until_told(&client, 2).await;
    assert_eq!(
        read[1].1,
        json!({"channel": "talk", "machine": "mac-a", "code": "store_unreadable", "held": false})
    );
    assert_eq!(settled(&client).await.len(), 2);
}

#[tokio::test]
async fn a_refusal_after_a_told_fault_of_our_side_is_told_again_as_a_hold() {
    let (database, client) = start("channel_pass_fault_then_hold", Some(true)).await;
    let held_sentence =
        "talk on mac-a refused the reader, so reading stops until you lift the hold.";
    let magpie = Magpie::start(vec![
        Reply::Stream(vec![SENTENCE.into()], None),
        Reply::Stream(vec![held_sentence.into()], None),
    ]);
    let _core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);

    // A good pass first, so no silence notice is owed among these.
    pass(&database, &ago(&client, "2 hours").await, "1");
    failed(&database, &ago(&client, "1 hour").await, "no_access");
    until_told(&client, 1).await;
    failed(&database, &ago(&client, "0 seconds").await, "signed_out");
    let read = until_told(&client, 2).await;
    assert_eq!(
        read[1].1,
        json!({"channel": "talk", "machine": "mac-a", "code": "signed_out", "held": true})
    );
    assert_eq!(held(&database), "held");
    assert_eq!(settled(&client).await.len(), 2);
}

#[tokio::test]
async fn a_fault_on_our_side_is_not_a_hold_and_the_next_pass_is_taken() {
    let (database, client) = start("channel_pass_fault", Some(true)).await;
    let sentence = "talk on mac-a could not be read: store unreadable.";
    let magpie = Magpie::start(vec![Reply::Stream(vec![sentence.into()], None)]);
    let _core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    // A good pass first, so the channel is not silent as well and the one reply is the fault's.
    pass(&database, &ago(&client, "1 minute").await, "0");

    failed(
        &database,
        &ago(&client, "0 seconds").await,
        "store_unreadable",
    );
    let read = until_told(&client, 1).await;
    assert_eq!(
        read[0].1,
        json!({"channel": "talk", "machine": "mac-a", "code": "store_unreadable", "held": false})
    );
    assert_eq!(held(&database), "not held");
    pass(&database, &ago(&client, "0 seconds").await, "1");
    let good: i32 = client
        .query_one("SELECT good_messages FROM channel.passes", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(good, 1);
}

#[tokio::test]
async fn an_older_report_neither_moves_a_time_back_nor_tells_a_told_fault_again() {
    let (database, client) = start("channel_pass_order", Some(true)).await;
    let (t1, t2, t3) = (
        ago(&client, "3 hours").await,
        ago(&client, "2 hours").await,
        ago(&client, "1 hour").await,
    );
    pass(&database, &t1, "1");
    failed(&database, &t2, "no_access");
    let magpie = Magpie::start(vec![Reply::Stream(vec![SENTENCE.into()], None)]);
    let _core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    until_told(&client, 1).await;

    // The good pass of T1 reported again is no new good pass, so the told fault stays told.
    pass(&database, &t1, "9");
    let at = |column: &'static str, time: String| {
        let sql = format!("SELECT {column} = $1::text::timestamptz, told FROM channel.passes");
        let client = &client;
        async move {
            let row = client.query_one(&sql, &[&time]).await.unwrap();
            (row.get::<_, bool>(0), row.get::<_, bool>(1))
        }
    };
    assert_eq!(at("good_at", t1.clone()).await, (true, true));
    assert_eq!(settled(&client).await.len(), 1);

    // A failed pass of T3, then the report of T2 late: the failed pass stays T3.
    failed(&database, &t3, "no_access");
    failed(&database, &t2, "no_access");
    assert_eq!(at("failed_at", t3).await, (true, true));
    assert_eq!(settled(&client).await.len(), 1);
}

#[tokio::test]
async fn lifting_a_hold_that_is_not_there_fails_and_writes_nothing() {
    let (database, client) = start("channel_pass_lift_none", Some(true)).await;
    let said = refused(&database, &["keep", "channels", "lift", "talk", "mac-a"]);
    assert!(said.contains("talk on mac-a is not on hold"), "{said}");
    let rows: i64 = client
        .query_one("SELECT count(*) FROM channel.passes", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(rows, 0);

    failed(
        &database,
        &ago(&client, "0 seconds").await,
        "store_unreadable",
    );
    let before = row(&client).await;
    let said = refused(&database, &["keep", "channels", "lift", "talk", "mac-a"]);
    assert!(said.contains("talk on mac-a is not on hold"), "{said}");
    assert_eq!(row(&client).await, before);
}

#[tokio::test]
async fn a_delayed_good_pass_after_a_lift_preserves_lifted_and_tells_the_next_fault() {
    let (database, client) = start("channel_pass_delayed_good_after_lift", Some(true)).await;
    let due = async || -> Vec<(String, Value)> {
        client
            .query("SELECT kind, data FROM channel.notices_due(now())", &[])
            .await
            .unwrap()
            .into_iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect()
    };
    let state = async || -> (bool, bool) {
        let row = client
            .query_one(
                "SELECT told, lifted FROM channel.passes WHERE channel = 'talk' AND machine = 'mac-a'",
                &[],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1))
    };

    let t1 = ago(&client, "6 hours").await;
    let t2 = ago(&client, "5 hours").await;
    let t3 = ago(&client, "4 hours").await;
    let t4 = ago(&client, "3 hours").await;
    let t5 = ago(&client, "2 hours").await;
    let t6 = ago(&client, "1 hour").await;

    pass(&database, &t1, "1");
    failed(&database, &t3, "signed_out");
    assert_eq!(
        due().await,
        [(
            "channel_failing".to_owned(),
            json!({"channel": "talk", "machine": "mac-a", "code": "signed_out", "held": true}),
        )]
    );
    database.lina_core(&["keep", "channels", "lift", "talk", "mac-a"]);
    assert_eq!(state().await, (true, true));

    // A delayed good pass (t1 < t2 <= t3) updates good_at but must preserve told and lifted.
    pass(&database, &t2, "4");
    assert_eq!(state().await, (true, true));

    // A new non-refusal fault after the lift is still told.
    failed(&database, &t4, "no_access");
    assert_eq!(
        due().await,
        [(
            "channel_failing".to_owned(),
            json!({"channel": "talk", "machine": "mac-a", "code": "no_access", "held": false}),
        )]
    );

    // A good pass after failed_at clears both told and lifted.
    failed(&database, &t5, "signed_out");
    assert_eq!(due().await.len(), 1);
    database.lina_core(&["keep", "channels", "lift", "talk", "mac-a"]);
    assert_eq!(state().await, (true, true));
    pass(&database, &t6, "1");
    assert_eq!(state().await, (false, false));
}
