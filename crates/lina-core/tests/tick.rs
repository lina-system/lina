//! The routines' tick (lina#1144, check W7 of the build 3 design on lina#1306): through the public functions against
//! a migrated test store with `now` injected, and through the real `lina-core serve` with a mock magpie.

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, TimeDelta, Utc};
use lina_core::routine::{self, RoutineError};
use lina_core::store::{AgentId, Store};
use lina_core::tick::tick;
use lina_core::work::{RoutineChange, RoutineId};
use magpie::{Magpie, Reply};
use serde_json::json;
use server::{Core, TOKEN};
use support::Database;
use uuid::Uuid;

const PROMPT: &str = "Write down what changed.";

fn instant(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text).unwrap().to_utc()
}

fn alpha(name: &str) -> Database {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    database
}

async fn set(
    store: &Store,
    name: &str,
    change: RoutineChange<'_>,
    now: DateTime<Utc>,
) -> RoutineId {
    routine::set(store, &AgentId::new("alpha"), name, change, now)
        .await
        .unwrap()
        .unwrap()
}

fn new(cron: &'static str, zone: &'static str) -> RoutineChange<'static> {
    RoutineChange {
        cron: Some(cron),
        zone: Some(zone),
        prompt: Some(PROMPT),
        on: None,
    }
}

/// Each fire as (slot, missed), by routine, in slot order.
async fn fires(store: &Store) -> BTreeMap<Uuid, Vec<(DateTime<Utc>, i32)>> {
    let mut fires: BTreeMap<Uuid, Vec<_>> = BTreeMap::new();
    let rows = store
        .shared(async |transaction| {
            Ok(transaction
                .query(
                    "SELECT routine_id, slot, missed FROM work.fires ORDER BY slot",
                    &[],
                )
                .await?)
        })
        .await
        .unwrap();
    for row in rows {
        fires
            .entry(row.get(0))
            .or_default()
            .push((row.get::<_, SystemTime>(1).into(), row.get(2)));
    }
    fires
}

/// The ids of the events after `cursor`, each checked to be a work event of kind routine, and the new cursor.
async fn routine_events(store: &Store, cursor: i64) -> (Vec<Uuid>, i64) {
    let events = store.events_after(cursor).await.unwrap();
    let next = events.last().map_or(cursor, |event| event.seq);
    let ids = events
        .iter()
        .map(|event| {
            assert_eq!(
                (event.source.as_str(), event.kind.as_str()),
                ("work", "routine")
            );
            event.id.parse().unwrap()
        })
        .collect();
    (ids, next)
}

/// Two ticks at `now` at once; the turns they returned.
async fn race(store: &Store, now: DateTime<Utc>) -> usize {
    let (first, second) = tokio::join!(tick(store, now), tick(store, now));
    first.len() + second.len()
}

