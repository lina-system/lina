//! The one-time import of messages from before an account was connected (lina#1911).

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use lina_core::large_files::LargeFiles;
use lina_core::memory::{Extract, Refiner};
use lina_core::serve;
use lina_core::store::{AgentId, OwnerStore, Store};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio_postgres::Client;

use crate::magpie::{Magpie, Reply, Request};
use crate::server::Core;
use crate::support::{self, Database};
use crate::turn_extraction::wait_for;
use crate::{db_init, owner, owner_cli, store, tmp_dir};

const OWN: &str = "t-rin";

/// A message as the collector writes it: `minute` counts from a fixed day before any account is connected.
fn collected(
    source: &str,
    account: Option<&str>,
    room: &str,
    id: &str,
    author: &str,
    minute: u32,
) -> Value {
    let identity = json!([source, room, id]).to_string();
    json!({
        "source": source, "room_id": room, "native_id": id, "account": account, "author_id": author,
        "uid": base16ct::lower::encode_string(&Sha256::digest(identity)),
        "ts": format!("2026-01-{:02}T{:02}:{:02}:00Z", 2 + minute / 1440, minute / 60 % 24, minute % 60),
        "text": format!("{id} at the harbour"), "attachments": [], "ingest_path": "archive",
    })
}

fn spool(name: &str, messages: &[Value]) -> PathBuf {
    let path = tmp_dir(name).join("events.jsonl");
    append(&path, messages);
    path
}

fn append(path: &Path, messages: &[Value]) {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    for message in messages {
        let event = message["uid"].as_str().unwrap()[..32].to_owned();
        writeln!(
            file,
            "{}",
            json!({"version": 1, "event_id": event, "messages": [message]})
        )
        .unwrap();
    }
}

fn keep(db: &Database, spool: &Path) {
    db.lina_core(&["keep", spool.to_str().unwrap()]);
}

/// Connects the owner's account with one message handed in now, which also makes the room.
fn connect(db: &Database, name: &str, channel: &str, room: &str, sender: &str) {
    hand_in(db, name, channel, room, "live", sender);
}

/// Hands in one live message.
fn hand_in(db: &Database, name: &str, channel: &str, room: &str, id: &str, sender: &str) {
    let export = tmp_dir(name).join("export.jsonl");
    let line = json!({
        "channel": channel, "account": OWN, "room": room, "id": id, "sender": sender,
        "ts": "2099-01-01T00:00:00Z", "text": format!("The message {id}."),
    });
    fs::write(&export, line.to_string()).unwrap();
    db.lina_core(&["keep", "channels", export.to_str().unwrap()]);
}

fn backfill(db: &Database) -> String {
    db.lina_core(&["keep", "channels", "backfill"])
}

/// The keys of the imported messages in the order they were stored.
async fn imported(c: &Client) -> Vec<String> {
    rows! { c, "SELECT key FROM channels.messages WHERE NOT live ORDER BY message_id" }
}

/// The source a request asks the model about.
fn asked(request: &Request) -> String {
    let body = request.body.to_string();
    let (_, item) = body.split_once("[1] source: ").unwrap();
    item.split(' ').next().unwrap().to_owned()
}

/// Lets the extract refiner work until it has nothing more to do today, and returns the keys of all messages the model
/// was asked about so far, in order.
async fn refine(s: &Store, c: &Client, mock: &Magpie) -> Vec<String> {
    let model = lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
    let (job, agent) = (Extract::Remaining, AgentId::new("a"));
    while let Some(batch) = sc!(s, "a", |tx| job.next(tx).await) {
        let output = job.refine(&model, &agent, &batch).await.unwrap();
        sc!(s, "a", |tx| job.store(tx, batch, output).await);
    }
    let mut keys = Vec::new();
    for source in mock.requests().iter().map(asked) {
        keys.push(q1!(
            c,
            "SELECT key FROM channels.messages WHERE 'chan:' || message_id = $1",
            source
        ));
    }
    keys
}

async fn collector_rows(c: &Client) -> Vec<String> {
    rows! { c, "SELECT to_jsonb(m)::text FROM talk.messages AS m WHERE source = 'messages' ORDER BY message_id" }
}

