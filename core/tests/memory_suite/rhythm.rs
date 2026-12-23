//! Weekly contact rhythm per room (lina#62). The expected numbers are worked out by hand from the rule in the issue.

use chrono::{DateTime, Utc};
use lina_core::memory::rhythm::{Ask, rhythm};
use serde_json::{Value, json};
use tokio_postgres::Client;

use crate::{EXPORT, cli_err, db_init, owner, owner_cli, support};

const NOW: &str = "2026-12-21T00:00:00Z";

async fn setup(name: &str) -> (support::Database, Client) {
    let db = db_init(name, &["alpha"]);
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let o = owner(&db).await;
    batch! { o, "INSERT INTO memory.channel_accounts (channel, key, read_since) VALUES
        ('talk', 'own', '2026-01-01Z'), ('talk', 'other', NULL);
        INSERT INTO memory.channel_rooms (account_id, key)
        SELECT account_id, 'room' FROM memory.channel_accounts WHERE key = 'own'" };
    (db, o)
}

/// `count` messages of one sender, a minute apart, from `before` before NOW.
async fn write(o: &Client, sender: &str, before: &str, count: i32) {
    ex! { o, "INSERT INTO memory.channel_messages (room_id, key, sender, ts, text, live)
        SELECT r.room_id, gen_random_uuid()::text, a.account_id,
            $1::text::timestamptz - $2::text::interval + n * interval '1 minute', 'x', false
        FROM memory.channel_rooms r, memory.channel_accounts a, generate_series(0, $3 - 1) AS n
        WHERE r.key = 'room' AND a.key = $4", NOW, before, count, sender };
}

/// Ten baseline weeks of 1 to 10 messages, oldest first, each one conversation; the owner opens every second one.
async fn ten_weeks(o: &Client) {
    for n in 1..=10 {
        let sender = if n % 2 == 0 { "own" } else { "other" };
        write(o, sender, &format!("{} days", 7 * (12 - n)), n).await;
    }
}

async fn ask(o: &Client, room: &str, now: &str) -> Value {
    let now: DateTime<Utc> = now.parse().unwrap();
    let ask = Ask {
        room,
        weeks: 12,
        session_gap_hours: 6,
        now,
    };
    rhythm(o, &ask).await.unwrap()
}

fn counts(answer: &Value) -> Vec<i64> {
    let weeks = answer["weeks"].as_array().unwrap();
    weeks
        .iter()
        .map(|w| w["messages"].as_i64().unwrap())
        .collect()
}

fn gaps(answer: &Value) -> Vec<bool> {
    let weeks = answer["weeks"].as_array().unwrap();
    weeks.iter().map(|w| w["coverage"] == "gap").collect()
}

#[tokio::test]
async fn weeks_quantiles_openers_and_flags_follow_the_rule() {
    let (_db, o) = setup("rhythm_rule").await;
    ten_weeks(&o).await;
    write(&o, "other", "7 days", 3).await;
    let low = ask(&o, "room", NOW).await;
    // A message at the very start of a block belongs to it, and only the ten elapsed weeks count.
    eq! { counts(&low), (1..=10).collect::<Vec<i64>>() };
    eq! { low["weeks"][0]["from"], "2026-10-05T00:00:00Z" };
    eq! { low["latest"]["from"], "2026-12-14T00:00:00Z" };
    eq! { low["latest"]["messages"], 3 };
    let usual = json!({
        "weeks": 10, "p25": 3.25, "median": 5.5, "p75": 7.75,
        "openers": {"owner": 5, "other": 5, "owner_share": 0.5, "other_share": 0.5}, "latest_flag": "low",
    });
    eq! { low["gaps_left_out"], usual };
    eq! { low["gaps_counted"], usual };
    // Above p75 + 5 = 12.75 is high; 12 is not.
    write(&o, "other", "5 days", 9).await;
    eq! { ask(&o, "room", NOW).await["gaps_counted"]["latest_flag"], "usual" };
    write(&o, "other", "4 days", 1).await;
    eq! { ask(&o, "room", NOW).await["gaps_counted"]["latest_flag"], "high" };
    // Three weeks earlier only seven baseline weeks have elapsed.
    let early = ask(&o, "room", "2026-11-30T00:00:00Z").await;
    eq! { counts(&early), (1..=7).collect::<Vec<i64>>() };
    eq! { early["gaps_counted"]["latest_flag"], "not_judged" };
}

#[tokio::test]
async fn a_conversation_opens_only_after_more_than_the_gap() {
    let (_db, o) = setup("rhythm_openers").await;
    // The first message opens a conversation just before the latest week; exactly six hours later it still runs.
    write(&o, "own", "7 days 1 hour", 1).await;
    write(&o, "other", "6 days 19 hours", 1).await;
    write(&o, "own", "6 days 12 hours 59 minutes 59 seconds", 1).await;
    write(&o, "other", "6 days 12 hours", 1).await;
    let answer = ask(&o, "room", NOW).await;
    eq! { answer["latest"]["messages"], 3 };
    eq! { answer["latest"]["openers"], json!({"owner": 1, "other": 0, "owner_share": 1.0, "other_share": 0.0}) };
}

#[tokio::test]
async fn a_stopped_source_is_a_gap_and_not_a_quiet_week() {
    let (_db, o) = setup("rhythm_gaps").await;
    ten_weeks(&o).await;
    // Read again since, but silent from the start of the third week before now.
    batch! { o, "INSERT INTO memory.channel_passes (channel, node, good_at, good_messages)
        VALUES ('talk', 'm1', '2026-12-20T23:50:00Z', 0);
        INSERT INTO memory.channel_silences VALUES ('talk', '2026-11-30T00:00:00Z')" };
    let past = ask(&o, "room", NOW).await;
    eq! { gaps(&past), [vec![false; 8], vec![true, false]].concat() };
    eq! { past["gaps_left_out"]["weeks"], 9 };
    // Without the week of 9 messages: 1 to 8 and 10.
    eq! { past["gaps_left_out"]["p75"], json!(7.0) };
    eq! { past["gaps_counted"]["p75"], json!(7.75) };
    eq! { past["gaps_left_out"]["latest_flag"], "low" };

    // Now stopped for ten days: the latest week cannot be called low, and the old count still is.
    batch! { o, "DELETE FROM memory.channel_silences;
        UPDATE memory.channel_passes SET good_at = '2026-12-11T00:00:00Z',
            failed_at = '2026-12-12T00:00:00Z', failed_code = 'timeout'" };
    let stopped = ask(&o, "room", NOW).await;
    eq! { gaps(&stopped), [vec![false; 9], vec![true]].concat() };
    eq! { stopped["latest"]["coverage"], "gap" };
    eq! { stopped["gaps_left_out"]["latest_flag"], "not_judged" };
    eq! { stopped["gaps_counted"]["latest_flag"], "low" };

    // One failed pass after a recent good one is not a stopped source.
    batch! { o, "UPDATE memory.channel_passes SET good_at = '2026-12-20T23:40:00Z', failed_at = '2026-12-20T23:50:00Z'" };
    let brief = ask(&o, "room", NOW).await;
    eq! { gaps(&brief), vec![false; 10] };
    eq! { brief["latest"]["coverage"], "not_known" };
}

#[tokio::test]
async fn a_stopped_machine_is_no_gap_while_another_reads_the_channel() {
    let (_db, o) = setup("rhythm_machines").await;
    ten_weeks(&o).await;
    batch! { o, "INSERT INTO memory.channel_passes
            (channel, node, good_at, good_messages, failed_at, failed_code, held_at)
        VALUES ('talk', 'failed', '2026-10-01Z', 0, '2026-10-02Z', 'timeout', NULL),
            ('talk', 'held', '2026-10-01Z', 0, '2026-10-02Z', 'signed_out', '2026-10-02Z'),
            ('talk', 'good', '2026-12-20T23:50:00Z', 0, NULL, NULL, NULL)" };
    let read = ask(&o, "room", NOW).await;
    eq! { gaps(&read), vec![false; 10] };
    eq! { read["latest"]["coverage"], "not_known" };
    eq! { read["gaps_left_out"], read["gaps_counted"] };

    // Once every machine has stopped, the gap starts at the last good pass on any of them.
    batch! { o, "UPDATE memory.channel_passes SET good_at = '2026-12-11Z' WHERE node = 'good'" };
    let stopped = ask(&o, "room", NOW).await;
    eq! { gaps(&stopped), [vec![false; 9], vec![true]].concat() };
    eq! { stopped["latest"]["coverage"], "gap" };

    // Without a good pass on any machine it starts at the first failure.
    batch! { o, "UPDATE memory.channel_passes SET good_at = NULL, good_messages = NULL" };
    eq! { gaps(&ask(&o, "room", NOW).await), vec![true; 10] };
}

#[tokio::test]
async fn rooms_of_one_person_are_summed_only_after_the_owner_confirms() {
    let (db, o) = setup("rhythm_person").await;
    db.lina_core(&["keep", "channels", EXPORT]);
    let now = "2026-11-20T00:00:00+09:00";
    let apart = ask(&o, "talk:r-mira", now).await;
    eq! { (&apart["rooms"], &apart["latest"]["messages"]), (&json!(1), &json!(2)) };
    eq! { apart["gaps_counted"]["median"], Value::Null };
    db.lina_core(&["roster", "answer", "1", "same"]);
    // The hiking room holds someone else too, so it stays out.
    let one = ask(&o, "talk:r-mira", now).await;
    eq! { (&one["rooms"], &one["latest"]["messages"]), (&json!(2), &json!(4)) };

    let printed: Value =
        serde_json::from_str(&db.lina_core(&["messages", "rhythm", "talk:r-mira", "--weeks", "2"]))
            .unwrap();
    eq! { printed["rooms"], 2 };
    db.lina_core(&["keep", "channels", "leave-out", "talk", "t-rin", "r-mira"]);
    let gone = cli_err(&owner_cli(&db, &["messages", "rhythm", "talk:r-mira"]));
    ok! { gone.contains("no room that is read is named talk:r-mira"), "{gone}" };
}