#[tokio::test]
async fn racing_ticks_fire_each_slot_once_across_a_fold_and_catch_up_once() {
    let database = alpha("tick_fold");
    let store = Store::connect(&database.app_dsn(), 4).await.unwrap();
    // New York falls back at 06:00Z on 2026-11-01.
    let set_at = instant("2026-11-01T03:00:00Z");
    let night = set(
        &store,
        "night",
        new("30 1 * * *", "America/New_York"),
        set_at,
    )
    .await;
    let hourly = set(
        &store,
        "hourly",
        new("0 * * * *", "America/New_York"),
        set_at,
    )
    .await;
    let seoul = set(&store, "seoul", new("0 14 * * *", "Asia/Seoul"), set_at).await;
    let cursor = store.last_event().await.unwrap();

    let mut turns = 0;
    let mut now = set_at;
    while now <= instant("2026-11-01T09:00:00Z") {
        turns += race(&store, now).await;
        now += TimeDelta::minutes(30);
    }
    let window = |slots: &[&str]| -> Vec<(DateTime<Utc>, i32)> {
        slots.iter().map(|slot| (instant(slot), 0)).collect()
    };
    let mut expected = BTreeMap::from([
        // The first 01:30 only, never the second at 06:30Z.
        (night.0, window(&["2026-11-01T05:30:00Z"])),
        // Both passes of the repeated hour are two instants.
        (
            hourly.0,
            window(&[
                "2026-11-01T04:00:00Z",
                "2026-11-01T05:00:00Z",
                "2026-11-01T06:00:00Z",
                "2026-11-01T07:00:00Z",
                "2026-11-01T08:00:00Z",
                "2026-11-01T09:00:00Z",
            ]),
        ),
        (seoul.0, window(&["2026-11-01T05:00:00Z"])),
    ]);
    assert_eq!(fires(&store).await, expected);

    // Downtime: each routine fires its latest due slot once and counts the others.
    turns += race(&store, instant("2026-11-04T09:10:00Z")).await;
    for (routine, slot, missed) in [
        (night, "2026-11-04T06:30:00Z", 2),
        (hourly, "2026-11-04T09:00:00Z", 71),
        (seoul, "2026-11-04T05:00:00Z", 2),
    ] {
        expected
            .get_mut(&routine.0)
            .unwrap()
            .push((instant(slot), missed));
    }
    let fired = fires(&store).await;
    assert_eq!(fired, expected);
    let next_due: BTreeMap<Uuid, DateTime<Utc>> = store
        .shared(async |transaction| {
            Ok(transaction
                .query(
                    "SELECT routine_id, next_due FROM work.routines WHERE job IS NULL",
                    &[],
                )
                .await?
                .iter()
                .map(|row| (row.get(0), row.get::<_, SystemTime>(1).into()))
                .collect())
        })
        .await
        .unwrap();
    assert_eq!(
        next_due,
        BTreeMap::from([
            (night.0, instant("2026-11-05T06:30:00Z")),
            (hourly.0, instant("2026-11-04T10:00:00Z")),
            (seoul.0, instant("2026-11-05T05:00:00Z")),
        ])
    );

    let count: usize = fired.values().map(Vec::len).sum();
    assert_eq!(turns, count);
    let queued: i64 = store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT count(*) FROM work.fires f JOIN work.routines s USING (routine_id)
                    JOIN memory.turns t ON t.turn_id = f.turn_id
                    WHERE t.conversation_id = s.conversation_id AND t.state = 'queued'",
                    &[],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    assert_eq!(queued, i64::try_from(count).unwrap());
    let (mut events, _) = routine_events(&store, cursor).await;
    events.sort();
    let mut fired_ids: Vec<Uuid> = fired
        .iter()
        .flat_map(|(routine, slots)| slots.iter().map(|_| *routine))
        .collect();
    fired_ids.sort();
    assert_eq!(events, fired_ids);
}

#[test]
fn process_zone_does_not_move_a_fire() {
    let test = "racing_ticks_fire_each_slot_once_across_a_fold_and_catch_up_once";
    for tz in ["UTC", "Asia/Seoul"] {
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test])
            .env("TZ", tz)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "TZ={tz}: {stdout}");
        assert!(
            stdout.contains(&format!("test {test} ... ok")),
            "TZ={tz}: {stdout}"
        );
        assert!(stdout.contains("1 passed"), "TZ={tz}: {stdout}");
    }
}