#[tokio::test]
async fn a_killed_import_resumes_newest_first_without_a_duplicate_and_leaves_the_collector_store_as_it_was()
 {
    let db = support::database("backfill_resume");
    let ids: Vec<String> = (0..700).map(|n| format!("m-{n:03}")).collect();
    let messages: Vec<Value> = (0..700)
        .map(|n| collected("kakao", Some(OWN), "r", &ids[n as usize], "mira", n))
        .collect();
    let spool = spool("backfill_resume", &messages);
    keep(&db, &spool);
    connect(&db, "backfill_resume_live", "kakao", "r", "mira");
    let c = owner(&db).await;
    let before = (fs::read(&spool).unwrap(), collector_rows(&c).await);

    // An open insert of the oldest message stops the second batch, which holds that message.
    let blocker = owner(&db).await;
    batch!(
        blocker,
        "BEGIN; INSERT INTO channels.messages (room_id, key, sender, ts, text, live)
        SELECT room_id, 'm-000', sender, ts, text, false FROM channels.messages"
    );
    let mut import = Command::new(env!("CARGO_BIN_EXE_lina-core"))
        .args(["keep", "channels", "backfill"])
        .env("LINA_STORE_OWNER_DSN", db.owner_dsn())
        .env("LINA_STORE_DSN", db.app_dsn())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    wait_for(&c, "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database()
        AND cardinality(pg_blocking_pids(pid)) > 0) AND (SELECT count(*) = 500 FROM channels.messages WHERE NOT live)")
    .await;
    import.kill().unwrap();
    import.wait().unwrap();
    batch!(blocker, "ROLLBACK");
    let newest_first: Vec<String> = ids.iter().rev().cloned().collect();
    eq! { imported(&c).await, newest_first[..500] };

    let said = backfill(&db);
    ok! { said.contains("brought in 200 earlier messages; nothing older is left"), "{said}" };
    eq! { imported(&c).await, newest_first };
    let said = backfill(&db);
    ok! { said.contains("brought in 0 earlier messages"), "{said}" };
    eq! { (fs::read(&spool).unwrap(), collector_rows(&c).await), before };

    // What the collector stores later is taken in too, and nothing twice.
    append(
        &spool,
        &[collected("kakao", Some(OWN), "r", "late", "mira", 5)],
    );
    keep(&db, &spool);
    backfill(&db);
    eq! { imported(&c).await, [newest_first, vec!["late".to_owned()]].concat() };
}

/// The program that serves the core here is this test, so an import started as a second process would never happen.
#[tokio::test]
async fn a_served_core_without_a_spool_runs_one_import_at_a_time_itself() {
    let db = support::database("backfill_served");
    let messages: Vec<Value> = (0..3)
        .map(|n| collected("kakao", Some(OWN), "r", &format!("m-{n}"), "mira", n))
        .collect();
    keep(&db, &spool("backfill_served", &messages));
    connect(&db, "backfill_served_live", "kakao", "r", "mira");
    let c = owner(&db).await;
    let due = "UPDATE public.routines SET state = 'on', next_due = now() WHERE job = 'keep'";
    batch!(c, due);
    // Another writer holds the intake lock, so the first import still runs when the job is due again.
    let blocker = owner(&db).await;
    batch!(blocker, "SELECT pg_advisory_lock(4210019)");
    let owner_store = OwnerStore::connect(db.owner_dsn().parse().unwrap(), 2)
        .await
        .unwrap();
    let model = Magpie::start(vec![]);
    let home = tmp_dir("backfill_served_home");
    let core = serve::Core {
        app: None,
        cors: None,
        engine: home.join("no-engine"),
        engine_limit: serve::DEFAULT_ENGINE_LIMIT,
        forge: None,
        forge_sync: None,
        goal_driver: false,
        hold: Duration::from_secs(1800),
        large_files: LargeFiles::built_in(home.join("large-files")),
        home,
        lease: Duration::from_secs(90),
        model: lina_core::model::Magpie::new(&model.base_url(), "synthetic-magpie-key").unwrap(),
        owner: serve::Owner::local(),
        owner_store: owner_store.clone(),
        screen_summaries: None,
        secrets: None,
        spool: None,
        stall: lina_core::goals::STALL,
        store: store(&db, 8).await,
        preview_life: Duration::from_secs(1800),
        public_url: None,
        ticket_life: Duration::from_secs(30),
        tool_limit: Duration::from_secs(60),
        token: "synthetic-app-token".into(),
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    tokio::spawn(serve::serve(listener, core));
    // Only who waits for a lock of the import: the core's other work can wait for a lock of its own at any moment. The
    // first import holds the keep lock (4210018) while it waits for the intake lock, so a second one waits for that.
    let waiting = "pg_locks WHERE locktype = 'advisory' AND classid = 0 AND objid IN (4210018, 4210019) AND objsubid = 1
        AND NOT granted AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";
    wait_for(&c, &format!("SELECT EXISTS (SELECT FROM {waiting})")).await;
    // By the time the core looks at its jobs a second time, a second import would long hold the other connection.
    for _ in 0..2 {
        batch!(c, due);
        wait_for(
            &c,
            "SELECT next_due > now() FROM public.routines WHERE job = 'keep'",
        )
        .await;
    }
    let free = tokio::time::timeout(Duration::from_secs(5), owner_store.client()).await;
    drop(
        free.expect("a second import holds the last owner connection")
            .unwrap(),
    );
    eq! { cnt!(c, waiting), 1 };
    batch!(blocker, "SELECT pg_advisory_unlock(4210019)");
    wait_for(
        &c,
        "SELECT count(*) = 3 FROM channels.messages WHERE NOT live",
    )
    .await;
    eq! { imported(&c).await, ["m-2", "m-1", "m-0"] };
}

#[tokio::test]
async fn the_import_adds_no_more_than_the_days_calls_have_left() {
    let db = support::database("backfill_allowance");
    let messages: Vec<Value> = (0..5)
        .map(|n| collected("kakao", Some(OWN), "r", &format!("m-{n}"), "mira", n))
        .collect();
    keep(&db, &spool("backfill_allowance", &messages));
    // The owner wrote in the room, so each message costs a call.
    connect(&db, "backfill_allowance_live", "kakao", "r", OWN);
    let c = owner(&db).await;
    batch!(
        c,
        "INSERT INTO memory.extraction_call_events (at) SELECT now() FROM generate_series(1, 1998)"
    );
    let said = backfill(&db);
    ok! { said.contains("brought in 2 earlier messages; the rest waits"), "{said}" };
    eq! { imported(&c).await, ["m-4", "m-3"] };
    ok! { backfill(&db).contains("brought in 0 earlier messages; the rest waits") };
    // Once the refiner has read them, the next two follow.
    batch!(
        c,
        "UPDATE channels.messages SET history_read = true WHERE NOT live"
    );
    backfill(&db);
    eq! { imported(&c).await, ["m-4", "m-3", "m-2", "m-1"] };
}

#[tokio::test]
async fn all_accounts_import_their_newest_messages_first_within_the_days_calls() {
    let db = support::database("backfill_accounts");
    // The account connected first has the older message of each pair, the last one only the oldest message.
    let mut messages: Vec<Value> = (0..6)
        .map(|n| {
            let (channel, room) = if n % 2 == 0 {
                ("kakao", "k")
            } else {
                ("slack", "s")
            };
            collected(
                channel,
                Some(OWN),
                room,
                &format!("{room}-{n}"),
                "mira",
                n + 1,
            )
        })
        .collect();
    messages.push(collected("line", Some(OWN), "l", "l-0", "mira", 0));
    keep(&db, &spool("backfill_accounts", &messages));
    connect(&db, "backfill_accounts_kakao", "kakao", "k", OWN);
    connect(&db, "backfill_accounts_slack", "slack", "s", OWN);
    connect(&db, "backfill_accounts_line", "line", "l", OWN);
    let c = owner(&db).await;
    batch!(
        c,
        "INSERT INTO memory.extraction_call_events (at) SELECT now() FROM generate_series(1, 1997)"
    );
    let said = backfill(&db);
    ok! { said.contains("brought in 3 earlier messages; the rest waits"), "{said}" };
    eq! { imported(&c).await, ["s-5", "k-4", "s-3"] };
    let started = "SELECT channel FROM channels.backfills JOIN channels.accounts USING (account_id) ORDER BY channel";
    eq! { rows! { c, started => |r| r.get::<_, String>(0) }, ["kakao", "slack"] };
    // Accounts that have started and one that has not go on in the same order.
    batch!(
        c,
        "UPDATE channels.messages SET history_read = true WHERE NOT live;
        DELETE FROM memory.extraction_call_events"
    );
    let said = backfill(&db);
    ok! { said.contains("brought in 4 earlier messages; nothing older is left"), "{said}" };
    eq! { imported(&c).await, ["s-5", "k-4", "s-3", "k-2", "s-1", "k-0", "l-0"] };
    ok! { backfill(&db).contains("brought in 0 earlier messages; nothing older is left") };
}

#[tokio::test]
async fn a_room_the_owner_turns_out_to_have_written_in_pauses_the_import_and_waits_behind_live_messages()
 {
    let db = db_init("backfill_flip", &["a"]);
    // Newest first, the import meets the owner's only message, m-5, in its second batch.
    let messages: Vec<Value> = (0..10)
        .map(|n| {
            let author = if n == 5 { OWN } else { "mira" };
            collected("kakao", Some(OWN), "r", &format!("m-{n}"), author, n)
        })
        .collect();
    keep(&db, &spool("backfill_flip", &messages));
    connect(&db, "backfill_flip_live", "kakao", "r", "mira");
    let c = owner(&db).await;
    // The collector's originals are read already, and three of today's calls are left.
    batch!(
        c,
        "INSERT INTO memory.refine_marks (refiner, subject, mark)
            SELECT 'extract', '*', max(message_id)::text FROM talk.messages;
        INSERT INTO memory.extraction_call_events (at) SELECT now() FROM generate_series(1, 1997)"
    );
    let said = backfill(&db);
    ok! { said.contains("brought in 6 earlier messages; the rest waits"), "{said}" };
    eq! { imported(&c).await, ["m-9", "m-8", "m-7", "m-6", "m-5", "m-4"] };

    hand_in(&db, "backfill_flip_later", "kakao", "r", "later", "mira");
    let model = Magpie::answering(|request| {
        let source = asked(request);
        let line = json!({"source_id": source, "who": "Mira", "when": "2026-01-02", "what": format!("Fact of {source}")});
        Reply::Stream(vec![line.to_string()], None)
    });
    let s = store(&db, 1).await;
    eq! { refine(&s, &c, &model).await, ["live", "later", "m-9"] };
    eq! { cnt!(c, "memory.extraction_call_events"), 2000 };
    let said = backfill(&db);
    ok! { said.contains("brought in 0 earlier messages; the rest waits"), "{said}" };

    // The next day has calls again: the import ends and the refiner goes on where it stopped.
    batch!(
        c,
        "UPDATE memory.extraction_call_events SET at = at - interval '2 days';
        UPDATE memory.extraction_calls SET day = day - 2"
    );
    let said = backfill(&db);
    ok! { said.contains("brought in 4 earlier messages; nothing older is left"), "{said}" };
    eq! { refine(&s, &c, &model).await, [
        "live", "later", "m-9", "m-8", "m-7", "m-6", "m-5", "m-4", "m-3", "m-2", "m-1", "m-0",
    ] };
}

#[tokio::test]
async fn an_import_takes_its_own_account_into_included_rooms_and_nothing_forgotten_or_left_out() {
    let db = support::database("backfill_scope");
    let mail = "mail";
    let mut gone = collected(mail, Some(OWN), "new", "deleted", "mira", 6);
    gone["deleted"] = json!(1);
    let messages = [
        collected(mail, Some(OWN), "out", "left-out", "mira", 1),
        collected(mail, Some(OWN), "live", "forgotten", "mira", 2),
        collected(mail, Some("someone"), "new", "other-account", "mira", 3),
        collected(mail, None, "new", "no-account", "mira", 4),
        collected(mail, Some(OWN), "new", "first-seen", "team", 5),
        gone,
        collected("imessage", Some(OWN), "sms", "text", "mira", 7),
        collected("slack", Some(OWN), "new", "not-connected", "mira", 8),
        collected(mail, Some(OWN), "live", "live", "mira", 9),
    ];
    keep(&db, &spool("backfill_scope", &messages));
    connect(&db, "backfill_scope_out", mail, "out", "mira");
    db.lina_core(&["keep", "channels", "leave-out", mail, OWN, "out"]);
    connect(&db, "backfill_scope_live", mail, "live", "mira");
    connect(&db, "backfill_scope_sms", "messages", "sms", "mira");
    let c = owner(&db).await;
    batch!(c, "INSERT INTO memory.forgotten (kind, target_key, channel_room_id, channel_key, agent_id, person_ref, order_message_id)
        SELECT 'chan', 'chan:0', room_id, 'forgotten', '*', 'owner', (SELECT min(message_id) FROM talk.messages)
        FROM channels.rooms WHERE key = 'live'");
    let said = backfill(&db);
    ok! { said.contains("1 stored mail messages name the account someone, which is not connected, and stay out"), "{said}" };
    ok! { said.contains("1 stored mail messages name no account and stay out"), "{said}" };
    let mut keys = imported(&c).await;
    keys.sort();
    eq! { keys, ["first-seen", "text"] };
    let held: Vec<String> = rows! { c, "SELECT m.text FROM channels.messages AS m JOIN channels.rooms AS r USING (room_id)
    WHERE r.key = 'live' AND m.key = 'live'" };
    eq! { held, ["The message live."] };
    let out: Vec<(String, bool)> = rows! { c, "SELECT r.key, r.left_out FROM channels.rooms AS r ORDER BY r.key" => |r| (r.get(0), r.get(1)) };
    let expected = [
        ("live", false),
        ("new", false),
        ("out", true),
        ("sms", false),
    ];
    eq! { out, expected.map(|(key, left)| (key.to_owned(), left)) };
}

#[tokio::test]
async fn an_import_takes_only_the_names_that_provably_or_by_the_owners_word_are_the_account() {
    let db = support::database("backfill_names");
    let hashed = base16ct::lower::encode_string(&Sha256::digest(OWN));
    let messages = [
        // One message, stored under two names.
        collected("kakao", Some("home"), "r", "twice", "mira", 1),
        collected("kakao", Some(&hashed), "r", "twice", "mira", 1),
        collected("kakao", Some(&hashed), "r", "hashed", "mira", 2),
        collected("kakao", Some("home"), "r", "named", "mira", 3),
        collected("kakao", Some("other"), "r", "unnamed", "mira", 4),
        collected("discord", Some(OWN), "501", "in-channel", "mira", 5),
        collected("discord", Some(OWN), "harbour", "no-channel", "mira", 6),
        collected("discord", Some(&hashed), "501", "hash-elsewhere", "mira", 7),
    ];
    keep(&db, &spool("backfill_names", &messages));
    connect(&db, "backfill_names_kakao", "kakao", "r", "mira");
    connect(&db, "backfill_names_discord", "discord", "501", "mira");
    let c = owner(&db).await;
    let said = backfill(&db);
    for (source, name) in [("discord", hashed.as_str()), ("kakao", "other")] {
        let line = format!("1 stored {source} messages name the account {name}, which");
        ok! { said.contains(&line), "{said}" };
    }
    ok! { said.contains("; 1 have no usable room, id or sender"), "{said}" };
    ok! { !imported(&c).await.contains(&"named".to_owned()) };

    db.lina_core(&["keep", "channels", "collector-name", "kakao", OWN, "home"]);
    let said = backfill(&db);
    ok! { !said.contains("account home"), "{said}" };
    let mut keys = imported(&c).await;
    keys.sort();
    eq! { keys, ["hashed", "in-channel", "named", "twice"] };
    ok! { backfill(&db).contains("brought in 0 earlier messages") };

    // Once a second connected account has a given name as its key, the name is that account's.
    db.lina_core(&["keep", "channels", "collector-name", "kakao", OWN, "second"]);
    batch!(
        c,
        "INSERT INTO channels.accounts (channel, key, read_since) VALUES ('kakao', 'second', now())"
    );
    let message = collected("kakao", Some("second"), "s", "for-second", "mira", 8);
    keep(&db, &spool("backfill_names_second", &[message]));
    backfill(&db);
    let owners: Vec<String> = rows! { c, "SELECT a.key FROM channels.messages AS m JOIN channels.rooms AS r USING (room_id)
    JOIN channels.accounts AS a ON a.account_id = r.account_id WHERE m.key = 'for-second'" };
    eq! { owners, ["second"] };

    // A sender and an unknown account are not connected; a name stays with its account, and so do a key and its hash.
    let second = base16ct::lower::encode_string(&Sha256::digest("second"));
    for (channel, account, name) in [
        ("kakao", "mira", "free"),
        ("line", OWN, "free"),
        ("kakao", "second", "home"),
        ("kakao", "second", OWN),
        ("kakao", OWN, second.as_str()),
    ] {
        let args = ["keep", "channels", "collector-name", channel, account, name];
        ok! { !owner_cli(&db, &args).status.success(), "{channel} {account} {name}" };
    }
}

/// For Messages the collector writes "me" as the owner's id and name; the other collectors write the plain author id.
#[tokio::test]
async fn the_owners_earlier_words_are_the_connected_accounts() {
    let db = support::database("backfill_authors");
    let hashed = base16ct::lower::encode_string(&Sha256::digest(OWN));
    let mut own = collected("imessage", Some(OWN), "sms", "own-sms", "me", 1);
    own["author_name"] = json!("me");
    let messages = [
        own,
        collected("imessage", Some(OWN), "sms", "their-sms", "mira", 2),
        collected("kakao", Some(&hashed), "r", "own-kakao", OWN, 3),
        collected("discord", Some(OWN), "501", "someone-called-me", "me", 4),
    ];
    keep(&db, &spool("backfill_authors", &messages));
    connect(&db, "backfill_authors_sms", "messages", "sms", "mira");
    connect(&db, "backfill_authors_kakao", "kakao", "r", "mira");
    connect(&db, "backfill_authors_discord", "discord", "501", "mira");
    let c = owner(&db).await;
    backfill(&db);
    let senders: Vec<String> = rows! { c, "SELECT concat_ws(' ', m.key, a.key, a.name, a.read_since IS NOT NULL)
    FROM channels.messages AS m JOIN channels.accounts AS a ON a.account_id = m.sender WHERE NOT m.live ORDER BY m.ts" };
    eq! { senders, [
        format!("own-sms {OWN} t"),
        "their-sms mira f".to_owned(),
        format!("own-kakao {OWN} t"),
        "someone-called-me me f".to_owned(),
    ] };
    // The refiner reads the rooms the owner wrote in, newest first, and not the Discord room.
    let mut queued = Vec::new();
    while let Some(row) = c
        .query_opt(
            "SELECT m.message_id, m.key FROM channels.extract_history_next('UTC') AS n
            JOIN channels.messages AS m USING (message_id)",
            &[],
        )
        .await
        .unwrap()
    {
        queued.push(row.get::<_, String>(1));
        c.execute(
            "UPDATE channels.messages SET history_read = true WHERE message_id = $1",
            &[&row.get::<_, i64>(0)],
        )
        .await
        .unwrap();
    }
    eq! { queued, ["own-kakao", "their-sms", "own-sms"] };
}

#[tokio::test]
async fn an_earlier_message_reaches_refinement_search_to_do_evidence_and_the_summary_read() {
    let db = db_init("backfill_reach", &["a"]);
    let earlier = collected("kakao", Some(OWN), "r", "ferry", "mira", 0);
    keep(&db, &spool("backfill_reach", &[earlier]));
    connect(&db, "backfill_reach_live", "kakao", "r", OWN);
    let c = owner(&db).await;
    backfill(&db);
    let id: i64 = q1!(
        c,
        "SELECT message_id FROM channels.messages WHERE key = 'ferry' AND NOT live"
    );
    let live: i64 = q1!(c, "SELECT message_id FROM channels.messages WHERE live");

    let s = store(&db, 1).await;
    let found: Vec<String> = sc!(&s, "a", |tx| {
        Ok(
            trows! { tx, "SELECT ref FROM memory.search_channels(ARRAY['harbour'], 'kakao', NULL, 10)" },
        )
    });
    eq! { found, [format!("chan:{id}")] };
    let shown: bool = q1!(c, "SELECT channels.shown($1)", id);
    ok! { shown, "a to-do may show evidence from it" };
    let eligible: Vec<i64> =
        rows! { c, "SELECT message_id FROM channels.included_messages() ORDER BY ts" };
    eq! { eligible, [id, live] };

    // The kept original is read first, then the live message, then the earlier one.
    let kept: String = q1!(
        c,
        "SELECT 'msg:' || uid FROM talk.messages WHERE source = 'messages'"
    );
    let fact = |source: &str, what: &str| {
        let line = json!({"source_id": source, "who": "Mira", "when": "2026-01-02", "what": what});
        Reply::Stream(vec![line.to_string()], None)
    };
    let model = Magpie::start(vec![
        fact(&kept, "Mira keeps a boat"),
        fact(&format!("chan:{live}"), "Mira greeted Rin"),
        fact(&format!("chan:{id}"), "The ferry stood in port"),
    ]);
    let _core = Core::start(&db, &model);
    wait_for(
        &c,
        "SELECT history_read FROM channels.messages WHERE key = 'ferry'",
    )
    .await;
    let sources: Vec<i64> =
        rows! { c, "SELECT message_id FROM memory.line_channel_sources ORDER BY message_id" };
    eq! { sources, [live, id] };
}