#[tokio::test]
async fn a_routine_created_off_never_fires_and_a_pause_is_one_change() {
    let database = alpha("tick_pause");
    database.lina_core(&[
        "routine",
        "set",
        "alpha",
        "nightly",
        "--cron",
        "0 * * * *",
        "--zone",
        "UTC",
        "--prompt",
        PROMPT,
        "--state",
        "off",
    ]);
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let state = async || -> String {
        store
            .shared(async |transaction| {
                Ok(transaction
                    .query_one(
                        "SELECT state FROM work.routines WHERE name = 'nightly' AND job IS NULL",
                        &[],
                    )
                    .await?
                    .get(0))
            })
            .await
            .unwrap()
    };
    assert_eq!(state().await, "off");
    let far = instant("2100-01-01T00:00:00Z");
    assert_eq!(tick(&store, far).await.len(), 0);
    assert!(fires(&store).await.is_empty());

    let cursor = store.last_event().await.unwrap();
    let resumed_at = instant("2030-01-01T00:00:00Z");
    let resume = RoutineChange {
        on: Some(true),
        ..RoutineChange::default()
    };
    let nightly = set(&store, "nightly", resume, resumed_at).await;
    let (events, cursor) = routine_events(&store, cursor).await;
    assert_eq!(events, [nightly.0]);
    assert_eq!(state().await, "on");

    // The slots before the resume are not missed: 01:00Z to the next 00:00Z are 24 slots, the last one fires.
    let day_after = resumed_at + TimeDelta::days(1);
    assert_eq!(tick(&store, day_after).await.len(), 1);
    let fired = BTreeMap::from([(nightly.0, vec![(day_after, 23)])]);
    assert_eq!(fires(&store).await, fired);
    let (_, cursor) = routine_events(&store, cursor).await;

    let pause = RoutineChange {
        on: Some(false),
        ..RoutineChange::default()
    };
    set(&store, "nightly", pause, day_after).await;
    assert_eq!(routine_events(&store, cursor).await.0, [nightly.0]);
    assert_eq!(tick(&store, far).await.len(), 0);
    assert_eq!(fires(&store).await, fired);
}

#[tokio::test]
async fn a_refused_set_leaves_no_conversation() {
    let database = alpha("tick_refused");
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let alpha = AgentId::new("alpha");
    let bad = new("0 0 * *", "UTC");
    let refused = routine::set(
        &store,
        &alpha,
        "nightly",
        bad,
        instant("2030-01-01T00:00:00Z"),
    )
    .await
    .unwrap();
    assert!(
        matches!(refused, Err(RoutineError::Cron(..))),
        "{refused:?}"
    );
    // A conversation keeps the system prompt it was made with, so a refused set must not make one.
    let conversations: i64 = store
        .scoped(&alpha, async |transaction| {
            Ok(transaction
                .query_one("SELECT count(*) FROM memory.conversations", &[])
                .await?
                .get(0))
        })
        .await
        .unwrap();
    assert_eq!(conversations, 0);
}

/// A routine of alpha that is due when the core starts, with earlier due slots it missed. A yearly slot, so no new
/// slot comes due while a test runs.
async fn due_routine(database: &Database) -> (Store, RoutineId, Uuid) {
    due_routine_saying(database, PROMPT).await
}

/// [`due_routine`] with this prompt.
async fn due_routine_saying(database: &Database, prompt: &str) -> (Store, RoutineId, Uuid) {
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let set_at = DateTime::<Utc>::from(SystemTime::now()) - TimeDelta::days(3 * 366);
    let change = RoutineChange {
        prompt: Some(prompt),
        ..new("0 0 1 1 *", "UTC")
    };
    let routine = set(&store, "yearly", change, set_at).await;
    let conversation = store
        .shared(async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT conversation_id FROM work.routines WHERE routine_id = $1",
                    &[&routine.0],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    (store, routine, conversation)
}

/// (turn id, state) of each turn of the conversation, in `seq` order.
async fn turns(store: &Store, conversation: Uuid) -> Vec<(Uuid, String)> {
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query(
                    "SELECT turn_id, state FROM memory.turns WHERE conversation_id = $1 ORDER BY seq",
                    &[&conversation],
                )
                .await?
                .iter()
                .map(|row| (row.get(0), row.get(1)))
                .collect())
        })
        .await
        .unwrap()
}

/// (turn id, missed) of each fire.
async fn fire_rows(store: &Store) -> Vec<(Uuid, i32)> {
    store
        .shared(async |transaction| {
            Ok(transaction
                .query("SELECT turn_id, missed FROM work.fires", &[])
                .await?
                .iter()
                .map(|row| (row.get(0), row.get(1)))
                .collect())
        })
        .await
        .unwrap()
}

/// Waits until `done` holds, for at most 30 seconds.
async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done().await {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn a_due_routine_runs_as_one_turn_in_its_conversation() {
    let database = alpha("tick_turn");
    let (store, _, conversation) = due_routine(&database).await;
    let magpie = Magpie::start(vec![Reply::Stream(vec!["Nothing changed.".into()], None)]);
    let _core = Core::start(&database, &magpie);

    until("the fire's turn is complete", async || {
        turns(&store, conversation)
            .await
            .iter()
            .any(|(_, state)| state == "complete")
    })
    .await;

    let fires = fire_rows(&store).await;
    let [(turn, missed)] = fires[..] else {
        panic!("{fires:?} is not one fire");
    };
    assert!(missed >= 1, "missed {missed}");
    assert_eq!(
        turns(&store, conversation).await,
        [(turn, "complete".to_owned())]
    );
    let messages: Vec<(Uuid, String, Option<String>, String)> = store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query(
                    "SELECT turn_id, role, speaker, content FROM memory.messages JOIN memory.turns USING (turn_id)
                    WHERE turns.conversation_id = $1 ORDER BY message_id",
                    &[&conversation],
                )
                .await?
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
                .collect())
        })
        .await
        .unwrap();
    let [
        (user_turn, user, speaker, prompt),
        (reply_turn, assistant, _, reply),
    ] = &messages[..]
    else {
        panic!("{messages:?} is not two messages");
    };
    assert_eq!((*user_turn, *reply_turn), (turn, turn));
    assert_eq!(
        (user.as_str(), speaker.as_deref()),
        ("user", Some("gateway"))
    );
    assert!(prompt.starts_with("[LINA routine] "), "{prompt:?}");
    assert!(prompt.ends_with(PROMPT), "{prompt:?}");
    assert_eq!(
        (assistant.as_str(), reply.as_str()),
        ("assistant", "Nothing changed.")
    );
    assert_eq!(magpie.requests().len(), 1);
}

#[tokio::test]
async fn a_due_routine_runs_on_the_engine_with_serve_engine() {
    let database = alpha("tick_engine");
    let answer = json!({
        "type": "message",
        "id": "e1",
        "message": {"role": "assistant", "timestamp": 1,
            "content": [{"type": "text", "text": "Nothing changed."}]},
    });
    // The stand-in engine writes the frames the prompt names: the answer's line, then settled.
    let frames = json!([
        {"type": "line", "line": answer.to_string()},
        {"type": "settled", "says": 1, "outcome": "completed"},
    ]);
    let (store, _, conversation) = due_routine_saying(&database, &format!("send:{frames}")).await;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("tick-engine");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let engine = dir.join("engine");
    fs::write(
        &engine,
        format!(
            "#!/bin/sh\nexec '{}' '{}' '{}' hello '{}'\n",
            env!("CARGO_BIN_EXE_engine-stand-in"),
            dir.join("env").display(),
            dir.join("pids").display(),
            dir.join("record").display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&engine, fs::Permissions::from_mode(0o755)).unwrap();
    let magpie = Magpie::start(Vec::new());
    let _core = Core::start_with_args(&database, &magpie, &["--engine", engine.to_str().unwrap()]);

    until("the fire's turn is complete", async || {
        turns(&store, conversation)
            .await
            .iter()
            .any(|(_, state)| state == "complete")
    })
    .await;

    let [(turn, _)] = fire_rows(&store).await[..] else {
        panic!("not one fire");
    };
    let said: Vec<String> = store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query(
                    "SELECT content FROM memory.messages WHERE turn_id = $1 AND role = 'assistant'",
                    &[&turn],
                )
                .await?
                .iter()
                .map(|row| row.get(0))
                .collect())
        })
        .await
        .unwrap();
    assert_eq!(said, ["Nothing changed."]);
    assert!(magpie.requests().is_empty(), "the core's own loop ran it");
    let sent = fs::read_to_string(dir.join("record.sent")).unwrap();
    assert!(
        sent.lines().any(|line| line.contains(r#""type":"say""#)),
        "{sent}"
    );
}

#[tokio::test]
async fn a_fire_cut_off_by_a_restart_is_not_fired_again() {
    let database = alpha("tick_restart");
    let (store, _, conversation) = due_routine(&database).await;
    let magpie = Magpie::start(vec![
        Reply::Hold(vec!["Half of ".into()]),
        Reply::Stream(vec!["Here.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    until("magpie has the fire's request", async || {
        !magpie.requests().is_empty()
    })
    .await;
    // Drop kills the core with SIGKILL.
    drop(core);

    let core = Core::start(&database, &magpie);
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": "Hello."}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body = response.text().await.unwrap();
    assert!(body.contains("event: run.completed"), "{body}");

    assert_eq!(fire_rows(&store).await.len(), 1);
    let states: Vec<String> = turns(&store, conversation)
        .await
        .into_iter()
        .map(|(_, state)| state)
        .collect();
    assert_eq!(states, ["interrupted", "complete"]);
    let state: String = store
        .shared(async |transaction| {
            Ok(transaction
                .query_one("SELECT state FROM work.routines WHERE job IS NULL", &[])
                .await?
                .get(0))
        })
        .await
        .unwrap();
    assert_eq!(state, "on");
}

#[tokio::test]
async fn a_fire_that_completed_is_not_replayed_by_the_next_core() {
    let database = alpha("tick_completed");
    let (store, _, conversation) = due_routine(&database).await;
    let magpie = Magpie::start(vec![Reply::Stream(vec!["Nothing changed.".into()], None)]);
    let core = Core::start(&database, &magpie);
    until("the fire's turn is complete", async || {
        turns(&store, conversation)
            .await
            .iter()
            .any(|(_, state)| state == "complete")
    })
    .await;
    // Drop kills the core with SIGKILL.
    drop(core);

    let _core = Core::start(&database, &magpie);
    // The new core ticks as it starts; give it the time to fire again if it were going to.
    tokio::time::sleep(Duration::from_secs(2)).await;

    let replies: i64 = store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT count(*) FROM memory.messages JOIN memory.turns USING (turn_id)
                    WHERE turns.conversation_id = $1 AND role = 'assistant' AND content = 'Nothing changed.'",
                    &[&conversation],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    assert_eq!(replies, 1);
    assert_eq!(fire_rows(&store).await.len(), 1);
    assert_eq!(turns(&store, conversation).await.len(), 1);
    assert_eq!(magpie.requests().len(), 1);
}

#[tokio::test]
async fn a_routine_set_in_a_conversation_fires_there_at_its_due_time() {
    let database = alpha("tick_from_talk");
    let set =
        json!({"name": "morning", "cron": "0 8 * * *", "zone": "Asia/Seoul", "prompt": PROMPT});
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![("call_set".into(), "routine_set".into(), set)]),
        Reply::Stream(vec!["Every morning at 8.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let body = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": "Write down what changed, every morning at 8."}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body.contains("event: tool.completed"), "{body}");
    assert!(body.contains("event: run.completed"), "{body}");
    drop(core);

    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let (talk, routine, next_due): (Uuid, Uuid, SystemTime) = store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            let row = transaction
                .query_one(
                    "SELECT t.conversation_id, s.routine_id, s.next_due FROM memory.turns t, work.routines s
                    WHERE s.name = 'morning' AND s.cron = '0 8 * * *' AND s.zone = 'Asia/Seoul'
                        AND s.prompt = $1 AND s.state = 'on'",
                    &[&PROMPT],
                )
                .await?;
            Ok((row.get(0), row.get(1), row.get(2)))
        })
        .await
        .unwrap();
    let next_due = DateTime::<Utc>::from(next_due);

    assert!(
        tick(&store, next_due - TimeDelta::minutes(1))
            .await
            .is_empty()
    );
    let fired = tick(&store, next_due).await;
    let [turn] = &fired[..] else {
        panic!("{} turns fired", fired.len());
    };
    assert_eq!(turn.conversation, talk);
    assert_eq!(
        fires(&store).await,
        BTreeMap::from([(routine, vec![(next_due, 0)])])
    );
    assert_eq!(
        turns(&store, talk).await.last().unwrap(),
        &(turn.id, "queued".to_owned())
    );
}
