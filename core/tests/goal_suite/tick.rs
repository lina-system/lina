use std::collections::BTreeMap;
use std::fs;
use std::process::Command;
use std::time::{Duration, SystemTime};

use crate::common::*;
use chrono::{DateTime, TimeDelta, Utc};
use lina_core::permissions::floor::SPEND_BUDGET;
use lina_core::scheduler::cron::{self, RoutineError};
use lina_core::scheduler::tick::tick;
use lina_core::scheduler::{RoutineChange, RoutineId};

const PROMPT: &str = "Write down what changed.";

fn instant(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text).unwrap().to_utc()
}
async fn set(s: &Store, name: &str, change: RoutineChange<'_>, now: DateTime<Utc>) -> RoutineId {
    cron::set(s, &alpha(), name, change, now)
        .await
        .unwrap()
        .unwrap()
}
fn new(cron: &'static str, zone: &'static str) -> RoutineChange<'static> {
    RoutineChange {
        cron: Some(cron),
        zone: Some(zone),
        prompt: Some(PROMPT),
        check_script: None,
        condition: None,
        on: None,
        ..Default::default()
    }
}
async fn fires(s: &Store) -> BTreeMap<Uuid, Vec<(DateTime<Utc>, i32)>> {
    let mut out: BTreeMap<Uuid, Vec<_>> = BTreeMap::new();
    let sql = "SELECT routine_id, slot, missed FROM public.fires ORDER BY slot";
    for r in query(s, sql, &[]).await {
        out.entry(r.get(0))
            .or_default()
            .push((r.get::<_, SystemTime>(1).into(), r.get(2)));
    }
    out
}
async fn routine_events(s: &Store, cursor: i64) -> (Vec<Uuid>, i64) {
    let events = s.events_after(cursor).await.unwrap();
    let next = events.last().map_or(cursor, |e| e.seq);
    let ids = events
        .iter()
        .map(|e| {
            assert_eq!((e.source.as_str(), e.kind.as_str()), ("goals", "routine"));
            e.id.parse().unwrap()
        })
        .collect();
    (ids, next)
}
async fn race(s: &Store, now: DateTime<Utc>) -> usize {
    let (a, b) = tokio::join!(tick(s, now), tick(s, now));
    a.turns.len() + b.turns.len()
}
async fn due_routine(name: &str, prompt: &str) -> (Database, Store, Uuid) {
    let (db, s) = store(name).await;
    let set_at = DateTime::<Utc>::from(SystemTime::now()) - TimeDelta::days(3 * 366);
    let ch = RoutineChange {
        prompt: Some(prompt),
        ..new("0 0 1 1 *", "UTC")
    };
    let r = set(&s, "yearly", ch, set_at).await;
    let csql = "SELECT conversation_id FROM public.routines WHERE routine_id = $1";
    let c = q1(&s, csql, &[&r.0]).await;
    (db, s, c)
}
async fn turns(s: &Store, conv: Uuid) -> Vec<(Uuid, String)> {
    let sql = "SELECT turn_id, state FROM talk.turns WHERE conversation_id = $1 ORDER BY seq";
    srows2(s, "alpha", sql, &[&conv]).await
}
async fn fire_rows(s: &Store) -> Vec<(Uuid, i32)> {
    rows2(s, "SELECT turn_id, missed FROM public.fires", &[]).await
}
async fn wait_fire_complete(s: &Store, conv: Uuid) {
    let done = async || turns(s, conv).await.iter().any(|(_, st)| st == "complete");
    until("the fire's turn is complete", done).await;
}

#[tokio::test]
async fn racing_ticks_fire_each_slot_once_across_a_fold_and_catch_up_once() {
    let db = crate::support::database(&format!("tick_fold_{}", std::process::id()));
    db.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let s = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let set_at = instant("2026-11-01T03:00:00Z");
    let night = set(&s, "night", new("30 1 * * *", "America/New_York"), set_at).await;
    let hourly = set(&s, "hourly", new("0 * * * *", "America/New_York"), set_at).await;
    let seoul = set(&s, "seoul", new("0 14 * * *", "Asia/Seoul"), set_at).await;
    let cursor = s.last_event().await.unwrap();

    let mut turns_count = 0;
    let mut now = set_at;
    while now <= instant("2026-11-01T09:00:00Z") {
        turns_count += race(&s, now).await;
        now += TimeDelta::minutes(30);
    }
    let slots = |xs: &[(&str, i32)]| xs.iter().map(|(t, m)| (instant(t), *m)).collect::<Vec<_>>();
    let hs = slots(&[
        ("2026-11-01T04:00:00Z", 0),
        ("2026-11-01T05:00:00Z", 0),
        ("2026-11-01T06:00:00Z", 0),
        ("2026-11-01T07:00:00Z", 0),
        ("2026-11-01T08:00:00Z", 0),
        ("2026-11-01T09:00:00Z", 0),
    ]);
    let mut expected = BTreeMap::from([
        (night.0, slots(&[("2026-11-01T05:30:00Z", 0)])),
        (hourly.0, hs),
        (seoul.0, slots(&[("2026-11-01T05:00:00Z", 0)])),
    ]);
    assert_eq!(fires(&s).await, expected);

    turns_count += race(&s, instant("2026-11-04T09:10:00Z")).await;
    for (r, slot, missed) in [
        (night, "2026-11-04T06:30:00Z", 2),
        (hourly, "2026-11-04T09:00:00Z", 71),
        (seoul, "2026-11-04T05:00:00Z", 2),
    ] {
        expected
            .get_mut(&r.0)
            .unwrap()
            .push((instant(slot), missed));
    }
    let fired = fires(&s).await;
    assert_eq!(fired, expected);
    assert_eq!(race(&s, instant("2026-11-04T09:10:00Z")).await, 0);

    let nd_sql = "SELECT routine_id, next_due FROM public.routines WHERE job IS NULL";
    let nd_rows = rows2::<Uuid, SystemTime>(&s, nd_sql, &[]).await;
    let next_due: BTreeMap<Uuid, DateTime<Utc>> =
        nd_rows.into_iter().map(|(id, t)| (id, t.into())).collect();
    let exp_due = BTreeMap::from([
        (night.0, instant("2026-11-05T06:30:00Z")),
        (hourly.0, instant("2026-11-04T10:00:00Z")),
        (seoul.0, instant("2026-11-05T05:00:00Z")),
    ]);
    assert_eq!(next_due, exp_due);

    let count: usize = fired.values().map(Vec::len).sum();
    assert_eq!(turns_count, count);
    let sql = "SELECT count(*) FROM public.fires f JOIN public.routines s USING (routine_id) JOIN talk.turns t ON t.turn_id = f.turn_id WHERE t.conversation_id = s.conversation_id AND t.state = 'queued'";
    assert_eq!(
        sq1::<i64>(&s, "alpha", sql, &[]).await,
        i64::try_from(count).unwrap()
    );
    let (mut events, _) = routine_events(&s, cursor).await;
    events.sort();
    let mut fired_ids: Vec<Uuid> = fired
        .iter()
        .flat_map(|(r, sl)| sl.iter().map(|_| *r))
        .collect();
    fired_ids.sort();
    assert_eq!(events, fired_ids);
}

#[test]
fn process_zone_does_not_move_a_fire() {
    let test = "tick::racing_ticks_fire_each_slot_once_across_a_fold_and_catch_up_once";
    for tz in ["UTC", "Asia/Seoul"] {
        let exe = std::env::current_exe().unwrap();
        let out = Command::new(exe)
            .args(["--exact", test])
            .env("TZ", tz)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let ok = out.status.success()
            && stdout.contains(&format!("test {test} ... ok"))
            && stdout.contains("1 passed");
        assert!(ok, "TZ={tz}: {stdout}");
    }
}

#[tokio::test]
async fn a_routine_created_off_never_fires_and_a_pause_is_one_change() {
    let (db, s) = store("tick_pause").await;
    let args = [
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
    ];
    db.lina_core(&args);
    let st_sql = "SELECT state FROM public.routines WHERE name = 'nightly' AND job IS NULL";
    let state = async || q1::<String>(&s, st_sql, &[]).await;
    assert_eq!(state().await, "off");
    let far = instant("2100-01-01T00:00:00Z");
    assert_eq!(tick(&s, far).await.turns.len(), 0);
    assert!(fires(&s).await.is_empty());

    let cursor = s.last_event().await.unwrap();
    let resumed_at = instant("2030-01-01T00:00:00Z");
    let on = RoutineChange {
        on: Some(true),
        ..Default::default()
    };
    let nightly = set(&s, "nightly", on, resumed_at).await;
    let (events, cursor) = routine_events(&s, cursor).await;
    assert_eq!((events, state().await), (vec![nightly.0], "on".into()));

    let day_after = resumed_at + TimeDelta::days(1);
    assert_eq!(tick(&s, day_after).await.turns.len(), 1);
    let fired = BTreeMap::from([(nightly.0, vec![(day_after, 23)])]);
    assert_eq!(fires(&s).await, fired);
    let (_, cursor) = routine_events(&s, cursor).await;

    let off = RoutineChange {
        on: Some(false),
        ..Default::default()
    };
    set(&s, "nightly", off, day_after).await;
    assert_eq!(routine_events(&s, cursor).await.0, [nightly.0]);
    assert_eq!(tick(&s, far).await.turns.len(), 0);
    assert_eq!(fires(&s).await, fired);
}

#[tokio::test]
async fn a_refused_set_leaves_no_conversation() {
    let (_db, s) = store("tick_refused").await;
    let at = instant("2030-01-01T00:00:00Z");
    let refused = cron::set(&s, &alpha(), "nightly", new("0 0 * *", "UTC"), at)
        .await
        .unwrap();
    assert!(
        matches!(refused, Err(RoutineError::Cron(..))),
        "{refused:?}"
    );
    assert_eq!(
        sq1::<i64>(&s, "alpha", "SELECT count(*) FROM talk.conversations", &[]).await,
        0
    );
}

/// A routine as one saved under croner 5.0, which ignored the `5` in `15W5`.
async fn saved_with_text_after_w(name: &str) -> (Database, Store, RoutineId) {
    let (db, s) = store(name).await;
    let at = instant("2030-01-01T00:00:00Z");
    let id = set(&s, "midmonth", new("0 0 15W * *", "UTC"), at).await;
    let old = "UPDATE public.routines SET cron = '0 0 15W5 * *' WHERE routine_id = $1";
    assert_eq!(exec(&s, old, &[&id.0]).await, 1);
    (db, s, id)
}

#[tokio::test]
async fn a_routine_saved_with_text_after_w_still_runs() {
    let (_db, s, id) = saved_with_text_after_w("tick_saved_w").await;
    let due = instant("2030-01-15T00:00:00Z");
    assert_eq!(tick(&s, due).await.turns.len(), 1);
    assert_eq!(fires(&s).await, BTreeMap::from([(id.0, vec![(due, 0)])]));
    // The next one is due on 15 February.
    assert_eq!(tick(&s, due + TimeDelta::days(30)).await.turns.len(), 0);
    assert_eq!(tick(&s, due + TimeDelta::days(31)).await.turns.len(), 1);
}

#[tokio::test]
async fn a_paused_routine_saved_with_text_after_w_resumes() {
    use lina_core::scheduler::{Move, routine_move};
    let (_db, s, id) = saved_with_text_after_w("tick_resume_w").await;
    let now = instant("2030-01-02T00:00:00Z");
    for change in [Move::Pause, Move::Resume] {
        assert!(
            shared(&s, async |tx| routine_move(tx, &alpha(), id, change, now)
                .await)
            .await
        );
    }
    let due = instant("2030-01-15T00:00:00Z");
    assert_eq!(tick(&s, due).await.turns.len(), 1);
}

#[tokio::test]
async fn a_new_schedule_with_text_after_w_is_refused_with_the_reason() {
    let (_db, s) = store("tick_new_w").await;
    let at = instant("2030-01-01T00:00:00Z");
    let refused = cron::set(&s, &alpha(), "midmonth", new("0 0 15W5 * *", "UTC"), at)
        .await
        .unwrap()
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("0 0 15W5 * *") && refused.contains("W has to be the last character"),
        "{refused}"
    );
}

#[tokio::test]
async fn a_due_routine_runs_as_one_turn_in_its_conversation() {
    let (db, s, conv) = due_routine("tick_turn", PROMPT).await;
    let m = Magpie::start(vec![text("Nothing changed.")]);
    let core = Core::start(&db, &m);
    wait_fire_complete(&s, conv).await;

    let fires = fire_rows(&s).await;
    let [(turn, missed)] = fires[..] else {
        panic!("{fires:?} is not one fire")
    };
    assert!(missed >= 1, "missed {missed}");
    assert_eq!(turns(&s, conv).await, [(turn, "complete".into())]);
    let msql = "SELECT turn_id, role, speaker, content FROM talk.messages JOIN talk.turns USING (turn_id) WHERE turns.conversation_id = $1 ORDER BY message_id";
    let msgs: Vec<(Uuid, String, Option<String>, String)> = squery(&s, "alpha", msql, &[&conv])
        .await
        .into_iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect();
    let [(ut, user, spk, prompt), (rt, asst, _, reply)] = &msgs[..] else {
        panic!("{msgs:?} is not two messages")
    };
    assert_eq!((*ut, *rt), (turn, turn));
    assert_eq!((user.as_str(), spk.as_deref()), ("user", Some("gateway")));
    assert!(
        prompt.starts_with("[LINA routine] ") && prompt.ends_with(PROMPT),
        "{prompt:?}"
    );
    assert_eq!(
        (asst.as_str(), reply.as_str()),
        ("assistant", "Nothing changed.")
    );
    assert_eq!(m.requests().len(), 1);
    assert!(agent_last_message_at(&core).await.is_number());
    assert!(
        history(&core, "/agents/alpha/talk")
            .await
            .iter()
            .any(|m| content(m) == "Nothing changed.")
    );
}

#[tokio::test]
async fn a_due_routine_runs_on_the_engine_with_serve_engine() {
    let answer = json!({"type": "message", "id": "e1", "message": {"role": "assistant", "timestamp": 1, "content": [{"type": "text", "text": "Nothing changed."}]}});
    let frames = json!([{"type": "line", "line": answer.to_string()}, {"type": "settled", "says": 1, "outcome": "completed"}]);
    let (db, s, conv) = due_routine("tick_engine", &format!("send:{frames}")).await;
    let dir = temp_dir("tick-engine");
    let engine = stand_in_engine(&dir);
    let m = Magpie::start(Vec::new());
    let _core = Core::start_with_args(&db, &m, &["--engine", engine.to_str().unwrap()]);
    wait_fire_complete(&s, conv).await;

    let [(turn, _)] = fire_rows(&s).await[..] else {
        panic!("not one fire")
    };
    let sql = "SELECT content FROM talk.messages WHERE turn_id = $1 AND role = 'assistant'";
    assert_eq!(
        scol1::<String>(&s, "alpha", sql, &[&turn]).await,
        ["Nothing changed."]
    );
    assert!(m.requests().is_empty(), "the core's own loop ran it");
    let sent = fs::read_to_string(dir.join("record.sent")).unwrap();
    assert!(
        sent.lines().any(|l| l.contains(r#""type":"say""#)),
        "{sent}"
    );
}

#[tokio::test]
async fn a_fire_cut_off_by_a_restart_is_not_fired_again() {
    let (db, s, conv) = due_routine("tick_restart", PROMPT).await;
    let m = Magpie::start(vec![Reply::Hold(vec!["Half of ".into()]), text("Here.")]);
    let core = Core::start(&db, &m);
    until("magpie has the fire's request", async || {
        !m.requests().is_empty()
    })
    .await;
    drop(core);

    let core = Core::start(&db, &m);
    talk(&core, "Hello.").await;
    assert_eq!(fire_rows(&s).await.len(), 1);
    let states: Vec<_> = turns(&s, conv)
        .await
        .into_iter()
        .map(|(_, st)| st)
        .collect();
    assert_eq!(states, ["interrupted", "complete"]);
    let sql = "SELECT state FROM public.routines WHERE job IS NULL";
    assert_eq!(q1::<String>(&s, sql, &[]).await, "on");
}

#[tokio::test]
async fn a_fire_that_completed_is_not_replayed_by_the_next_core() {
    let (db, s, conv) = due_routine("tick_completed", PROMPT).await;
    let m = Magpie::start(vec![text("Nothing changed.")]);
    let core = Core::start(&db, &m);
    wait_fire_complete(&s, conv).await;
    drop(core);

    let _core = Core::start(&db, &m);
    tokio::time::sleep(Duration::from_secs(2)).await;
    let sql = "SELECT count(*) FROM talk.messages JOIN talk.turns USING (turn_id) WHERE turns.conversation_id = $1 AND role = 'assistant' AND content = 'Nothing changed.'";
    assert_eq!(sq1::<i64>(&s, "alpha", sql, &[&conv]).await, 1);
    assert_eq!(fire_rows(&s).await.len(), 1);
    assert_eq!(turns(&s, conv).await.len(), 1);
    assert_eq!(m.requests().len(), 1);
}

#[tokio::test]
async fn a_monitor_lists_only_its_condition_and_checks_it_in_the_scheduled_turn() {
    let (db, s) = store("tick_monitor").await;
    let condition = "Stock below 10";
    let args = json!({"name":"stock", "cron":"0 8 * * *", "zone":"UTC",
        "condition":condition, "prompt":PROMPT});
    let model = Magpie::start(vec![
        call_id("watch", "routine_set", args),
        text("Checking every morning."),
    ]);
    let core = Core::start(&db, &model);
    talk(&core, "Set up the 8 AM stock monitor for below 10.").await;
    let listed = get_json(&core, "/agents/alpha/automations").await;
    let monitor = &listed["automations"][0];
    assert_eq!(monitor["kind"], "monitor");
    assert_eq!(monitor["when"], condition);
    assert!(!listed.to_string().contains(PROMPT));
    drop(core);
    let due = DateTime::from_timestamp(monitor["next_run"].as_i64().unwrap(), 0).unwrap();
    let fired = tick(&s, due).await.turns;
    assert_eq!(fired.len(), 1);
    let check = &fired[0].content;
    assert!(check.contains(condition) && check.contains("routine_no_update"));
    assert!(check.ends_with(PROMPT));
}

#[tokio::test]
async fn a_routine_set_in_a_conversation_fires_there_at_its_due_time() {
    let (db, s) = store("tick_from_talk").await;
    let set_args =
        json!({"name": "morning", "cron": "0 8 * * *", "zone": "Asia/Seoul", "prompt": PROMPT});
    let r = [
        call_id("call_set", "routine_set", set_args),
        text("Every morning at 8."),
    ];
    let m = Magpie::start(r.into());
    let core = Core::start(&db, &m);
    let frames = talk(&core, "Set up the 8 AM summary routine.").await;
    assert!(
        frames.iter().any(|(e, _)| e == "tool.completed"),
        "{frames:?}"
    );
    drop(core);

    let sql = "SELECT t.conversation_id, s.routine_id, s.next_due FROM talk.turns t, public.routines s WHERE s.name = 'morning' AND s.cron = '0 8 * * *' AND s.zone = 'Asia/Seoul' AND s.prompt = $1 AND s.state = 'on'";
    let r = &squery(&s, "alpha", sql, &[&PROMPT]).await[0];
    let (talk_conv, routine, next_due) = (
        r.get::<_, Uuid>(0),
        r.get::<_, Uuid>(1),
        DateTime::<Utc>::from(r.get::<_, SystemTime>(2)),
    );
    assert!(
        tick(&s, next_due - TimeDelta::minutes(1))
            .await
            .turns
            .is_empty()
    );
    let fired = tick(&s, next_due).await.turns;
    let [turn] = &fired[..] else {
        panic!("{} turns fired", fired.len())
    };
    assert_eq!(turn.conversation, talk_conv);
    assert_eq!(
        fires(&s).await,
        BTreeMap::from([(routine, vec![(next_due, 0)])])
    );
    assert_eq!(
        turns(&s, talk_conv).await.last().unwrap(),
        &(turn.id, "queued".into())
    );
}

#[tokio::test]
async fn routine_limits_check_the_whole_schedule_and_the_last_free_place() {
    let (_db, s) = store_agents("tick_limits", &["alpha", "beta"]).await;
    let now = instant("2030-01-01T00:00:00Z");
    let agent = alpha();
    let create = async |name: &str, cron: &'static str| {
        cron::set(&s, &agent, name, new(cron, "UTC"), now)
            .await
            .unwrap()
    };
    for cron in ["* * * * *", "0,30,31 * * * *", "1,59 * * * *"] {
        let error = create("too often", cron).await.unwrap_err();
        assert!(error.to_string().contains("15 minutes"));
    }
    for n in 1..20 {
        create(&format!("check {n}"), "*/15 * * * *").await.unwrap();
    }
    let (a, b) = tokio::join!(create("left", "0 * * * *"), create("right", "0 * * * *"));
    assert_ne!(a.is_ok(), b.is_ok());
    assert!(a.err().or(b.err()).unwrap().to_string().contains("20"));
    let pause = RoutineChange {
        on: Some(false),
        ..Default::default()
    };
    let id = set(&s, "check 1", pause, now).await;
    assert!(create("extra", "0 * * * *").await.is_err());
    let beta = AgentId::new("beta");
    cron::set(&s, &beta, "extra", new("0 * * * *", "UTC"), now)
        .await
        .unwrap()
        .unwrap();
    use lina_core::scheduler::{Move, routine_move};
    assert!(
        shared(&s, async |tx| routine_move(
            tx,
            &agent,
            id,
            Move::Remove,
            now
        )
        .await)
        .await
    );
    create("extra", "0 * * * *").await.unwrap();
}

#[tokio::test]
async fn routine_limits_count_actual_starts_after_downtime() {
    let (_db, s) = store("tick_spacing").await;
    let now = instant("2030-01-01T00:00:00Z");
    let id = set(&s, "check", new("*/15 * * * *", "UTC"), now).await;
    let late = now + TimeDelta::minutes(29);
    assert_eq!(race(&s, late).await, 1);
    assert_eq!(race(&s, now + TimeDelta::minutes(30)).await, 0);
    assert_eq!(race(&s, now + TimeDelta::minutes(45)).await, 1);
    assert_eq!(fires(&s).await[&id.0].len(), 2);
}

#[tokio::test]
async fn routine_limits_keep_one_decision_that_stops_the_original_routine() {
    use lina_core::permissions::decision;
    let (_db, s) = store("tick_decision").await;
    let now = instant("2030-01-01T00:00:00Z");
    let id = set(&s, "check", new("0 * * * *", "UTC"), now).await;
    assert_eq!(set(&s, "check", new("0 9 * * *", "UTC"), now).await, id);
    let rows = query(
        &s,
        "SELECT decision_id, evidence FROM permissions.decisions WHERE kind = 'routine'",
        &[],
    )
    .await;
    assert_eq!(rows.len(), 1);
    let evidence: Value = rows[0].get(1);
    assert_eq!(evidence["cron"], "0 * * * *");
    assert_eq!(evidence["zone"], "UTC");
    assert_eq!(evidence["prompt"], PROMPT);
    let decision = rows[0].get(0);
    let kept = std::env::temp_dir();
    decision::undo(&s, &kept, decision).await.unwrap().unwrap();
    assert!(decision::undo(&s, &kept, decision).await.unwrap().is_err());
    assert!(tick(&s, now + TimeDelta::days(1)).await.turns.is_empty());
    assert_eq!(
        q1::<String>(
            &s,
            "SELECT state FROM public.routines WHERE routine_id = $1",
            &[&id.0]
        )
        .await,
        "off"
    );
}

#[tokio::test]
async fn a_routine_asks_before_an_outward_act_but_not_when_scheduled() {
    let frames = json!([{"type":"ask", "id":"gate", "call":"gate", "tool":"bash", "tier":"exec", "arguments":{"command":"git push --force origin main"}}]);
    let (db, s, _) = due_routine("tick_floor", &format!("await:{frames}")).await;
    let count = async || {
        q1::<i64>(
            &s,
            "SELECT count(*) FROM goals.todos WHERE state = 'open'",
            &[],
        )
        .await
    };
    assert_eq!(count().await, 0);
    let dir = temp_dir("tick-floor");
    let engine = stand_in_engine(&dir);
    let m = Magpie::start(Vec::new());
    let _core = Core::start_with_args(&db, &m, &["--engine", engine.to_str().unwrap()]);
    until("the routine asks at the act", async || count().await == 1).await;
    until("the engine receives the refusal", async || {
        fs::read_to_string(dir.join("record.sent"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .any(|f| f["id"] == "gate" && f["verdict"] == "block")
    })
    .await;
}

#[tokio::test]
async fn a_saved_minute_schedule_keeps_its_id_and_can_still_pause_and_resume() {
    let (_db, s) = store("tick_saved").await;
    let now = instant("2030-01-01T00:00:00Z");
    let id = set(&s, "saved", new("0 * * * *", "UTC"), now).await;
    exec(
        &s,
        "UPDATE public.routines SET cron = '* * * * *' WHERE routine_id = $1",
        &[&id.0],
    )
    .await;
    for on in [false, true] {
        let change = RoutineChange {
            on: Some(on),
            ..Default::default()
        };
        assert_eq!(set(&s, "saved", change, now).await, id);
    }
    let minute = TimeDelta::minutes(1);
    assert_eq!(race(&s, now + minute).await, 1);
    assert_eq!(race(&s, now + minute * 15).await, 0);
    assert_eq!(race(&s, now + minute * 16).await, 1);
    assert_eq!(
        q1::<String>(
            &s,
            "SELECT cron FROM public.routines WHERE routine_id = $1",
            &[&id.0]
        )
        .await,
        "* * * * *"
    );
    assert_eq!(fires(&s).await[&id.0].len(), 2);
}

const REASON: &str = "The feed could not be reached.";

struct Fired {
    core: Core,
    model: Magpie,
    s: Store,
    _db: Database,
    turn: Uuid,
}

async fn agent_last_message_at(core: &Core) -> Value {
    let agents = get_json(core, "/agents").await;
    let alpha = agents["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "alpha");
    alpha.unwrap()["last_message_at"].clone()
}

async fn fire_from_talk(name: &str, fire: Vec<Reply>) -> Fired {
    let (db, s, conv) = due_routine(name, PROMPT).await;
    shared(&s, async |tx| {
        lina_core::push::push_subscribe(
            tx,
            "https://example.invalid/test",
            &[0; 65],
            &[0; 16],
            None,
            None,
        )
        .await
    })
    .await;
    let model = Magpie::start(fire);
    let core = Core::start(&db, &model);
    wait_fire_complete(&s, conv).await;
    let [(turn, _)] = fire_rows(&s).await[..] else {
        panic!("not one fire")
    };
    Fired {
        _db: db,
        s,
        core,
        turn,
        model,
    }
}

async fn listed_fire(f: &Fired) -> Value {
    let listed = get_json(&f.core, "/agents/alpha/automations").await;
    let [routine] = &listed["automations"].as_array().unwrap()[..] else {
        panic!("{listed} is not one routine")
    };
    let [fire] = &routine["fires"].as_array().unwrap()[..] else {
        panic!("{routine} is not one fire")
    };
    assert_eq!(fire["turn"], f.turn.to_string());
    for key in ["slot", "missed", "at", "outcome"] {
        assert!(fire.get(key).is_some(), "{key} missing from {fire}");
    }
    fire.clone()
}

#[tokio::test]
async fn a_scheduled_routine_that_says_no_update_is_quiet_whatever_the_model_adds() {
    let fire = vec![
        call_id("find", "tool_search", json!({"query": "routine_no_update"})),
        call("routine_no_update", json!({})),
        text("Nothing changed, so I will say nothing."),
    ];
    let f = fire_from_talk("tick_quiet", fire).await;
    assert_eq!(agent_last_message_at(&f.core).await, Value::Null);
    let requests = f.model.requests();
    let catalog = tool(&requests[0], "tool_search");
    for name in ["routine_no_update", "routine_report_failure"] {
        assert!(catalog["description"].as_str().unwrap().contains(name));
    }
    assert_eq!(
        tool_result(&requests[1], "find")["name"],
        "routine_no_update"
    );
    assert_eq!(requests[0].body["tools"], requests[2].body["tools"]);
    assert!(history(&f.core, "/agents/alpha/talk").await.is_empty());
    let sql = "SELECT outcome FROM public.fires WHERE turn_id = $1";
    assert_eq!(q1::<String>(&f.s, sql, &[&f.turn]).await, "quiet");
    assert_eq!(listed_fire(&f).await["outcome"], "quiet");
    let notices = get_json(&f.core, "/notices").await;
    assert_eq!(notices["notices"], json!([]));
    let unread = "SELECT count(*) FROM talk.notices WHERE read_at IS NULL";
    assert_eq!(sq1::<i64>(&f.s, "alpha", unread, &[]).await, 0);
    assert_eq!(
        q1::<i64>(
            &f.s,
            "SELECT count(*) FROM goals.items WHERE on_person",
            &[]
        )
        .await,
        0
    );
    assert_eq!(
        q1::<i64>(&f.s, "SELECT count(*) FROM public.pushes", &[]).await,
        0
    );
    assert_eq!(
        q1::<i64>(&f.s, "SELECT count(*) FROM public.outgoing", &[]).await,
        0
    );
    let owed = shared(&f.s, async |tx| lina_core::push::push_owed(tx).await).await;
    assert!(owed.is_empty(), "{} pushes are owed", owed.len());
}

#[tokio::test]
async fn a_scheduled_routine_that_reports_a_failure_stores_the_reason_and_lists_it() {
    let fire = vec![
        call("routine_report_failure", json!({"reason": REASON})),
        text("I could not finish."),
    ];
    let f = fire_from_talk("tick_failed", fire).await;
    let sql = "SELECT outcome, reason FROM public.fires WHERE turn_id = $1";
    let stored = row2::<String, Option<String>>(&f.s, sql, &[&f.turn]).await;
    assert_eq!(stored, ("failed".into(), Some(REASON.into())));

    assert!(agent_last_message_at(&f.core).await.is_number());
    assert!(
        history(&f.core, "/agents/alpha/talk")
            .await
            .iter()
            .any(|m| content(m) == "I could not finish.")
    );
    let fire = listed_fire(&f).await;
    assert_eq!(
        (&fire["outcome"], &fire["reason"]),
        (&json!("failed"), &json!(REASON))
    );
}

#[tokio::test]
async fn a_routine_cannot_name_another_turn_or_replace_a_result() {
    let fire = vec![
        call_id(
            "foreign",
            "routine_no_update",
            json!({"turn": Uuid::new_v4()}),
        ),
        call_id("empty", "routine_report_failure", json!({"reason": "   "})),
        call_id(
            "report",
            "routine_report_failure",
            json!({"reason": REASON}),
        ),
        call_id("replace", "routine_no_update", json!({})),
        text("Check failed."),
    ];
    let f = fire_from_talk("tick_conflict", fire).await;
    let listed = listed_fire(&f).await;
    assert_eq!(listed["outcome"], "failed");
    assert_eq!(listed["reason"], REASON);
    let requests = f.model.requests();
    let last = requests.last().unwrap();
    for id in ["foreign", "empty", "replace"] {
        assert!(tool_result(last, id)["error"].is_string());
    }
    assert_eq!(tool_result(last, "report")["recorded"], true);
}

#[tokio::test]
async fn a_routine_reason_stays_masked_in_storage_and_model_requests() {
    const MARKER: &str = "synthetic-only-42";
    let (db, s, conv) = due_routine("tick_private", PROMPT).await;
    let (release, gate) = std::sync::mpsc::channel();
    let model = Magpie::start(vec![
        call_id(
            "report",
            "routine_report_failure",
            json!({"reason": "Read failed. Amount 5900. Password: synthetic-only-42"}),
        ),
        Reply::Gated(vec!["Check failed.".into()], gate),
    ]);
    let core = Core::start(&db, &model);
    until("the model received the tool result", async || {
        model.requests().len() == 2
    })
    .await;
    let requests = model.requests();
    let current = &requests[1];
    let result = tool_result(current, "report");
    assert_eq!(result["recorded"], true);
    let lines: Vec<String> = scol1(
        &s,
        "alpha",
        "SELECT line FROM talk.session_lines WHERE conversation_id = $1 ORDER BY seq",
        &[&conv],
    )
    .await;
    let calls: Vec<String> = scol1(&s, "alpha", "SELECT tool_calls::text FROM talk.messages WHERE role = 'assistant' AND tool_calls IS NOT NULL", &[]).await;
    let tool_rows: Vec<String> = scol1(
        &s,
        "alpha",
        "SELECT content FROM talk.messages WHERE role = 'tool'",
        &[],
    )
    .await;
    let stored = q1::<String>(&s, "SELECT reason FROM public.fires", &[]).await;
    release.send(()).unwrap();
    wait_fire_complete(&s, conv).await;
    let listed = get_json(&core, "/agents/alpha/automations").await;
    assert_eq!(listed["automations"][0]["fires"][0]["reason"], stored);
    assert!(stored.contains("Amount 5900"));
    assert!(lines.iter().any(|s| s.contains("routine_report_failure")));
    assert_eq!(calls.len(), 1);
    assert_eq!(tool_rows.len(), 1);
    drop(core);
    let later = Magpie::start(vec![text("Here is your answer.")]);
    let restarted = Core::start(&db, &later);
    talk(&restarted, "What happened?").await;
    let rebuilt = &later.requests()[0];
    let arguments = |request: &Request| {
        request.body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["tool_calls"].as_array())
            .flatten()
            .find(|c| c["function"]["name"] == "routine_report_failure")
            .map(|c| c["function"]["arguments"].to_string())
            .expect("the model sees the reported call")
    };
    let traces = [
        ("first_request", requests[0].body.to_string()),
        ("session_lines", lines.join("")),
        ("assistant_call", calls.join("")),
        ("stored_tool_result", tool_rows.join("")),
        ("tool_result", result.to_string()),
        ("fire_reason", stored),
        ("automations", listed.to_string()),
        ("next_arguments", arguments(current)),
        ("next_request", current.body.to_string()),
        ("rebuilt_arguments", arguments(rebuilt)),
        ("after_restart", rebuilt.body.to_string()),
    ];
    let exposed: Vec<_> = traces
        .iter()
        .filter_map(|(place, text)| text.contains(MARKER).then_some(*place))
        .collect();
    assert!(exposed.is_empty(), "unmasked in {exposed:?}");
}

#[tokio::test]
async fn a_failed_engine_turn_keeps_the_failure_but_no_partial_reply_or_unread_mark() {
    let answer = json!({"type": "message", "id": "partial", "message": {"role": "assistant", "timestamp": 1, "content": [{"type": "text", "text": "Unfinished check."}]}});
    let frames = json!([{"type": "line", "line": answer.to_string()}, {"type": "settled", "says": 1, "outcome": "failed", "error": {"message": "check stopped", "model_call": false}}]);
    let (db, s, conv) = due_routine("tick_failed_engine", &format!("send:{frames}")).await;
    let dir = temp_dir("tick-engine-failure");
    let engine = stand_in_engine(&dir);
    let m = Magpie::start(Vec::new());
    let core = Core::start_with_args(&db, &m, &["--engine", engine.to_str().unwrap()]);
    until("the engine turn failed", async || {
        turns(&s, conv)
            .await
            .iter()
            .any(|(_, state)| state == "failed")
    })
    .await;
    let rows = history(&core, "/agents/alpha/talk").await;
    assert!(rows.iter().any(|m| m["state"] == "failed"));
    assert!(!rows.iter().any(|m| m["role"] == "assistant"));
    assert_eq!(agent_last_message_at(&core).await, Value::Null);
    let sql = "SELECT count(*) FROM talk.messages WHERE role = 'assistant' AND content = 'Unfinished check.'";
    assert_eq!(sq1::<i64>(&s, "alpha", sql, &[]).await, 1);
}

#[tokio::test]
async fn words_sent_while_a_routine_is_quiet_get_their_own_reply() {
    let (db, s, conv) = due_routine("tick_owner", PROMPT).await;
    let (release, gate) = std::sync::mpsc::channel();
    let m = Magpie::start(vec![
        call("routine_no_update", json!({})),
        Reply::Gated(vec!["Still quiet.".into()], gate),
        text("Here is your answer."),
    ]);
    let core = Core::start(&db, &m);
    until("the routine is answering", async || m.requests().len() == 2).await;
    let response = http()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-lina-token", TOKEN)
        .json(&json!({"parts": [{"type": "text", "text": "An unrelated question."}]}))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    let during = get_json(&core, "/agents/alpha/talk").await;
    assert!(during["reply"].is_null());
    assert_eq!(agent_last_message_at(&core).await, Value::Null);
    release.send(()).unwrap();
    let _ = response.text().await.unwrap();
    until("the owner got an answer", async || {
        turns(&s, conv)
            .await
            .iter()
            .filter(|(_, state)| state == "complete")
            .count()
            == 2
    })
    .await;
    let visible = history(&core, "/agents/alpha/talk").await;
    assert_eq!(visible.len(), 2);
    assert!(content(&visible[0]).contains("An unrelated question."));
    assert_eq!(content(&visible[1]), "Here is your answer.");
    assert!(agent_last_message_at(&core).await.is_number());
    let requests = m.requests();
    let tools = requests.last().unwrap().body["tools"].to_string();
    assert!(!tools.contains("routine_no_update") && !tools.contains("routine_report_failure"));
}

#[tokio::test]
async fn only_the_keeper_sees_the_reason_and_a_regular_turn_cannot_report_for_it() {
    let (db, s) = store_agents("tick_keeper", &["alpha", "beta"]).await;
    let routine = set(
        &s,
        "daily",
        new("0 0 * * *", "UTC"),
        DateTime::<Utc>::from(SystemTime::now()) - TimeDelta::days(2),
    )
    .await;
    let m = Magpie::start(vec![
        call("routine_report_failure", json!({"reason": REASON})),
        text("The check failed."),
        call("routine_no_update", json!({})),
        text("Your regular reply."),
    ]);
    let core = Core::start(&db, &m);
    let conv = q1(
        &s,
        "SELECT conversation_id FROM public.routines WHERE routine_id = $1",
        &[&routine.0],
    )
    .await;
    wait_fire_complete(&s, conv).await;
    let other = get_json(&core, "/agents/beta/automations").await;
    assert_eq!(other["automations"], json!([]));
    assert!(history(&core, "/agents/beta/talk").await.is_empty());
    talk_agent(&core, "beta", "[LINA routine] Please check the source.").await;
    let own = get_json(&core, "/agents/alpha/automations").await;
    let report = &own["automations"][0]["fires"][0];
    assert_eq!(report["outcome"], "failed");
    assert_eq!(report["reason"], REASON);
    assert!(
        history(&core, "/agents/beta/talk")
            .await
            .iter()
            .any(|m| content(m) == "Your regular reply.")
    );
    assert_eq!(fire_rows(&s).await.len(), 1);
}

#[tokio::test]
async fn a_quiet_routine_cut_off_by_a_restart_stays_out_of_the_conversation() {
    let (db, s, conv) = due_routine("tick_quiet_cut", PROMPT).await;
    let m = Magpie::start(vec![
        call("routine_no_update", json!({})),
        Reply::Hold(vec!["Half of ".into()]),
    ]);
    let core = Core::start(&db, &m);
    until("the routine reported quiet", async || {
        m.requests().len() == 2
    })
    .await;
    drop(core);

    let later = Magpie::start(Vec::new());
    let core = Core::start(&db, &later);
    until("the cut-off turn is interrupted", async || {
        turns(&s, conv)
            .await
            .iter()
            .any(|(_, st)| st == "interrupted")
    })
    .await;
    let sql = "SELECT outcome FROM public.fires";
    assert_eq!(q1::<String>(&s, sql, &[]).await, "quiet");
    assert!(history(&core, "/agents/alpha/talk").await.is_empty());
    assert_eq!(agent_last_message_at(&core).await, Value::Null);
}

#[tokio::test]
async fn a_quiet_routine_whose_turn_then_fails_stays_out_of_the_conversation() {
    let (db, s, conv) = due_routine("tick_quiet_failed", PROMPT).await;
    let refused = Reply::Status(400, json!({"error": {"message": "refused"}}).to_string());
    let m = Magpie::start(vec![call("routine_no_update", json!({})), refused]);
    let core = Core::start(&db, &m);
    until("the turn failed after the quiet report", async || {
        turns(&s, conv).await.iter().any(|(_, st)| st == "failed")
    })
    .await;
    let sql = "SELECT outcome FROM public.fires";
    assert_eq!(q1::<String>(&s, sql, &[]).await, "quiet");
    assert!(history(&core, "/agents/alpha/talk").await.is_empty());
    assert_eq!(agent_last_message_at(&core).await, Value::Null);
}

#[derive(Clone, Copy)]
enum Failure {
    Read,
    Report,
}

const DRAFT: &str = "A draft that must stay hidden.";
const CHOICES: [&str; 2] = ["approve", "reject"];

/// An approval card the person has open, as the core opens one: the two choices and the approval it names.
async fn open_approval(s: &Store) -> TodoId {
    let options = CHOICES.map(String::from);
    let new = NewTodo {
        options: &options,
        judgement: true,
        ..new_todo(None, "Approve the budget?")
    };
    let card = open_todo(s, "alpha", new).await;
    let approval = json!({"target": "Spend the budget"});
    shared(s, async |tx| {
        goals::todo_approval(tx, card, SPEND_BUDGET, &approval).await
    })
    .await;
    card
}

async fn card_row(s: &Store, card: TodoId) -> String {
    let sql = "SELECT concat_ws('|', state, coalesce(answer, '-'), array_to_string(options, ','), approval IS NOT NULL)
        FROM goals.todos WHERE todo_id = $1";
    q1(s, sql, &[&card.0]).await
}

/// The card is still open with both choices, refuses typed words, and ends once on the person's choice.
async fn approval_stays_answerable(core: &Core, s: &Store, card: TodoId, choice: &str, name: &str) {
    let shown = item(core, card.0).await;
    assert_eq!(shown["todo"]["options"], json!(CHOICES), "{name}: {shown}");
    assert_eq!(
        shown["todo"]["approval"]["target"], "Spend the budget",
        "{name}: {shown}"
    );
    assert_eq!(card_row(s, card).await, "open|-|approve,reject|t", "{name}");
    let path = format!("/goals/items/{}/answer", card.0);
    let typed = json!({"text": "Approved."});
    post_err(core, &path, typed, 400, "not_an_option").await;
    assert_eq!(card_row(s, card).await, "open|-|approve,reject|t", "{name}");
    let (status, ended) = post_json(core, &path, Some(&json!({"option": choice})), true).await;
    assert_eq!(status, 200, "{name}: {ended}");
    let done = format!("done|{choice}|approve,reject|t");
    assert_eq!(card_row(s, card).await, done, "{name}");
    let other = if choice == "approve" {
        "reject"
    } else {
        "approve"
    };
    post_err(core, &path, json!({"option": other}), 409, "not_open").await;
    assert_eq!(card_row(s, card).await, done, "{name}");
}

/// A failure and a quiet request in the given order, then a draft; the run ends cleanly or is cut off by a restart.
/// History shows one failed run with its masked reason, the draft stays out of the chat, nothing is sent out, and
/// an approval card the person has open stays answerable (lina#1276, lina#1298).
async fn quiet_meets_failure(name: &str, failure: Failure, failure_first: bool, restart: bool) {
    const MARKER: &str = "synthetic-only-1276";
    let (db, s, conv) = due_routine(name, PROMPT).await;
    let card = open_approval(&s).await;
    let sent = "SELECT count(*) FROM public.outgoing";
    let told = q1::<i64>(&s, sent, &[]).await;
    let failing = match failure {
        Failure::Read => call("read", json!({"path": "missing-source.txt"})),
        Failure::Report => call(
            "routine_report_failure",
            json!({"reason": format!("The feed refused us. Password: {MARKER}")}),
        ),
    };
    let quiet = call("routine_no_update", json!({}));
    let (first, second) = if failure_first {
        (failing, quiet)
    } else {
        (quiet, failing)
    };
    let draft = Reply::Said(
        vec![DRAFT.into()],
        vec![("draft-list".into(), "work_list".into(), "{}".into())],
    );
    let last = if restart {
        Reply::Hold(vec!["More of the draft".into()])
    } else {
        text("The rest of the draft.")
    };
    let m = Magpie::start(vec![first, second, draft, last]);
    let later = Magpie::start(vec![text("Noted.")]);
    let mut core = Core::start(&db, &m);
    if restart {
        let stored = "SELECT count(*) FROM talk.messages
            WHERE (role = 'assistant' AND content = $1) OR (role = 'tool' AND tool_call_id = 'draft-list')";
        until("the draft and its call's result are stored", async || {
            m.requests().len() == 4 && sq1::<i64>(&s, "alpha", stored, &[&DRAFT]).await == 2
        })
        .await;
        drop(core);
        core = Core::start(&db, &later);
        until("the cut-off turn is interrupted", async || {
            turns(&s, conv)
                .await
                .iter()
                .any(|(_, st)| st == "interrupted")
        })
        .await;
    } else {
        wait_fire_complete(&s, conv).await;
    }
    let listed = get_json(&core, "/agents/alpha/automations").await;
    let [fire] = &listed["automations"][0]["fires"].as_array().unwrap()[..] else {
        panic!("{listed} is not one fire")
    };
    assert_eq!(fire["outcome"], "failed", "{name}: {fire}");
    let reason = fire["reason"].as_str().unwrap();
    match failure {
        Failure::Read => assert_eq!(reason, "The read call failed.", "{name}"),
        Failure::Report => {
            assert!(
                reason.starts_with("The feed refused us."),
                "{name}: {reason}"
            );
            assert!(!reason.contains(MARKER), "{name}: {reason}");
        }
    }
    let shown = history(&core, "/agents/alpha/talk").await;
    assert!(
        !shown.iter().any(|row| content(row).contains("draft")),
        "{name}: {shown:?}"
    );
    assert_eq!(agent_last_message_at(&core).await, Value::Null, "{name}");
    assert_eq!(q1::<i64>(&s, sent, &[]).await, told, "{name}");
    let choice = if failure_first { "approve" } else { "reject" };
    approval_stays_answerable(&core, &s, card, choice, name).await;
}

#[tokio::test]
async fn a_failed_read_and_a_quiet_request_record_one_failure_in_either_order() {
    for (name, failure_first, restart) in [
        ("tick_read_first_clean", true, false),
        ("tick_read_later_clean", false, false),
        ("tick_read_first_cut", true, true),
        ("tick_read_later_cut", false, true),
    ] {
        quiet_meets_failure(name, Failure::Read, failure_first, restart).await;
    }
}

#[tokio::test]
async fn a_reported_failure_and_a_quiet_request_record_one_failure_in_either_order() {
    for (name, failure_first, restart) in [
        ("tick_report_first_clean", true, false),
        ("tick_report_later_clean", false, false),
        ("tick_report_first_cut", true, true),
        ("tick_report_later_cut", false, true),
    ] {
        quiet_meets_failure(name, Failure::Report, failure_first, restart).await;
    }
}

#[tokio::test]
async fn a_quiet_request_with_a_call_left_without_result_fails() {
    let (db, s, conv) = due_routine("tick_quiet_missing", PROMPT).await;
    let m = Magpie::start(vec![
        call("routine_no_update", json!({})),
        call_id("slow", "bash", json!({"command": "exec sleep 300"})),
    ]);
    let core = Core::start(&db, &m);
    let made = "SELECT count(*) FROM talk.messages WHERE tool_calls @> '[{\"id\": \"slow\"}]'";
    until("the slow call is stored", async || {
        sq1::<i64>(&s, "alpha", made, &[]).await == 1
    })
    .await;
    drop(core);
    let core = Core::start(&db, &Magpie::start(Vec::new()));
    until("the cut-off turn is interrupted", async || {
        turns(&s, conv)
            .await
            .iter()
            .any(|(_, st)| st == "interrupted")
    })
    .await;
    let listed = get_json(&core, "/agents/alpha/automations").await;
    let fire = &listed["automations"][0]["fires"][0];
    assert_eq!(
        (&fire["outcome"], &fire["reason"]),
        (
            &json!("failed"),
            &json!("The bash call returned no result before the run ended.")
        )
    );
    assert!(history(&core, "/agents/alpha/talk").await.is_empty());
}

#[tokio::test]
async fn a_failed_call_stays_failed_when_a_retried_call_reuses_its_id() {
    let refused = Reply::Status(500, json!({"error": {"message": "busy"}}).to_string());
    let fire = vec![
        call_id("same", "read", json!({"path": "missing-source.txt"})),
        refused,
        call_id("same", "work_list", json!({})),
        call("routine_no_update", json!({})),
        text("Nothing changed."),
    ];
    let f = fire_from_talk("tick_reused_id", fire).await;
    let results =
        "SELECT count(*) FROM talk.messages WHERE role = 'tool' AND tool_call_id = 'same'";
    assert_eq!(sq1::<i64>(&f.s, "alpha", results, &[]).await, 2);
    let fire = listed_fire(&f).await;
    assert_eq!(
        (&fire["outcome"], &fire["reason"]),
        (&json!("failed"), &json!("The read call failed."))
    );
}

#[tokio::test]
async fn a_quiet_request_after_successful_reads_is_one_quiet_run() {
    let fire = vec![
        call("work_list", json!({})),
        call("routine_no_update", json!({})),
        text("Nothing changed."),
    ];
    let f = fire_from_talk("tick_quiet_read", fire).await;
    assert_eq!(listed_fire(&f).await["outcome"], "quiet");
    assert!(history(&f.core, "/agents/alpha/talk").await.is_empty());
    assert_eq!(agent_last_message_at(&f.core).await, Value::Null);
    let unread = "SELECT count(*) FROM talk.notices WHERE read_at IS NULL";
    assert_eq!(sq1::<i64>(&f.s, "alpha", unread, &[]).await, 0);
    let sent = "SELECT count(*) FROM public.outgoing";
    assert_eq!(q1::<i64>(&f.s, sent, &[]).await, 0);
    let owed = shared(&f.s, async |tx| lina_core::push::push_owed(tx).await).await;
    assert!(owed.is_empty(), "{} pushes are owed", owed.len());
}

#[tokio::test]
async fn a_routine_reply_does_not_answer_the_persons_failed_message() {
    const LABEL: &str = "Messages from the person that no reply has followed yet";
    let (db, s) = store("tick_owed").await;
    let refused = Reply::Status(400, json!({"error": {"message": "refused"}}).to_string());
    let m = Magpie::start(vec![refused]);
    let core = Core::start(&db, &m);
    let first = http()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-lina-token", TOKEN)
        .json(&json!({"parts": [{"type": "text", "text": "First question."}]}))
        .send()
        .await
        .unwrap();
    let _ = first.text().await.unwrap();
    let states = "SELECT state FROM talk.turns";
    until("the person's turn failed", async || {
        scol1::<String>(&s, "alpha", states, &[]).await == ["failed"]
    })
    .await;
    drop(core);

    let ago = DateTime::<Utc>::from(SystemTime::now()) - TimeDelta::days(2);
    set(&s, "daily", new("0 0 * * *", "UTC"), ago).await;
    let later = Magpie::start(vec![
        text("The check is done."),
        text("Here is the answer."),
    ]);
    let _core = Core::start(&db, &later);
    until(
        "a turn after the routine carried the failed message",
        async || {
            later.requests().get(1).is_some_and(|r| {
                let body = r.body["messages"].to_string();
                body.contains(LABEL) && body.contains("First question.")
            })
        },
    )
    .await;
}

fn structured_monitor(
    cron: &'static str,
    zone: &'static str,
    deadline: DateTime<Utc>,
) -> RoutineChange<'static> {
    RoutineChange {
        kind: Some(lina_core::scheduler::RoutineKind::Monitor),
        cron: Some(cron),
        zone: Some(zone),
        prompt: Some("Alert the person."),
        reason: Some("Low stock alert"),
        measure: Some("stock"),
        direction: Some(lina_core::scheduler::Direction::Below),
        threshold: Some(10.0),
        unit: Some("units"),
        deadline: Some(deadline),
        ..Default::default()
    }
}

fn follow_up_change(
    at: DateTime<Utc>,
    zone: &'static str,
    prompt: &'static str,
    target: Option<(lina_core::scheduler::TargetKind, Uuid)>,
) -> RoutineChange<'static> {
    RoutineChange {
        kind: Some(lina_core::scheduler::RoutineKind::FollowUp),
        zone: Some(zone),
        prompt: Some(prompt),
        at: Some(at),
        target_kind: target.map(|(k, _)| k),
        target_id: target.map(|(_, id)| id),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_structured_monitor_refuses_incomplete_definitions_and_follow_up_refuses_past_time() {
    let (_db, s) = store("tick_validate_new").await;
    let now = instant("2030-01-01T00:00:00Z");
    let deadline = instant("2030-01-02T00:00:00Z");
    let agent = alpha();

    let missing_deadline = RoutineChange {
        deadline: None,
        ..structured_monitor("0 * * * *", "UTC", deadline)
    };
    assert!(matches!(
        cron::set(&s, &agent, "m1", missing_deadline, now)
            .await
            .unwrap(),
        Err(RoutineError::MonitorIncomplete)
    ));
    let missing_threshold = RoutineChange {
        threshold: None,
        ..structured_monitor("0 * * * *", "UTC", deadline)
    };
    assert!(matches!(
        cron::set(&s, &agent, "m2", missing_threshold, now)
            .await
            .unwrap(),
        Err(RoutineError::MonitorIncomplete)
    ));
    let missing_unit = RoutineChange {
        unit: None,
        ..structured_monitor("0 * * * *", "UTC", deadline)
    };
    assert!(matches!(
        cron::set(&s, &agent, "m3", missing_unit, now)
            .await
            .unwrap(),
        Err(RoutineError::MonitorIncomplete)
    ));
    let missing_measure = RoutineChange {
        measure: None,
        ..structured_monitor("0 * * * *", "UTC", deadline)
    };
    assert!(matches!(
        cron::set(&s, &agent, "m4", missing_measure, now)
            .await
            .unwrap(),
        Err(RoutineError::MonitorIncomplete)
    ));
    let nan_threshold = RoutineChange {
        threshold: Some(f64::NAN),
        ..structured_monitor("0 * * * *", "UTC", deadline)
    };
    assert!(matches!(
        cron::set(&s, &agent, "m5", nan_threshold, now)
            .await
            .unwrap(),
        Err(RoutineError::InvalidThreshold)
    ));
    let past_deadline = structured_monitor("0 * * * *", "UTC", now);
    assert!(matches!(
        cron::set(&s, &agent, "m6", past_deadline, now)
            .await
            .unwrap(),
        Err(RoutineError::InvalidDeadline)
    ));
    let before_first_check = structured_monitor("0 * * * *", "UTC", now + TimeDelta::minutes(30));
    assert!(matches!(
        cron::set(&s, &agent, "m7", before_first_check, now)
            .await
            .unwrap(),
        Err(RoutineError::InvalidDeadline)
    ));

    let past_fu = follow_up_change(now, "UTC", "Look again.", None);
    assert!(matches!(
        cron::set(&s, &agent, "f1", past_fu, now).await.unwrap(),
        Err(RoutineError::PastTime)
    ));
    let with_cron = RoutineChange {
        cron: Some("0 * * * *"),
        ..follow_up_change(now + TimeDelta::hours(1), "UTC", "Look again.", None)
    };
    assert!(matches!(
        cron::set(&s, &agent, "f2", with_cron, now).await.unwrap(),
        Err(RoutineError::FollowUpFields)
    ));
    let missing_target = follow_up_change(
        now + TimeDelta::hours(1),
        "UTC",
        "Check goal.",
        Some((lina_core::scheduler::TargetKind::Goal, Uuid::new_v4())),
    );
    assert!(matches!(
        cron::set(&s, &agent, "f3", missing_target, now)
            .await
            .unwrap(),
        Err(RoutineError::Target)
    ));
    assert_eq!(
        q1::<i64>(
            &s,
            "SELECT count(*) FROM public.routines WHERE job IS NULL",
            &[]
        )
        .await,
        0
    );
}

#[tokio::test]
async fn a_structured_monitor_crosses_once_writes_one_card_and_ignores_second_crossing() {
    use lina_core::scheduler::{ReadingOutcome, record_reading};
    let (_db, s) = store("tick_monitor_cross").await;
    let now = instant("2030-01-01T00:00:00Z");
    let deadline = instant("2030-01-03T00:00:00Z");
    let id = set(
        &s,
        "stock-watch",
        structured_monitor("0 * * * *", "UTC", deadline),
        now,
    )
    .await;

    let first_at = instant("2030-01-01T01:00:00Z");
    let t1 = tick(&s, first_at).await.turns;
    assert_eq!(t1.len(), 1);
    assert!(t1[0].content.contains("monitor_report_reading"));
    assert!(t1[0].content.contains("stock below 10 units"));

    let res1 = s
        .scoped(&alpha(), async |tx| {
            record_reading(
                tx,
                &alpha(),
                t1[0].conversation,
                t1[0].id,
                12.0,
                Some("plenty"),
                first_at,
            )
            .await
        })
        .await
        .unwrap();
    assert_eq!(
        res1,
        ReadingOutcome::NotCrossed {
            value: 12.0,
            threshold: 10.0
        }
    );
    let state: String = q1(
        &s,
        "SELECT state FROM public.routines WHERE routine_id = $1",
        &[&id.0],
    )
    .await;
    assert_eq!(state, "watching");
    let cards = sq1::<i64>(
        &s,
        "alpha",
        "SELECT count(*) FROM talk.messages WHERE native #>> '{ref,kind}' = 'monitor'",
        &[],
    )
    .await;
    assert_eq!(cards, 0);

    let second_at = instant("2030-01-01T02:00:00Z");
    let t2 = tick(&s, second_at).await.turns;
    assert_eq!(t2.len(), 1);
    let res2 = s
        .scoped(&alpha(), async |tx| {
            record_reading(
                tx,
                &alpha(),
                t2[0].conversation,
                t2[0].id,
                7.0,
                Some("low"),
                second_at,
            )
            .await
        })
        .await
        .unwrap();
    assert_eq!(
        res2,
        ReadingOutcome::Crossed {
            value: 7.0,
            threshold: 10.0,
            card_written: true
        }
    );
    let state: String = q1(
        &s,
        "SELECT state FROM public.routines WHERE routine_id = $1",
        &[&id.0],
    )
    .await;
    assert_eq!(state, "crossed");
    assert_eq!(
        sq1::<i64>(
            &s,
            "alpha",
            "SELECT count(*) FROM talk.messages WHERE native #>> '{ref,kind}' = 'monitor' AND native #>> '{ref,id}' = $1",
            &[&id.0.to_string()],
        )
        .await,
        1
    );

    // Second crossing attempt on a simulated fire row writes nothing and keeps exactly one card.
    let extra_turn = Uuid::new_v4();
    let third_at = instant("2030-01-01T03:00:00Z");
    assert!(tick(&s, third_at).await.turns.is_empty());
    exec(
        &s,
        "INSERT INTO public.fires (routine_id, slot, missed, turn_id, fired_at) VALUES ($1, $2, 0, $3, $2)",
        &[&id.0, &SystemTime::from(third_at), &extra_turn],
    )
    .await;
    let res3 = s
        .scoped(&alpha(), async |tx| {
            record_reading(
                tx,
                &alpha(),
                t2[0].conversation,
                extra_turn,
                3.0,
                Some("still low"),
                third_at,
            )
            .await
        })
        .await
        .unwrap();
    assert_eq!(res3, ReadingOutcome::AlreadyCrossed);
    assert_eq!(
        sq1::<i64>(
            &s,
            "alpha",
            "SELECT count(*) FROM talk.messages WHERE native #>> '{ref,kind}' = 'monitor'",
            &[],
        )
        .await,
        1
    );
}

#[tokio::test]
async fn a_structured_monitor_ends_after_its_deadline_and_runs_no_more() {
    use lina_core::scheduler::{ReadingOutcome, record_reading};
    let (_db, s) = store("tick_monitor_deadline").await;
    let now = instant("2030-01-01T00:00:00Z");
    let deadline = instant("2030-01-01T02:30:00Z");
    let id = set(
        &s,
        "expiring",
        structured_monitor("0 * * * *", "UTC", deadline),
        now,
    )
    .await;

    let t1 = tick(&s, instant("2030-01-01T01:00:00Z")).await.turns;
    assert_eq!(t1.len(), 1);
    assert!(tick(&s, deadline).await.turns.is_empty());
    let state: String = q1(
        &s,
        "SELECT state FROM public.routines WHERE routine_id = $1",
        &[&id.0],
    )
    .await;
    assert_eq!(state, "ended");
    assert!(
        tick(&s, deadline + TimeDelta::days(1))
            .await
            .turns
            .is_empty()
    );

    let late = s
        .scoped(&alpha(), async |tx| {
            record_reading(
                tx,
                &alpha(),
                t1[0].conversation,
                t1[0].id,
                1.0,
                Some("too late"),
                deadline,
            )
            .await
        })
        .await
        .unwrap();
    assert_eq!(late, ReadingOutcome::Ended);
    assert_eq!(
        sq1::<i64>(
            &s,
            "alpha",
            "SELECT count(*) FROM talk.messages WHERE native #>> '{ref,kind}' = 'monitor'",
            &[],
        )
        .await,
        0
    );
}

#[tokio::test]
async fn a_follow_up_fires_once_across_racing_ticks_and_restart_and_downtime() {
    let (_db, s) = store("tick_followup_once").await;
    let now = instant("2030-01-01T00:00:00Z");
    let due = instant("2030-01-01T06:00:00Z");
    let id = set(
        &s,
        "check-reply",
        follow_up_change(due, "Asia/Seoul", "Did they reply?", None),
        now,
    )
    .await;

    assert!(tick(&s, due - TimeDelta::seconds(1)).await.turns.is_empty());
    // Overdue after downtime: fires once when core starts/ticks after due time.
    let overdue = due + TimeDelta::hours(4);
    assert_eq!(race(&s, overdue).await, 1);
    assert_eq!(race(&s, overdue + TimeDelta::minutes(1)).await, 0);

    let (state, decision): (String, Option<String>) = row2(
        &s,
        "SELECT state, follow_up_decision FROM public.routines WHERE routine_id = $1",
        &[&id.0],
    )
    .await;
    assert_eq!(
        (state.as_str(), decision.as_deref()),
        ("fired", Some("fired"))
    );
    assert_eq!(fires(&s).await[&id.0], [(due, 0)]);

    // Simulate restart after queue commit: exactly one queued turn matches talk.pending_routine.
    let pending: Vec<String> = scol1(
        &s,
        "alpha",
        "SELECT m.content FROM talk.turns t JOIN talk.messages m ON m.turn_id = t.turn_id WHERE talk.pending_routine(t)",
        &[],
    )
    .await;
    assert_eq!(pending.len(), 1);
    assert!(pending[0].ends_with("Did they reply?"), "{pending:?}");
    assert!(
        tick(&s, overdue + TimeDelta::hours(1))
            .await
            .turns
            .is_empty()
    );
}

#[tokio::test]
async fn a_follow_up_about_a_goal_or_todo_drops_when_closed_before_its_time() {
    use lina_core::goals::{self, NewTodo, OpenedBy, TodoId};
    use lina_core::scheduler::TargetKind;

    let (_db, s) = store("tick_followup_drop").await;
    let set_at = DateTime::<Utc>::from(SystemTime::now()) - TimeDelta::seconds(5);
    let due = DateTime::<Utc>::from(SystemTime::now()) + TimeDelta::hours(2);

    let (conv, goal_id, todo_id): (Uuid, Uuid, TodoId) = s
        .scoped(&alpha(), async |tx| {
            let agent = alpha();
            let conv = Uuid::new_v4();
            tx.execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES ($1, 'alpha', 'app', 'Alpha.')",
                &[&conv],
            )
            .await?;
            let goal = goals::goal_open(tx, &agent, conv, "Ship report", "Finish it", None, None).await?;
            let todo = goals::todo_open(
                tx,
                &agent,
                NewTodo {
                    goal: None,
                    task: None,
                    what: "Approve draft",
                    why: "Before sending",
                    recommend: "yes",
                    material: "",
                    once_key: None,
                    options: &[],
                    due: None,
                    judgement: false,
                    held: false,
                    opened_by: OpenedBy::Agent,
                },
            )
            .await?
            .expect("todo opened");
            Ok((conv, goal.0, todo))
        })
        .await
        .unwrap();
    let _ = conv;

    let g_fu = set(
        &s,
        "goal-look",
        follow_up_change(due, "UTC", "Check goal.", Some((TargetKind::Goal, goal_id))),
        set_at,
    )
    .await;
    let t_fu = set(
        &s,
        "todo-look",
        follow_up_change(
            due,
            "UTC",
            "Check todo.",
            Some((TargetKind::Todo, todo_id.0)),
        ),
        set_at,
    )
    .await;

    // Close both before due time.
    shared(&s, async |tx| {
        goals::goal_done(tx, goals::GoalId(goal_id), Some("done"), &[], &[]).await?;
        goals::todo_answer(tx, todo_id, goals::Answer::Text("Approved")).await?;
        Ok(())
    })
    .await;

    assert!(tick(&s, due + TimeDelta::minutes(5)).await.turns.is_empty());
    for id in [g_fu, t_fu] {
        let (state, decision): (String, Option<String>) = row2(
            &s,
            "SELECT state, follow_up_decision FROM public.routines WHERE routine_id = $1",
            &[&id.0],
        )
        .await;
        assert_eq!(
            (state.as_str(), decision.as_deref()),
            ("dropped", Some("target_closed"))
        );
    }
    assert!(fires(&s).await.is_empty());
    // Retrying tick preserves dropped decision.
    assert!(tick(&s, due + TimeDelta::hours(1)).await.turns.is_empty());
}

#[tokio::test]
async fn automations_route_lists_structured_monitor_condition_and_follow_up_time() {
    let (db, s) = store("tick_automations_list").await;
    let now = instant("2030-01-01T00:00:00Z");
    let deadline = instant("2030-01-02T00:00:00Z");
    let at = instant("2030-01-01T09:00:00Z");
    set(
        &s,
        "price-watch",
        structured_monitor("*/30 * * * *", "UTC", deadline),
        now,
    )
    .await;
    set(
        &s,
        "look-tomorrow",
        follow_up_change(at, "Asia/Seoul", "Check mail.", None),
        now,
    )
    .await;

    let m = Magpie::start(Vec::new());
    let core = Core::start(&db, &m);
    let listed = get_json(&core, "/agents/alpha/automations").await;
    let items = listed["automations"].as_array().unwrap();
    let fu = items.iter().find(|a| a["name"] == "look-tomorrow").unwrap();
    let mon = items.iter().find(|a| a["name"] == "price-watch").unwrap();

    assert_eq!(mon["kind"], "monitor");
    assert_eq!(mon["state"], "watching");
    assert_eq!(mon["when"], "stock below 10 units");
    assert_eq!(mon["reason"], "Low stock alert");
    assert_eq!(mon["measure"], "stock");
    assert_eq!(mon["direction"], "below");
    assert_eq!(mon["threshold"], 10.0);
    assert_eq!(mon["unit"], "units");
    assert_eq!(mon["deadline"], deadline.timestamp());

    assert_eq!(fu["kind"], "follow_up");
    assert_eq!(fu["state"], "waiting");
    assert_eq!(fu["zone"], "Asia/Seoul");
    assert!(
        fu["when"]
            .as_str()
            .unwrap()
            .contains("2030-01-01T18:00:00+09:00")
    );
    assert!(fu["when"].as_str().unwrap().contains("Asia/Seoul"));
    assert_eq!(fu["next_run"], at.timestamp());
}

#[tokio::test]
async fn a_monitor_retains_downtime_gap_after_current_read_and_crosses_once_later() {
    use lina_core::scheduler::{ReadingOutcome, record_reading};
    let (_db, s) = store("tick_monitor_gap").await;
    let now = instant("2030-01-01T00:00:00Z");
    let deadline = instant("2030-01-02T00:00:00Z");
    let id = set(
        &s,
        "gap-watch",
        structured_monitor("0 * * * *", "UTC", deadline),
        now,
    )
    .await;
    let orig_conv: Uuid = q1(
        &s,
        "SELECT conversation_id FROM public.routines WHERE routine_id = $1",
        &[&id.0],
    )
    .await;

    // Create a second active conversation so we verify the crossing card lands in the original chat.
    let other_conv = Uuid::new_v4();
    s.scoped(&alpha(), async |tx| {
        tx.execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES ($1, 'alpha', 'goal', 'Other.')",
            &[&other_conv],
        )
        .await?;
        Ok(())
    })
    .await
    .unwrap();

    // Miss checks at 01:00, 02:00, 03:00; recover at 04:05 (slot 04:00, missed = 3).
    let recover_at = instant("2030-01-01T04:05:00Z");
    let (a, b) = tokio::join!(tick(&s, recover_at), tick(&s, recover_at));
    let mut recovered: Vec<_> = a.turns.into_iter().chain(b.turns).collect();
    assert_eq!(recovered.len(), 1);
    let r_turn = recovered.pop().unwrap();
    assert_eq!(r_turn.conversation, orig_conv);

    // Current read is back below threshold (12 >= 10): no crossing card, gap retained.
    let res = s
        .scoped(&alpha(), async |tx| {
            record_reading(
                tx,
                &alpha(),
                orig_conv,
                r_turn.id,
                12.0,
                Some("recovered"),
                recover_at,
            )
            .await
        })
        .await
        .unwrap();
    assert!(matches!(res, ReadingOutcome::NotCrossed { .. }));

    let (missed, gap_from, gap_to): (i32, Option<SystemTime>, Option<SystemTime>) = shared(&s, async |tx| {
        let r = tx
            .query_one(
                "SELECT missed, gap_from, gap_to FROM public.fires WHERE routine_id = $1 ORDER BY slot LIMIT 1",
                &[&id.0],
            )
            .await?;
        Ok((r.get(0), r.get(1), r.get(2)))
    })
    .await;
    assert_eq!(missed, 3);
    assert_eq!(
        gap_from.map(DateTime::<Utc>::from),
        Some(instant("2030-01-01T01:00:00Z"))
    );
    assert_eq!(
        gap_to.map(DateTime::<Utc>::from),
        Some(instant("2030-01-01T04:00:00Z"))
    );
    assert_eq!(
        sq1::<i64>(
            &s,
            "alpha",
            "SELECT count(*) FROM talk.messages WHERE native #>> '{ref,kind}' = 'monitor'",
            &[]
        )
        .await,
        0
    );

    // Later verified crossing reaches the original chat once; gap remains on the earlier fire row.
    let later = instant("2030-01-01T05:00:00Z");
    let t_later = tick(&s, later).await.turns;
    assert_eq!(t_later.len(), 1);
    let res2 = s
        .scoped(&alpha(), async |tx| {
            record_reading(
                tx,
                &alpha(),
                orig_conv,
                t_later[0].id,
                6.0,
                Some("crossed"),
                later,
            )
            .await
        })
        .await
        .unwrap();
    assert!(matches!(
        res2,
        ReadingOutcome::Crossed {
            card_written: true,
            ..
        }
    ));
    let card_convs: Vec<String> = scol1(
        &s,
        "alpha",
        "SELECT conversation_id FROM talk.messages WHERE native #>> '{ref,kind}' = 'monitor'",
        &[],
    )
    .await;
    assert_eq!(card_convs, [orig_conv.to_string()]);
    let gap_still_there: i64 = q1(
        &s,
        "SELECT count(*) FROM public.fires WHERE routine_id = $1 AND missed = 3 AND gap_from IS NOT NULL AND gap_to IS NOT NULL",
        &[&id.0],
    )
    .await;
    assert_eq!(gap_still_there, 1);
}

#[tokio::test]
async fn startup_recovery_ends_expired_monitor_and_settles_overdue_follow_ups_once_across_restarts()
{
    use lina_core::goals::{self, GoalId};
    use lina_core::scheduler::TargetKind;

    let (_db, s) = store("tick_recovery_matrix").await;
    let base = DateTime::<Utc>::from(SystemTime::now()) - TimeDelta::seconds(5);
    let deadline = base + TimeDelta::hours(2);
    let due = base + TimeDelta::hours(3);

    let (closed_goal, open_goal): (GoalId, GoalId) = s
        .scoped(&alpha(), async |tx| {
            let agent = alpha();
            let c1 = Uuid::new_v4();
            let c2 = Uuid::new_v4();
            tx.execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES ($1, 'alpha', 'goal', 'G1.'), ($2, 'alpha', 'goal', 'G2.')",
                &[&c1, &c2],
            )
            .await?;
            let g1 = goals::goal_open(tx, &agent, c1, "Closed early", "done soon", None, None).await?;
            let g2 = goals::goal_open(tx, &agent, c2, "Still open", "wait on it", None, None).await?;
            Ok((g1, g2))
        })
        .await
        .unwrap();

    let mon = set(
        &s,
        "expired-mon",
        structured_monitor("0 * * * *", "UTC", deadline),
        base,
    )
    .await;
    let fu_closed = set(
        &s,
        "fu-closed",
        follow_up_change(
            due,
            "UTC",
            "Check closed goal.",
            Some((TargetKind::Goal, closed_goal.0)),
        ),
        base,
    )
    .await;
    let fu_open = set(
        &s,
        "fu-open",
        follow_up_change(
            due,
            "UTC",
            "Check open goal.",
            Some((TargetKind::Goal, open_goal.0)),
        ),
        base,
    )
    .await;

    // Close g1 before `due`.
    shared(&s, async |tx| {
        goals::goal_done(tx, closed_goal, Some("done"), &[], &[]).await
    })
    .await;

    // Restart after monitor deadline and follow-up due times have passed.
    let after_restart = due + TimeDelta::hours(2);
    let batch = tick(&s, after_restart).await;
    assert_eq!(batch.turns.len(), 1);
    assert!(
        batch.turns[0].content.ends_with("Check open goal."),
        "{:?}",
        batch.turns[0].content
    );

    assert_eq!(
        q1::<String>(
            &s,
            "SELECT state FROM public.routines WHERE routine_id = $1",
            &[&mon.0]
        )
        .await,
        "ended"
    );
    assert_eq!(
        q1::<i64>(
            &s,
            "SELECT count(*) FROM public.fires WHERE routine_id = $1",
            &[&mon.0]
        )
        .await,
        0
    );
    assert_eq!(
        row2::<String, Option<String>>(
            &s,
            "SELECT state, follow_up_decision FROM public.routines WHERE routine_id = $1",
            &[&fu_closed.0],
        )
        .await,
        ("dropped".into(), Some("target_closed".into()))
    );
    assert_eq!(
        q1::<i64>(
            &s,
            "SELECT count(*) FROM public.fires WHERE routine_id = $1",
            &[&fu_closed.0]
        )
        .await,
        0
    );
    assert_eq!(
        row2::<String, Option<String>>(
            &s,
            "SELECT state, follow_up_decision FROM public.routines WHERE routine_id = $1",
            &[&fu_open.0],
        )
        .await,
        ("fired".into(), Some("fired".into()))
    );
    assert_eq!(
        q1::<i64>(
            &s,
            "SELECT count(*) FROM public.fires WHERE routine_id = $1",
            &[&fu_open.0]
        )
        .await,
        1
    );

    // Restart again after the queue commit: no new fires, same single pending turn for open target.
    assert!(
        tick(&s, after_restart + TimeDelta::hours(1))
            .await
            .turns
            .is_empty()
    );
    let pending: Vec<String> = scol1(
        &s,
        "alpha",
        "SELECT m.content FROM talk.turns t JOIN talk.messages m ON m.turn_id = t.turn_id WHERE talk.pending_routine(t)",
        &[],
    )
    .await;
    assert_eq!(pending.len(), 1);
    assert!(pending[0].ends_with("Check open goal."), "{pending:?}");
}

#[tokio::test]
async fn a_monitor_turn_reports_reading_through_its_tool_and_posts_one_card() {
    let (db, s) = store("tick_monitor_tool").await;
    let now = DateTime::<Utc>::from(SystemTime::now()) - TimeDelta::hours(2);
    let deadline = DateTime::<Utc>::from(SystemTime::now()) + TimeDelta::hours(24);
    let id = set(
        &s,
        "stock-tool",
        structured_monitor("0 * * * *", "UTC", deadline),
        now,
    )
    .await;
    let conv: Uuid = q1(
        &s,
        "SELECT conversation_id FROM public.routines WHERE routine_id = $1",
        &[&id.0],
    )
    .await;

    let model = Magpie::start(vec![
        call_id(
            "read",
            "monitor_report_reading",
            json!({"value": 6.5, "note": "Shelf count confirmed"}),
        ),
        text("Alert card sent."),
    ]);
    let core = Core::start(&db, &model);
    wait_fire_complete(&s, conv).await;

    let listed = get_json(&core, "/agents/alpha/automations").await;
    let mon = listed["automations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == id.0.to_string())
        .unwrap();
    assert_eq!(mon["state"], "crossed");
    assert_eq!(mon["crossed_value"], 6.5);
    assert_eq!(mon["fires"][0]["reading"], 6.5);
    assert_eq!(mon["fires"][0]["crossed"], true);

    let msgs = history(&core, "/agents/alpha/talk").await;
    let cards: Vec<_> = msgs
        .iter()
        .filter(|m| m["ref"]["kind"] == "monitor" && m["ref"]["id"] == id.0.to_string())
        .collect();
    assert_eq!(cards.len(), 1, "{msgs:?}");
    assert!(
        cards[0]["content"].as_str().unwrap().contains("6.5 units"),
        "{:?}",
        cards[0]
    );
}

#[tokio::test]
async fn a_superseded_monitor_check_reading_is_refused() {
    use lina_core::scheduler::{Direction, ReadingOutcome, record_reading};
    let (_db, s) = store("tick_monitor_superseded").await;
    let now = instant("2030-01-01T00:00:00Z");
    let deadline = instant("2030-01-03T00:00:00Z");
    let id = set(
        &s,
        "editable",
        structured_monitor("0 * * * *", "UTC", deadline),
        now,
    )
    .await;

    let first_at = instant("2030-01-01T01:00:00Z");
    let turns = tick(&s, first_at).await.turns;
    assert_eq!(turns.len(), 1);

    // Edit monitor to revision 2 with a different measure, direction, threshold, and unit.
    let updated = RoutineChange {
        measure: Some("cpu_temp"),
        direction: Some(Direction::Above),
        threshold: Some(80.0),
        unit: Some("C"),
        ..Default::default()
    };
    set(&s, "editable", updated, first_at).await;

    // The revision-1 turn cannot submit a reading against revision 2.
    let res = s
        .scoped(&alpha(), async |tx| {
            record_reading(
                tx,
                &alpha(),
                turns[0].conversation,
                turns[0].id,
                95.0,
                Some("stale reading"),
                first_at + TimeDelta::minutes(1),
            )
            .await
        })
        .await
        .unwrap();
    assert_eq!(res, ReadingOutcome::Superseded);
    assert_eq!(
        q1::<String>(
            &s,
            "SELECT state FROM public.routines WHERE routine_id = $1",
            &[&id.0]
        )
        .await,
        "watching"
    );
    assert_eq!(
        sq1::<i64>(
            &s,
            "alpha",
            "SELECT count(*) FROM talk.messages WHERE native #>> '{ref,kind}' = 'monitor'",
            &[],
        )
        .await,
        0
    );
}

#[tokio::test]
async fn undoing_monitor_and_follow_up_creation_stops_them() {
    use lina_core::permissions::decision;
    let (_db, s) = store("tick_undo_new").await;
    let now = instant("2030-01-01T00:00:00Z");
    let deadline = instant("2030-01-03T00:00:00Z");
    let mon = set(
        &s,
        "undo-mon",
        structured_monitor("0 * * * *", "UTC", deadline),
        now,
    )
    .await;
    let fu = set(
        &s,
        "undo-fu",
        follow_up_change(now + TimeDelta::hours(2), "UTC", "Later.", None),
        now,
    )
    .await;

    let rows = query(
        &s,
        "SELECT decision_id, (undo->>'routine')::uuid FROM permissions.decisions WHERE kind = 'routine'",
        &[],
    )
    .await;
    assert_eq!(rows.len(), 2);
    let kept = std::env::temp_dir();
    for row in rows {
        let dec: i64 = row.get(0);
        decision::undo(&s, &kept, dec).await.unwrap().unwrap();
        assert!(decision::undo(&s, &kept, dec).await.unwrap().is_err());
    }
    assert_eq!(
        q1::<String>(
            &s,
            "SELECT state FROM public.routines WHERE routine_id = $1",
            &[&mon.0]
        )
        .await,
        "ended"
    );
    assert_eq!(
        q1::<String>(
            &s,
            "SELECT state FROM public.routines WHERE routine_id = $1",
            &[&fu.0]
        )
        .await,
        "removed"
    );
    assert!(
        tick(&s, deadline - TimeDelta::hours(1))
            .await
            .turns
            .is_empty()
    );
}

#[tokio::test]
async fn a_superseded_manual_monitor_run_reading_is_refused() {
    use lina_core::scheduler::{Direction, ReadingOutcome, record_reading, routine_run};
    let (_db, s) = store("tick_monitor_manual_superseded").await;
    let now = instant("2030-01-01T00:00:00Z");
    let deadline = instant("2030-01-03T00:00:00Z");
    let id = set(
        &s,
        "manual-edit",
        structured_monitor("0 * * * *", "UTC", deadline),
        now,
    )
    .await;
    let turn = Uuid::new_v4();
    let run_at = instant("2030-01-01T00:30:00Z");
    let conv = s
        .scoped(&alpha(), async |tx| {
            let (conv, _) = routine_run(tx, &alpha(), id, turn, run_at)
                .await?
                .expect("manual monitor run started");
            Ok(conv)
        })
        .await
        .unwrap();

    // Edit monitor to revision 2 while the manual run is in flight.
    set(
        &s,
        "manual-edit",
        RoutineChange {
            measure: Some("cpu_temp"),
            direction: Some(Direction::Above),
            threshold: Some(80.0),
            unit: Some("C"),
            ..Default::default()
        },
        run_at,
    )
    .await;

    let res = s
        .scoped(&alpha(), async |tx| {
            record_reading(
                tx,
                &alpha(),
                conv,
                turn,
                95.0,
                Some("stale manual reading"),
                run_at + TimeDelta::minutes(1),
            )
            .await
        })
        .await
        .unwrap();
    assert_eq!(res, ReadingOutcome::Superseded);
    assert_eq!(
        q1::<String>(
            &s,
            "SELECT state FROM public.routines WHERE routine_id = $1",
            &[&id.0]
        )
        .await,
        "watching"
    );
    assert_eq!(
        sq1::<i64>(
            &s,
            "alpha",
            "SELECT count(*) FROM talk.messages WHERE native #>> '{ref,kind}' = 'monitor'",
            &[],
        )
        .await,
        0
    );
}

#[tokio::test]
async fn a_partial_follow_up_update_keeps_its_due_time_and_monitor_instruction_gates_action() {
    let (_db, s) = store("tick_partial_followup").await;
    let now = instant("2030-01-01T00:00:00Z");
    let due = instant("2030-01-01T09:00:00Z");
    let deadline = instant("2030-01-02T00:00:00Z");
    let fu = set(
        &s,
        "fu-partial",
        follow_up_change(due, "UTC", "Old prompt.", None),
        now,
    )
    .await;
    let updated = set(
        &s,
        "fu-partial",
        RoutineChange {
            prompt: Some("Updated prompt."),
            ..Default::default()
        },
        now + TimeDelta::minutes(5),
    )
    .await;
    assert_eq!(updated, fu);
    let stored_due: DateTime<Utc> = q1::<SystemTime>(
        &s,
        "SELECT next_due FROM public.routines WHERE routine_id = $1",
        &[&fu.0],
    )
    .await
    .into();
    assert_eq!(stored_due, due);
    let fired = tick(&s, due).await.turns;
    assert_eq!(fired.len(), 1);
    assert!(fired[0].content.ends_with("Updated prompt."));

    set(
        &s,
        "gated-mon",
        structured_monitor("0 * * * *", "UTC", deadline),
        due,
    )
    .await;
    let mon_turn = tick(&s, due + TimeDelta::hours(1)).await.turns;
    assert_eq!(mon_turn.len(), 1);
    assert!(
        mon_turn[0]
            .content
            .contains("Only if monitor_report_reading returns crossed: true"),
        "{}",
        mon_turn[0].content
    );
    assert!(mon_turn[0].content.ends_with("Alert the person."));
}

#[tokio::test]
async fn a_builtin_check_reports_count_state_and_deadline_once_without_a_model_turn() {
    use lina_core::goals::{self, NewTodo, OpenedBy};
    use lina_core::permissions::decision;
    use lina_core::scheduler::{BuiltinCheck, Direction, TargetKind};

    let (_db, s) = store("tick_builtin_checks").await;
    let now = instant("2030-01-01T00:00:00Z");
    let due = instant("2030-01-01T01:00:00Z");

    let (goal_id, todo_overdue, todo_today) = s
        .scoped(&alpha(), async |tx| {
            let agent = alpha();
            let conv = Uuid::new_v4();
            tx.execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES ($1, 'alpha', 'goal', 'Goal.')",
                &[&conv],
            )
            .await?;
            let g = goals::goal_open(tx, &agent, conv, "Ship v1", "Finish release", None, None).await?;
            let t1 = goals::todo_open(
                tx,
                &agent,
                NewTodo {
                    goal: Some(g),
                    task: None,
                    what: "Fix blocker",
                    why: "Needed",
                    recommend: "Fix",
                    material: "",
                    once_key: None,
                    options: &[],
                    due: Some(chrono::NaiveDate::from_ymd_opt(2029, 12, 30).unwrap()),
                    judgement: false,
                    held: false,
                    opened_by: OpenedBy::Agent,
                },
            )
            .await?
            .unwrap();
            let t2 = goals::todo_open(
                tx,
                &agent,
                NewTodo {
                    goal: Some(g),
                    task: None,
                    what: "Tag release",
                    why: "Ship",
                    recommend: "Tag",
                    material: "",
                    once_key: None,
                    options: &[],
                    due: Some(chrono::NaiveDate::from_ymd_opt(2030, 1, 1).unwrap()),
                    judgement: false,
                    held: false,
                    opened_by: OpenedBy::Agent,
                },
            )
            .await?
            .unwrap();
            Ok((g, t1, t2))
        })
        .await
        .unwrap();

    // Refuse incompatible combinations and invalid targets.
    assert!(matches!(
        cron::set(
            &s,
            &alpha(),
            "bad-script",
            RoutineChange {
                cron: Some("0 * * * *"),
                zone: Some("UTC"),
                check_script: Some("check.sh"),
                builtin_check: Some(Some(BuiltinCheck::Count)),
                ..Default::default()
            },
            now,
        )
        .await
        .unwrap(),
        Err(RoutineError::BuiltinCheckFields)
    ));
    assert!(matches!(
        cron::set(
            &s,
            &alpha(),
            "bad-cond",
            RoutineChange {
                cron: Some("0 * * * *"),
                zone: Some("UTC"),
                condition: Some("count > 0"),
                builtin_check: Some(Some(BuiltinCheck::Count)),
                ..Default::default()
            },
            now,
        )
        .await
        .unwrap(),
        Err(RoutineError::BuiltinCheckFields)
    ));
    assert!(matches!(
        cron::set(
            &s,
            &alpha(),
            "bad-mon",
            RoutineChange {
                builtin_check: Some(Some(BuiltinCheck::Count)),
                ..structured_monitor("0 * * * *", "UTC", now + TimeDelta::days(2))
            },
            now,
        )
        .await
        .unwrap(),
        Err(RoutineError::KindChange)
    ));
    assert!(matches!(
        cron::set(
            &s,
            &alpha(),
            "bad-fu",
            RoutineChange {
                builtin_check: Some(Some(BuiltinCheck::Count)),
                ..follow_up_change(due, "UTC", "Later.", None)
            },
            now,
        )
        .await
        .unwrap(),
        Err(RoutineError::FollowUpFields)
    ));
    assert!(matches!(
        cron::set(
            &s,
            &alpha(),
            "bad-target",
            RoutineChange {
                cron: Some("0 * * * *"),
                zone: Some("UTC"),
                builtin_check: Some(Some(BuiltinCheck::State {
                    target_kind: TargetKind::Goal,
                    target_id: Uuid::new_v4(),
                })),
                ..Default::default()
            },
            now,
        )
        .await
        .unwrap(),
        Err(RoutineError::BuiltinCheckTarget)
    ));
    assert!(matches!(
        cron::set(
            &s,
            &alpha(),
            "bad-deadline",
            RoutineChange {
                cron: Some("0 * * * *"),
                zone: Some("UTC"),
                builtin_check: Some(Some(BuiltinCheck::Deadline {
                    target_kind: Some(TargetKind::Todo),
                    target_id: None,
                })),
                ..Default::default()
            },
            now,
        )
        .await
        .unwrap(),
        Err(RoutineError::BuiltinCheckInvalid)
    ));
    let _ = Direction::Above;

    let count_id = set(
        &s,
        "count-check",
        RoutineChange {
            cron: Some("0 * * * *"),
            zone: Some("UTC"),
            builtin_check: Some(Some(BuiltinCheck::Count)),
            ..Default::default()
        },
        now,
    )
    .await;
    let state_id = set(
        &s,
        "state-check",
        RoutineChange {
            cron: Some("0 * * * *"),
            zone: Some("UTC"),
            builtin_check: Some(Some(BuiltinCheck::State {
                target_kind: TargetKind::Goal,
                target_id: goal_id.0,
            })),
            ..Default::default()
        },
        now,
    )
    .await;
    let deadline_id = set(
        &s,
        "deadline-check",
        RoutineChange {
            cron: Some("0 * * * *"),
            zone: Some("UTC"),
            builtin_check: Some(Some(BuiltinCheck::Deadline {
                target_kind: Some(TargetKind::Todo),
                target_id: Some(todo_today.0),
            })),
            ..Default::default()
        },
        now,
    )
    .await;
    let next_due_id = set(
        &s,
        "next-deadline",
        RoutineChange {
            cron: Some("0 * * * *"),
            zone: Some("UTC"),
            builtin_check: Some(Some(BuiltinCheck::Deadline {
                target_kind: None,
                target_id: None,
            })),
            ..Default::default()
        },
        now,
    )
    .await;
    let paused_id = set(
        &s,
        "paused-check",
        RoutineChange {
            cron: Some("0 * * * *"),
            zone: Some("UTC"),
            on: Some(false),
            builtin_check: Some(Some(BuiltinCheck::Count)),
            ..Default::default()
        },
        now,
    )
    .await;

    // Turn notifications off to confirm reports go through the same outgoing record and respect the switch.
    shared(&s, async |tx| {
        lina_core::outgoing::write_notifications_enabled(tx, false, &json!({"by": "test"}), now)
            .await
            .unwrap();
        Ok(())
    })
    .await;

    // Race two ticks at the due time; zero model turns or scripts should launch.
    let (a, b) = tokio::join!(tick(&s, due), tick(&s, due));
    assert!(a.turns.is_empty() && b.turns.is_empty());
    assert!(a.checks.is_empty() && b.checks.is_empty());

    // Simulate a restart with a fresh store connection at the same slot.
    let restarted = Store::connect(&_db.app_dsn(), 4).await.unwrap();
    let c = tick(&restarted, due).await;
    assert!(c.turns.is_empty() && c.checks.is_empty());

    let fire_rows = query(
        &restarted,
        "SELECT routine_id, dispatch, outcome, reason, turn_id, check_id FROM public.fires ORDER BY routine_id",
        &[],
    )
    .await;
    assert_eq!(fire_rows.len(), 4);
    for row in &fire_rows {
        let rid: Uuid = row.get(0);
        assert_ne!(rid, paused_id.0);
        assert_eq!(row.get::<_, String>(1), "reported");
        assert_eq!(row.get::<_, String>(2), "reported");
        assert_eq!(row.get::<_, Option<String>>(3), None);
        assert_eq!(row.get::<_, Option<Uuid>>(4), None);
        assert_eq!(row.get::<_, Option<Uuid>>(5), None);
    }

    let notices: Vec<String> = scol1(
        &restarted,
        "alpha",
        "SELECT sentence FROM talk.notices WHERE kind = 'word' ORDER BY sentence",
        &[],
    )
    .await;
    assert_eq!(
        notices,
        vec![
            "count-check: 2 open to-dos.",
            "deadline-check: todo 'Tag release' is due today (2030-01-01).",
            "next-deadline: next deadline is todo 'Fix blocker' due 2029-12-30 (1 overdue).",
            "state-check: goal 'Ship v1' is open.",
        ]
    );

    let outgoing = query(
        &restarted,
        "SELECT kind, purpose, class, once_key FROM public.outgoing WHERE once_key LIKE 'routine-report:%' ORDER BY once_key",
        &[],
    )
    .await;
    assert_eq!(outgoing.len(), 4);
    for row in &outgoing {
        assert_eq!(row.get::<_, String>(0), "report");
        assert_eq!(row.get::<_, String>(1), "answer");
        assert_eq!(row.get::<_, String>(2), "later");
        assert!(row.get::<_, String>(3).starts_with("routine-report:"));
    }
    let dispatch = shared(&restarted, async |tx| {
        lina_core::outgoing::dispatch_due(tx, due, "UTC").await
    })
    .await;
    assert!(dispatch.released.is_empty(), "{dispatch:?}");
    let silenced = query(
        &restarted,
        "SELECT count(*) FROM public.outgoing WHERE once_key LIKE 'routine-report:%' AND state = 'dropped'",
        &[],
    )
    .await[0]
        .get::<_, i64>(0);
    assert_eq!(silenced, 4);

    let core_msgs: i64 = sq1(
        &restarted,
        "alpha",
        "SELECT count(*) FROM talk.messages WHERE source = 'core' AND role = 'assistant' AND turn_id IS NULL",
        &[],
    )
    .await;
    assert_eq!(core_msgs, 4);

    // Nothing on the approval floor was touched: still only the 2 seeded open todos and 0 acts.
    assert_eq!(
        q1::<i64>(
            &restarted,
            "SELECT count(*) FROM goals.todos WHERE state = 'open'",
            &[]
        )
        .await,
        2
    );
    assert_eq!(
        q1::<i64>(&restarted, "SELECT count(*) FROM goals.acts", &[]).await,
        0
    );

    // Undo creation decision pauses the built-in check cleanly.
    let dec: i64 = q1(
        &restarted,
        "SELECT decision_id FROM permissions.decisions WHERE kind = 'routine' AND (undo->>'routine')::uuid = $1",
        &[&count_id.0],
    )
    .await;
    decision::undo(&restarted, &std::env::temp_dir(), dec)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        q1::<String>(
            &restarted,
            "SELECT state FROM public.routines WHERE routine_id = $1",
            &[&count_id.0]
        )
        .await,
        "off"
    );
    // Closing a targeted deadline item reports its closed state instead of calling it overdue.
    set(
        &s,
        "closed-deadline-check",
        RoutineChange {
            cron: Some("0 * * * *"),
            zone: Some("UTC"),
            builtin_check: Some(Some(BuiltinCheck::Deadline {
                target_kind: Some(TargetKind::Todo),
                target_id: Some(todo_overdue.0),
            })),
            ..Default::default()
        },
        due,
    )
    .await;
    shared(&restarted, async |tx| {
        goals::todo_close(
            tx,
            todo_overdue,
            Some("done"),
            lina_core::goals::EndedBy::Person,
            None,
        )
        .await
    })
    .await;
    let later = due + TimeDelta::hours(1);
    assert!(tick(&restarted, later).await.turns.is_empty());
    let closed_line: String = sq1(
        &restarted,
        "alpha",
        "SELECT sentence FROM talk.notices WHERE sentence LIKE 'closed-deadline-check:%'",
        &[],
    )
    .await;
    assert_eq!(
        closed_line,
        "closed-deadline-check: todo 'Fix blocker' is done (was due 2029-12-30)."
    );

    let _ = (state_id, deadline_id, next_due_id);
}

#[tokio::test]
async fn with_gateway_unavailable_builtin_reports_once_and_model_routine_is_missed_with_cause() {
    use lina_core::scheduler::BuiltinCheck;

    let (db, s) = store("tick_gateway_outage").await;
    let set_at = DateTime::<Utc>::from(SystemTime::now()) - TimeDelta::days(3 * 366);
    set(
        &s,
        "count-check",
        RoutineChange {
            cron: Some("0 0 1 1 *"),
            zone: Some("UTC"),
            builtin_check: Some(Some(BuiltinCheck::Count)),
            ..Default::default()
        },
        set_at,
    )
    .await;
    let frames = json!([{
        "type": "settled",
        "says": 1,
        "outcome": "failed",
        "error": {"message": "connection refused", "model_call": false}
    }]);
    let prompt = format!("send:{frames}");
    let model_routine = set(
        &s,
        "morning",
        RoutineChange {
            cron: Some("0 0 1 1 *"),
            zone: Some("UTC"),
            prompt: Some(&prompt),
            ..Default::default()
        },
        set_at,
    )
    .await;
    let conv: Uuid = q1(
        &s,
        "SELECT conversation_id FROM public.routines WHERE routine_id = $1",
        &[&model_routine.0],
    )
    .await;

    let engine_dir = temp_dir("tick-outage-engine");
    let engine = stand_in_engine(&engine_dir);
    let m = Magpie::start(Vec::new());
    let core = Core::start_with_args(&db, &m, &["--engine", engine.to_str().unwrap()]);
    until("both routines settled", async || {
        let count_ok = q1::<i64>(
            &s,
            "SELECT count(*) FROM public.fires WHERE outcome = 'reported'",
            &[],
        )
        .await
            == 1;
        let missed_ok = turns(&s, conv).await.iter().any(|(_, st)| st == "failed");
        count_ok && missed_ok
    })
    .await;

    let listed = get_json(&core, "/agents/alpha/automations").await;
    let automations = listed["automations"].as_array().unwrap();
    let count_auto = automations
        .iter()
        .find(|a| a["name"] == "count-check")
        .unwrap();
    assert_eq!(count_auto["fires"][0]["outcome"], "reported");
    assert!(count_auto["fires"][0].get("turn").is_none());
    assert!(count_auto["fires"][0].get("reason").is_none());
    let morning_auto = automations.iter().find(|a| a["name"] == "morning").unwrap();
    assert_eq!(morning_auto["fires"][0]["outcome"], "failed");
    assert_eq!(
        morning_auto["fires"][0]["reason"],
        "Missed: model gateway unavailable."
    );

    let notices = get_json(&core, "/notices").await;
    let sentences: Vec<&str> = notices["notices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["sentence"].as_str().unwrap())
        .collect();
    assert!(
        sentences.contains(&"count-check: 0 open to-dos."),
        "{sentences:?}"
    );
    assert!(
        sentences.contains(&"Missed routine 'morning': model gateway unavailable."),
        "{sentences:?}"
    );
    assert!(m.requests().is_empty());

    // Restart against the same database: neither routine reports a second time.
    drop(core);
    let _core = Core::start_with_args(&db, &m, &["--engine", engine.to_str().unwrap()]);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        q1::<i64>(&s, "SELECT count(*) FROM public.fires", &[]).await,
        2
    );
    assert_eq!(
        sq1::<i64>(&s, "alpha", "SELECT count(*) FROM talk.notices", &[]).await,
        2
    );
    assert_eq!(
        q1::<i64>(&s, "SELECT count(*) FROM public.outgoing", &[]).await,
        2
    );
    assert_eq!(
        sq1::<i64>(
            &s,
            "alpha",
            "SELECT count(*) FROM talk.messages WHERE source = 'core' AND turn_id IS NULL",
            &[]
        )
        .await,
        1
    );
    assert!(m.requests().is_empty());
}

#[tokio::test]
async fn a_monitor_checks_all_directions_rejects_incomplete_requests_and_preserves_jobs() {
    use lina_core::scheduler::{Direction, jobs_due};

    let (db, s) = store("tick_monitor_directions").await;
    let now = instant("2030-01-01T00:00:00Z");
    let deadline = instant("2030-01-02T00:00:00Z");
    let agent = alpha();

    for (dir, below, equal, above) in [
        (Direction::Above, false, false, true),
        (Direction::Below, true, false, false),
        (Direction::AtLeast, false, true, true),
        (Direction::AtMost, true, true, false),
    ] {
        assert_eq!(dir.crossed(9.5, 10.0), below, "{dir:?} below");
        assert_eq!(dir.crossed(10.0, 10.0), equal, "{dir:?} equal");
        assert_eq!(dir.crossed(10.5, 10.0), above, "{dir:?} above");
    }

    let missing_reason = RoutineChange {
        reason: None,
        ..structured_monitor("0 * * * *", "UTC", deadline)
    };
    assert!(matches!(
        cron::set(&s, &agent, "bad-reason", missing_reason, now)
            .await
            .unwrap(),
        Err(RoutineError::MonitorIncomplete)
    ));
    let missing_direction = RoutineChange {
        direction: None,
        ..structured_monitor("0 * * * *", "UTC", deadline)
    };
    assert!(matches!(
        cron::set(&s, &agent, "bad-dir", missing_direction, now)
            .await
            .unwrap(),
        Err(RoutineError::MonitorIncomplete)
    ));
    for (name, bad) in [
        (
            "blank-reason",
            RoutineChange {
                reason: Some("   "),
                ..structured_monitor("0 * * * *", "UTC", deadline)
            },
        ),
        (
            "blank-measure",
            RoutineChange {
                measure: Some(" "),
                ..structured_monitor("0 * * * *", "UTC", deadline)
            },
        ),
        (
            "blank-unit",
            RoutineChange {
                unit: Some("\t"),
                ..structured_monitor("0 * * * *", "UTC", deadline)
            },
        ),
        (
            "legacy-condition",
            RoutineChange {
                condition: Some("stock < 10"),
                ..structured_monitor("0 * * * *", "UTC", deadline)
            },
        ),
    ] {
        assert!(
            matches!(
                cron::set(&s, &agent, name, bad, now).await.unwrap(),
                Err(RoutineError::Condition)
            ),
            "{name} should fail with Condition"
        );
    }
    for thr in [f64::INFINITY, f64::NEG_INFINITY] {
        let bad = RoutineChange {
            threshold: Some(thr),
            ..structured_monitor("0 * * * *", "UTC", deadline)
        };
        assert!(matches!(
            cron::set(&s, &agent, "bad-inf", bad, now).await.unwrap(),
            Err(RoutineError::InvalidThreshold)
        ));
    }

    // Refuse incomplete monitor request through the routine_set tool before queuing 2030 turns.
    let model = Magpie::start(vec![
        call_id(
            "bad-mon",
            "routine_set",
            json!({"name": "tool-incomplete", "kind": "monitor", "cron": "0 * * * *", "zone": "UTC"}),
        ),
        text("Refused."),
    ]);
    let core = Core::start(&db, &model);
    talk(&core, "Watch something without details.").await;
    let tool_err: String = sq1(
        &s,
        "alpha",
        "SELECT content FROM talk.messages WHERE role = 'tool' AND tool_call_id = 'bad-mon'",
        &[],
    )
    .await;
    assert!(tool_err.contains("error"), "{tool_err}");
    assert_eq!(
        q1::<i64>(
            &s,
            "SELECT count(*) FROM public.routines WHERE name = 'tool-incomplete'",
            &[]
        )
        .await,
        0
    );
    drop(core);

    let ordinary = set(&s, "daily-digest", new("0 * * * *", "UTC"), now).await;
    let mon = set(
        &s,
        "temp-watch",
        RoutineChange {
            reason: Some("Overheat alert"),
            measure: Some("cpu_temp"),
            direction: Some(Direction::AtLeast),
            threshold: Some(85.0),
            unit: Some("C"),
            ..structured_monitor("0 * * * *", "UTC", deadline)
        },
        now,
    )
    .await;

    let jobs_before: i64 = q1(
        &s,
        "SELECT count(*) FROM public.routines WHERE job IS NOT NULL",
        &[],
    )
    .await;
    let due_jobs = shared(&s, async |tx| {
        jobs_due(tx, now + TimeDelta::days(365)).await
    })
    .await;
    assert_eq!(jobs_before, 2);
    assert_eq!(due_jobs.len(), 2);

    let fired = tick(&s, instant("2030-01-01T01:00:00Z")).await.turns;
    assert_eq!(fired.len(), 2);
    assert!(fired.iter().any(|t| t.content.ends_with(PROMPT)));
    assert!(
        fired
            .iter()
            .any(|t| t.content.contains("cpu_temp at_least 85 C"))
    );
    assert_eq!(fires(&s).await[&ordinary.0].len(), 1);
    assert_eq!(fires(&s).await[&mon.0].len(), 1);
}

#[tokio::test]
async fn a_monitor_crosses_once_across_race_and_restart_and_blocks_unverified_crossings() {
    use lina_core::scheduler::{ReadingOutcome, record_reading, routine_run};

    // 1. No evidence (no note, no prior tool call) cannot cross.
    {
        let (db, s) = store("tick_monitor_no_ev").await;
        let now = DateTime::<Utc>::from(SystemTime::now()) - TimeDelta::hours(2);
        let deadline = DateTime::<Utc>::from(SystemTime::now()) + TimeDelta::hours(24);
        let id = set(
            &s,
            "no-ev",
            structured_monitor("0 * * * *", "UTC", deadline),
            now,
        )
        .await;
        let conv: Uuid = q1(
            &s,
            "SELECT conversation_id FROM public.routines WHERE routine_id = $1",
            &[&id.0],
        )
        .await;
        let model = Magpie::start(vec![
            call_id("bare", "monitor_report_reading", json!({"value": 5.0})),
            text("Done."),
        ]);
        let core = Core::start(&db, &model);
        wait_fire_complete(&s, conv).await;
        let tool_res: String = sq1(
            &s,
            "alpha",
            "SELECT content FROM talk.messages WHERE role = 'tool' AND tool_call_id = 'bare'",
            &[],
        )
        .await;
        assert!(tool_res.contains("error"), "{tool_res}");
        assert_eq!(
            q1::<String>(
                &s,
                "SELECT state FROM public.routines WHERE routine_id = $1",
                &[&id.0]
            )
            .await,
            "watching"
        );
        let listed = get_json(&core, "/agents/alpha/automations").await;
        assert!(
            listed["automations"][0]["fires"][0]
                .get("reading")
                .is_none()
        );
        assert_eq!(
            sq1::<i64>(
                &s,
                "alpha",
                "SELECT count(*) FROM talk.messages WHERE native #>> '{ref,kind}' = 'monitor'",
                &[]
            )
            .await,
            0
        );
    }

    // 2. A failed read in the same turn cannot be presented as a crossing.
    {
        let (db, s) = store("tick_monitor_failed_read").await;
        let now = DateTime::<Utc>::from(SystemTime::now()) - TimeDelta::hours(2);
        let deadline = DateTime::<Utc>::from(SystemTime::now()) + TimeDelta::hours(24);
        let id = set(
            &s,
            "failed-read",
            structured_monitor("0 * * * *", "UTC", deadline),
            now,
        )
        .await;
        let conv: Uuid = q1(
            &s,
            "SELECT conversation_id FROM public.routines WHERE routine_id = $1",
            &[&id.0],
        )
        .await;
        let model = Magpie::start(vec![
            call_id("bad-read", "read", json!({"path": "missing-source.txt"})),
            call_id(
                "report",
                "monitor_report_reading",
                json!({"value": 5.0, "note": "guessed low"}),
            ),
            text("Done."),
        ]);
        let core = Core::start(&db, &model);
        wait_fire_complete(&s, conv).await;
        let tool_res: String = sq1(
            &s,
            "alpha",
            "SELECT content FROM talk.messages WHERE role = 'tool' AND tool_call_id = 'report'",
            &[],
        )
        .await;
        assert!(tool_res.contains("error"), "{tool_res}");
        let listed = get_json(&core, "/agents/alpha/automations").await;
        let mon = &listed["automations"][0];
        assert_eq!(mon["state"], "watching");
        assert_eq!(mon["fires"][0]["outcome"], "failed");
        assert_eq!(mon["fires"][0]["reason"], "The read call failed.");
        assert!(mon["fires"][0].get("reading").is_none());
        assert_eq!(
            sq1::<i64>(
                &s,
                "alpha",
                "SELECT count(*) FROM talk.messages WHERE native #>> '{ref,kind}' = 'monitor'",
                &[]
            )
            .await,
            0
        );
    }

    // 3. Successful tool read allows crossing without note; failure after crossing is refused; restart keeps one card.
    {
        let (db, s) = store("tick_monitor_ev_restart").await;
        let now = DateTime::<Utc>::from(SystemTime::now()) - TimeDelta::hours(2);
        let deadline = DateTime::<Utc>::from(SystemTime::now()) + TimeDelta::hours(24);
        let id = set(
            &s,
            "stock-evidence",
            structured_monitor("0 * * * *", "UTC", deadline),
            now,
        )
        .await;
        let conv: Uuid = q1(
            &s,
            "SELECT conversation_id FROM public.routines WHERE routine_id = $1",
            &[&id.0],
        )
        .await;
        let model = Magpie::start(vec![
            call_id("ok-read", "work_list", json!({})),
            call_id("cross", "monitor_report_reading", json!({"value": 5.0})),
            call_id(
                "fail-after",
                "routine_report_failure",
                json!({"reason": "late failure"}),
            ),
            text("Crossed."),
        ]);
        let core = Core::start(&db, &model);
        wait_fire_complete(&s, conv).await;
        let fail_res: String = sq1(
            &s,
            "alpha",
            "SELECT content FROM talk.messages WHERE role = 'tool' AND tool_call_id = 'fail-after'",
            &[],
        )
        .await;
        assert!(fail_res.contains("error"), "{fail_res}");
        drop(core);

        let core = Core::start(&db, &Magpie::start(Vec::new()));
        assert!(
            tick(
                &s,
                DateTime::<Utc>::from(SystemTime::now()) + TimeDelta::hours(2)
            )
            .await
            .turns
            .is_empty()
        );
        let listed = get_json(&core, "/agents/alpha/automations").await;
        let mon = listed["automations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == id.0.to_string())
            .unwrap();
        assert_eq!(mon["state"], "crossed");
        assert!(mon["next_run"].is_null());
        assert_eq!(mon["crossed_value"], 5.0);
        assert!(mon["crossed_at"].is_i64());
        assert!(mon["fires"][0].get("outcome").is_none());
        assert_eq!(mon["fires"][0]["reading"], 5.0);
        assert_eq!(mon["fires"][0]["crossed"], true);

        let msgs = history(&core, "/agents/alpha/talk").await;
        let cards: Vec<_> = msgs
            .iter()
            .filter(|m| m["ref"]["kind"] == "monitor" && m["ref"]["id"] == id.0.to_string())
            .collect();
        assert_eq!(cards.len(), 1, "{msgs:?}");
        assert_eq!(cards[0]["ref"]["title"], "stock-evidence");
    }

    // 4. Two concurrent crossing readings produce exactly one crossing transition and one card.
    {
        let (_db, s) = store("tick_monitor_race_cross").await;
        let now = instant("2030-01-01T00:00:00Z");
        let deadline = instant("2030-01-03T00:00:00Z");
        let id = set(
            &s,
            "race-cross",
            structured_monitor("0 * * * *", "UTC", deadline),
            now,
        )
        .await;
        let first_at = instant("2030-01-01T01:00:00Z");
        let t1 = tick(&s, first_at).await.turns.pop().unwrap();
        let manual_turn = Uuid::new_v4();
        let manual_at = first_at + TimeDelta::minutes(20);
        let manual_conv = s
            .scoped(&alpha(), async |tx| {
                let (conv, _) = routine_run(tx, &alpha(), id, manual_turn, manual_at)
                    .await?
                    .expect("manual monitor run started");
                Ok(conv)
            })
            .await
            .unwrap();
        let agent = alpha();
        let (r1, r2) = tokio::join!(
            s.scoped(&agent, async |tx| {
                record_reading(
                    tx,
                    &agent,
                    t1.conversation,
                    t1.id,
                    8.0,
                    Some("first"),
                    manual_at,
                )
                .await
            }),
            s.scoped(&agent, async |tx| {
                record_reading(
                    tx,
                    &agent,
                    manual_conv,
                    manual_turn,
                    6.0,
                    Some("second"),
                    manual_at,
                )
                .await
            }),
        );
        let results = [r1.unwrap(), r2.unwrap()];
        let crossed_count = results
            .iter()
            .filter(|r| {
                matches!(
                    r,
                    ReadingOutcome::Crossed {
                        card_written: true,
                        ..
                    }
                )
            })
            .count();
        let dup_count = results
            .iter()
            .filter(|r| matches!(r, ReadingOutcome::AlreadyCrossed))
            .count();
        assert_eq!((crossed_count, dup_count), (1, 1), "{results:?}");
        assert_eq!(
            q1::<String>(
                &s,
                "SELECT state FROM public.routines WHERE routine_id = $1",
                &[&id.0]
            )
            .await,
            "crossed"
        );
        assert_eq!(
            q1::<i64>(
                &s,
                "SELECT count(*) FROM public.fires WHERE routine_id = $1 AND reading_crossed = true",
                &[&id.0]
            )
            .await,
            1
        );
        assert_eq!(
            sq1::<i64>(
                &s,
                "alpha",
                "SELECT count(*) FROM talk.messages WHERE native #>> '{ref,kind}' = 'monitor' AND native #>> '{ref,id}' = $1",
                &[&id.0.to_string()]
            )
            .await,
            1
        );
    }
}

#[tokio::test]
async fn an_expired_monitor_shows_no_new_run_and_cannot_be_resurrected_before_tick() {
    let (db, s) = store("tick_monitor_expire_list").await;
    let now = instant("2030-01-01T00:00:00Z");
    let deadline = instant("2030-01-01T01:30:00Z");
    let id = set(
        &s,
        "short-watch",
        structured_monitor("0 * * * *", "UTC", deadline),
        now,
    )
    .await;

    assert_eq!(
        tick(&s, instant("2030-01-01T01:00:00Z")).await.turns.len(),
        1
    );
    let extend = RoutineChange {
        deadline: Some(instant("2030-01-02T00:00:00Z")),
        ..Default::default()
    };
    assert!(matches!(
        cron::set(&s, &alpha(), "short-watch", extend, deadline)
            .await
            .unwrap(),
        Err(RoutineError::Closed)
    ));

    assert!(
        tick(&s, instant("2030-01-01T02:00:00Z"))
            .await
            .turns
            .is_empty()
    );
    let core = Core::start(&db, &Magpie::start(Vec::new()));
    let listed = get_json(&core, "/agents/alpha/automations").await;
    let mon = listed["automations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == id.0.to_string())
        .unwrap();
    assert_eq!(mon["state"], "ended");
    assert!(mon["next_run"].is_null());
    assert_eq!(mon["fires"].as_array().unwrap().len(), 1);
    assert!(
        history(&core, "/agents/alpha/talk")
            .await
            .iter()
            .all(|m| m["ref"]["kind"] != "monitor")
    );
}

#[tokio::test]
async fn lookup_promise_and_recurring_check_scope_and_occurrence_resume() {
    use lina_core::goals::ledger::{self, LedgerState, NewOwnerRequest};
    use lina_core::scheduler::RoutineKind;

    let (_db, s) = store("tick_promise_scope").await;
    let now = instant("2030-01-01T00:00:00Z");

    // 1. One-time status lookup closes with its direct answer and leaves no routine row.
    let lookup_id = s
        .scoped(&alpha(), async |tx| {
            let entry = ledger::record_owner_request(
                tx,
                NewOwnerRequest {
                    request_key: "lookup:status:1",
                    agent: &alpha(),
                    intake_decision_id: None,
                    conversation_id: None,
                    turn_id: None,
                    owner_message_id: None,
                    summary: "Check current build status",
                    next_action: "read status",
                },
            )
            .await?;
            ledger::record_direct_answer(tx, entry.ledger_id, None, "Build is green.", None, true)
                .await?;
            Ok(entry.ledger_id)
        })
        .await
        .unwrap();
    let lookup = s
        .scoped(&alpha(), async |tx| {
            ledger::get_owner_request(tx, lookup_id).await
        })
        .await
        .unwrap()
        .expect("lookup entry exists");
    assert_eq!(lookup.state, LedgerState::Done);
    assert_eq!(
        q1::<i64>(
            &s,
            "SELECT count(*) FROM public.routines WHERE job IS NULL",
            &[]
        )
        .await,
        0
    );

    // 2. Promise (follow_up) and recurring check (routine) survive conversation and restart.
    let promise_id = set(
        &s,
        "collect-vendor-dec",
        RoutineChange {
            kind: Some(RoutineKind::FollowUp),
            zone: Some("UTC"),
            prompt: Some("Collect December vendor quote."),
            at: Some(instant("2030-01-01T10:00:00Z")),
            occurrence_key: Some("vendor-quote:2026-12"),
            ..Default::default()
        },
        now,
    )
    .await;
    let recurring_jan = set(
        &s,
        "monthly-audit-jan",
        RoutineChange {
            cron: Some("0 9 1 * *"),
            zone: Some("UTC"),
            prompt: Some("Run January audit."),
            occurrence_key: Some("audit:2027-01"),
            ..Default::default()
        },
        now,
    )
    .await;

    // Repeating the same request for the same occurrence (even with a different name) resumes existing work.
    let resumed_promise = set(
        &s,
        "collect-vendor-dec-retry",
        RoutineChange {
            kind: Some(RoutineKind::FollowUp),
            zone: Some("UTC"),
            prompt: Some("Collect December vendor quote again."),
            at: Some(instant("2030-01-01T12:00:00Z")),
            occurrence_key: Some("vendor-quote:2026-12"),
            ..Default::default()
        },
        now,
    )
    .await;
    assert_eq!(resumed_promise, promise_id);
    // Due time was NOT overwritten by the repeated request.
    let due: SystemTime = q1(
        &s,
        "SELECT next_due FROM public.routines WHERE routine_id = $1",
        &[&promise_id.0],
    )
    .await;
    assert_eq!(DateTime::<Utc>::from(due), instant("2030-01-01T10:00:00Z"));

    // Distinct period and explicitly separate assignment stay independent.
    let recurring_feb = set(
        &s,
        "monthly-audit-feb",
        RoutineChange {
            cron: Some("0 9 1 * *"),
            zone: Some("UTC"),
            prompt: Some("Run February audit."),
            occurrence_key: Some("audit:2027-02"),
            ..Default::default()
        },
        now,
    )
    .await;
    let separate_promise = set(
        &s,
        "collect-vendor-dec-separate",
        RoutineChange {
            kind: Some(RoutineKind::FollowUp),
            zone: Some("UTC"),
            prompt: Some("Separate assignment for second vendor."),
            at: Some(instant("2030-01-01T10:00:00Z")),
            occurrence_key: Some("vendor-quote:2026-12:vendor-b"),
            ..Default::default()
        },
        now,
    )
    .await;
    assert_ne!(recurring_jan, recurring_feb);
    assert_ne!(promise_id, separate_promise);

    // Repeating an already-settled occurrence still returns the existing record without duplicating.
    // All four entries (two promises + two monthly routines due 2030-01-01 09:00) fire once.
    assert_eq!(
        tick(&s, instant("2030-01-01T10:00:00Z")).await.turns.len(),
        4
    );
    let after_fire = set(
        &s,
        "collect-vendor-dec-late",
        RoutineChange {
            kind: Some(RoutineKind::FollowUp),
            zone: Some("UTC"),
            prompt: Some("Collect December vendor quote."),
            at: Some(instant("2030-01-02T10:00:00Z")),
            occurrence_key: Some("vendor-quote:2026-12"),
            ..Default::default()
        },
        instant("2030-01-01T11:00:00Z"),
    )
    .await;
    assert_eq!(after_fire, promise_id);
    assert_eq!(
        q1::<i64>(
            &s,
            "SELECT count(*) FROM public.routines WHERE job IS NULL",
            &[]
        )
        .await,
        4
    );

    // Assigning a different occurrence_key to an existing name is refused.
    let conflict = cron::set(
        &s,
        &alpha(),
        "monthly-audit-jan",
        RoutineChange {
            occurrence_key: Some("audit:2027-03"),
            ..Default::default()
        },
        now,
    )
    .await
    .unwrap();
    assert!(matches!(conflict, Err(RoutineError::OccurrenceConflict)));
}

#[tokio::test]
async fn disabled_notifications_and_two_unanswered_contacts_still_record_one_report_after_restart()
{
    use lina_core::application::affection;
    use lina_core::memory::bonds::{BondEventInput, EventKind, SourceOrigin};
    use lina_core::outgoing::{self, Kind as OutKind, NewOutgoing, NewRisk, Purpose};
    use lina_core::scheduler::BuiltinCheck;

    let (db, s) = store("tick_notify_off_report").await;
    db.world_on();
    let setup_at = instant("2030-01-01T08:00:00Z");
    let agreed = instant("2030-01-01T10:00:00Z");
    let day = chrono::NaiveDate::from_ymd_opt(2030, 1, 1).unwrap();

    // Disable global notifications, leave two social contacts unanswered, and queue alerts of every class.
    s.scoped(&alpha(), async |tx| {
        outgoing::write_notifications_enabled(
            tx,
            false,
            &serde_json::json!({"kind": "person"}),
            setup_at,
        )
        .await
        .expect("notifications disabled");
        for idx in [1, 2] {
            affection::apply(
                tx,
                &BondEventInput {
                    person_id: "owner".to_owned(),
                    kind: EventKind::NoAnswer,
                    source_origin: SourceOrigin::RecordFact,
                    episode_key: format!("social-unanswered-{idx}"),
                    observed_on: day,
                    occurred_at: setup_at + TimeDelta::minutes(idx),
                    message_id: None,
                    source_revision: None,
                    goal_id: None,
                    taste_id: None,
                    turn_id: None,
                    about_phrase: None,
                    expected_phrase: None,
                    agent_caused: false,
                    indirect: false,
                    strength_cap: None,
                },
            )
            .await
            .expect("no_answer recorded");
        }
        outgoing::record_risk(
            tx,
            NewRisk {
                agent: "alpha",
                purpose: Purpose::Answer,
                item_kind: Some("node"),
                item_id: Some("n1"),
                title: "Node down",
                body: "No heartbeat",
                attention: None,
                once_key: Some("risk:2215:n1"),
            },
            setup_at,
        )
        .await
        .expect("risk recorded");
        outgoing::record(
            tx,
            NewOutgoing {
                agent: "alpha",
                kind: OutKind::ReachOut,
                purpose: Some(Purpose::Answer),
                item_kind: Some("conversation"),
                item_id: Some("c1"),
                title: "Hello",
                body: "Checking in",
                attention: None,
                due_at: None,
                deliver_after: None,
                once_key: Some("reach_out:2215:1"),
                blocking: false,
                irreversible_loss_on_wait: false,
                monitor_exceeded: false,
                failed_or_stopped_run: false,
            },
            setup_at,
            "UTC",
        )
        .await
        .expect("reach_out recorded");
        Ok(())
    })
    .await
    .unwrap();

    let id = set(
        &s,
        "ten-am-report",
        RoutineChange {
            cron: Some("0 10 * * *"),
            zone: Some("UTC"),
            prompt: Some("10:00 report"),
            builtin_check: Some(Some(BuiltinCheck::Count)),
            promised_report_at: Some(agreed),
            ..Default::default()
        },
        setup_at,
    )
    .await;
    let conv: Uuid = q1(
        &s,
        "SELECT conversation_id FROM public.routines WHERE routine_id = $1",
        &[&id.0],
    )
    .await;

    // Restart before the agreed time.
    drop(s);
    let s = Store::connect(&db.app_dsn(), 4).await.unwrap();
    assert!(
        !shared(&s, async |tx| outgoing::read_notifications_enabled(tx)
            .await)
        .await
    );

    // Tick before agreed time emits nothing.
    assert!(
        tick(&s, agreed - TimeDelta::seconds(1))
            .await
            .turns
            .is_empty()
    );
    assert_eq!(
        sq1::<i64>(
            &s,
            "alpha",
            "SELECT count(*) FROM talk.messages WHERE conversation_id = $1",
            &[&conv.to_string()],
        )
        .await,
        0
    );

    // Race two ticks at the agreed time and sweep outgoing dispatch while notifications are off.
    assert_eq!(race(&s, agreed).await, 0); // builtin check writes directly without a model turn
    let batch = shared(&s, async |tx| {
        outgoing::dispatch_due(tx, agreed, "UTC").await
    })
    .await;
    assert!(batch.released.is_empty(), "{batch:?}");

    let msgs: Vec<String> = scol1(
        &s,
        "alpha",
        "SELECT content FROM talk.messages WHERE conversation_id = $1",
        &[&conv.to_string()],
    )
    .await;
    assert_eq!(msgs.len(), 1, "{msgs:?}");
    assert!(
        msgs[0].contains("ten-am-report: 0 open to-dos."),
        "{msgs:?}"
    );

    // Time alone never turns notifications back on.
    let month_later = agreed + TimeDelta::days(30);
    let batch = shared(&s, async |tx| {
        outgoing::dispatch_due(tx, month_later, "UTC").await
    })
    .await;
    assert!(batch.released.is_empty(), "{batch:?}");
    assert!(
        !shared(&s, async |tx| outgoing::read_notifications_enabled(tx)
            .await)
        .await
    );

    // Restart again and re-enable notifications: zero missed alerts or catch-up notifications.
    drop(s);
    let s = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let later = month_later + TimeDelta::hours(1);
    let reenabled_batch = shared(&s, async |tx| {
        outgoing::write_notifications_enabled(
            tx,
            true,
            &serde_json::json!({"kind": "person"}),
            later,
        )
        .await
        .expect("notifications re-enabled");
        outgoing::dispatch_due(tx, later, "UTC").await
    })
    .await;
    assert!(reenabled_batch.released.is_empty(), "{reenabled_batch:?}");
    assert!(
        shared(&s, async |tx| outgoing::released_since(
            tx, None, None, None, 100
        )
        .await)
        .await
        .is_empty()
    );
    assert_eq!(
        sq1::<i64>(
            &s,
            "alpha",
            "SELECT count(*) FROM talk.messages WHERE conversation_id = $1",
            &[&conv.to_string()],
        )
        .await,
        1
    );
}

#[tokio::test]
async fn volunteered_check_preserves_promised_report_time_across_interval_adjustment() {
    use lina_core::scheduler::{self, BuiltinCheck};

    let (_db, s) = store("tick_volunteered_promised").await;
    let now = instant("2030-01-01T09:00:00Z");
    let promised = instant("2030-01-01T10:00:00Z");

    let id = set(
        &s,
        "volunteered-check",
        RoutineChange {
            cron: Some("*/30 * * * *"),
            zone: Some("UTC"),
            prompt: Some("Volunteered count check"),
            builtin_check: Some(Some(BuiltinCheck::Count)),
            volunteered: Some(true),
            promised_report_at: Some(promised),
            ..Default::default()
        },
        now,
    )
    .await;
    let conv: Uuid = q1(
        &s,
        "SELECT conversation_id FROM public.routines WHERE routine_id = $1",
        &[&id.0],
    )
    .await;

    // Widen the check interval so next_due moves past promised_report_at (12:00 > 10:00).
    let adjusted = set(
        &s,
        "volunteered-check",
        RoutineChange {
            cron: Some("0 12 * * *"),
            ..Default::default()
        },
        now + TimeDelta::minutes(15),
    )
    .await;
    assert_eq!(adjusted, id);
    let auto = shared(&s, async |tx| scheduler::automation(tx, &alpha(), id).await)
        .await
        .expect("automation exists");
    assert!(auto.volunteered);
    assert_eq!(auto.promised_report_at, Some(promised.timestamp()));
    assert_eq!(
        auto.next_run,
        Some(instant("2030-01-01T12:00:00Z").timestamp())
    );

    // At 10:00 the promised report still fires once into the originating conversation while next_run stays 12:00.
    assert!(
        tick(&s, promised - TimeDelta::seconds(1))
            .await
            .turns
            .is_empty()
    );
    assert_eq!(race(&s, promised).await, 0);
    let msgs: Vec<String> = scol1(
        &s,
        "alpha",
        "SELECT content FROM talk.messages WHERE conversation_id = $1",
        &[&conv.to_string()],
    )
    .await;
    assert_eq!(msgs.len(), 1, "{msgs:?}");
    assert!(
        msgs[0].contains("volunteered-check: 0 open to-dos."),
        "{msgs:?}"
    );
    let after = shared(&s, async |tx| scheduler::automation(tx, &alpha(), id).await)
        .await
        .expect("automation exists");
    assert_eq!(after.promised_reported_at, Some(promised.timestamp()));
    assert_eq!(
        after.next_run,
        Some(instant("2030-01-01T12:00:00Z").timestamp())
    );
    // Replaying tick at 10:05 produces no second report.
    tick(&s, promised + TimeDelta::minutes(5)).await;
    assert_eq!(
        sq1::<i64>(
            &s,
            "alpha",
            "SELECT count(*) FROM talk.messages WHERE conversation_id = $1",
            &[&conv.to_string()],
        )
        .await,
        1
    );
}

#[tokio::test]
async fn external_wait_keeps_next_check_and_distinguishes_stop_fulfilled_and_unattainable() {
    use lina_core::scheduler::{self, EndOutcome, EndReason, EndRequest, RoutineKind};

    let (_db, s) = store("tick_end_reasons").await;
    let now = instant("2030-01-01T00:00:00Z");
    let due = instant("2030-01-01T09:00:00Z");

    let wait_id = set(
        &s,
        "wait-vendor",
        RoutineChange {
            kind: Some(RoutineKind::FollowUp),
            zone: Some("UTC"),
            prompt: Some("Wait for vendor"),
            at: Some(due),
            ..Default::default()
        },
        now,
    )
    .await;
    let stop_id = set(
        &s,
        "stop-me",
        RoutineChange {
            kind: Some(RoutineKind::FollowUp),
            zone: Some("UTC"),
            prompt: Some("User stops"),
            at: Some(due),
            ..Default::default()
        },
        now,
    )
    .await;
    let fulfilled_id = set(
        &s,
        "fulfill-me",
        RoutineChange {
            kind: Some(RoutineKind::FollowUp),
            zone: Some("UTC"),
            prompt: Some("Fulfilled check"),
            at: Some(due),
            ..Default::default()
        },
        now,
    )
    .await;
    let unatt_id = set(
        &s,
        "impossible-check",
        RoutineChange {
            kind: Some(RoutineKind::FollowUp),
            zone: Some("UTC"),
            prompt: Some("Fetch retired endpoint"),
            at: Some(due),
            ..Default::default()
        },
        now,
    )
    .await;
    let unatt_conv: Uuid = q1(
        &s,
        "SELECT conversation_id FROM public.routines WHERE routine_id = $1",
        &[&unatt_id.0],
    )
    .await;

    // External wait preserves state and next_due.
    let kept_due = shared(&s, async |tx| {
        scheduler::record_external_wait(tx, &alpha(), wait_id, Some("Waiting on partner reply"))
            .await
    })
    .await;
    assert_eq!(kept_due, Some(due));
    let wait_auto = shared(&s, async |tx| {
        scheduler::automation(tx, &alpha(), wait_id).await
    })
    .await
    .unwrap();
    assert_eq!(wait_auto.state, "waiting");
    assert_eq!(wait_auto.next_run, Some(due.timestamp()));
    assert_eq!(
        wait_auto.external_wait_reason.as_deref(),
        Some("Waiting on partner reply")
    );

    // Ending as unattainable without evidence or without alternatives is refused.
    for (ev, alts) in [("", &["Export CSV"][..]), ("Endpoint returns 410", &[][..])] {
        let err = s
            .scoped(&alpha(), async |tx| {
                scheduler::end_check(
                    tx,
                    &alpha(),
                    unatt_id,
                    EndRequest::Unattainable {
                        evidence: ev,
                        alternatives: alts,
                    },
                )
                .await
            })
            .await
            .unwrap();
        assert!(
            matches!(err, Err(RoutineError::UnattainableNeedsEvidence)),
            "{err:?}"
        );
    }
    assert_eq!(
        q1::<String>(
            &s,
            "SELECT state FROM public.routines WHERE routine_id = $1",
            &[&unatt_id.0],
        )
        .await,
        "waiting"
    );

    // Distinct terminal transitions: user_stopped, fulfilled, unattainable (with report in original thread).
    let stopped = s
        .scoped(&alpha(), async |tx| {
            scheduler::end_check(
                tx,
                &alpha(),
                stop_id,
                EndRequest::UserStop {
                    note: Some("Owner cancelled"),
                },
            )
            .await
        })
        .await
        .unwrap()
        .unwrap();
    let fulfilled = s
        .scoped(&alpha(), async |tx| {
            scheduler::end_check(
                tx,
                &alpha(),
                fulfilled_id,
                EndRequest::Fulfilled {
                    evidence: Some("Confirmed in portal"),
                },
            )
            .await
        })
        .await
        .unwrap()
        .unwrap();
    let unattainable = s
        .scoped(&alpha(), async |tx| {
            scheduler::end_check(
                tx,
                &alpha(),
                unatt_id,
                EndRequest::Unattainable {
                    evidence: "HTTP 410 Gone from API v1",
                    alternatives: &["Use API v2 export", "Request quarterly dump"],
                },
            )
            .await
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        stopped,
        EndOutcome::Ended {
            reason: EndReason::UserStopped,
            report_uid: None,
        }
    );
    assert_eq!(
        fulfilled,
        EndOutcome::Ended {
            reason: EndReason::Fulfilled,
            report_uid: None,
        }
    );
    let EndOutcome::Ended {
        reason: EndReason::Unattainable,
        report_uid: Some(uid),
    } = unattainable
    else {
        panic!("expected unattainable with report_uid");
    };
    let report_msgs: Vec<String> = scol1(
        &s,
        "alpha",
        "SELECT content FROM talk.messages WHERE conversation_id = $1 AND uid = $2",
        &[&unatt_conv.to_string(), &uid],
    )
    .await;
    assert_eq!(report_msgs.len(), 1);
    assert!(
        report_msgs[0].contains("HTTP 410 Gone from API v1")
            && report_msgs[0].contains("Use API v2 export"),
        "{report_msgs:?}"
    );
    let unatt_auto = shared(&s, async |tx| {
        scheduler::automation(tx, &alpha(), unatt_id).await
    })
    .await
    .unwrap();
    assert_eq!(unatt_auto.end_reason.as_deref(), Some("unattainable"));
    assert_eq!(unatt_auto.end_report_uid.as_deref(), Some(uid.as_str()));

    // None of the three ended rows fire when their due time arrives; the external-wait row still does.
    assert_eq!(tick(&s, due).await.turns.len(), 1);
}

#[tokio::test]
async fn closing_monthly_goal_keeps_routine_running_and_restart_after_disagreement_reports_once() {
    use lina_core::application::affection;
    use lina_core::goals;
    use lina_core::memory::bonds::{BondEventInput, EventKind, SourceOrigin};
    use lina_core::scheduler::{self, BuiltinCheck, EndOutcome, EndReason, EndRequest};

    let (db, s) = store("tick_monthly_disagreement").await;
    db.world_on();
    let start = instant("2030-01-01T00:00:00Z");
    let first_slot = instant("2030-01-01T09:00:00Z");
    let second_slot = instant("2030-02-01T09:00:00Z");

    let monthly_id = set(
        &s,
        "monthly-review",
        RoutineChange {
            cron: Some("0 9 1 * *"),
            zone: Some("UTC"),
            prompt: Some("Monthly review"),
            builtin_check: Some(Some(BuiltinCheck::Count)),
            stop_condition: Some("Owner closes account"),
            ..Default::default()
        },
        start,
    )
    .await;
    let no_cond_id = set(
        &s,
        "plain-routine",
        RoutineChange {
            cron: Some("0 10 1 * *"),
            zone: Some("UTC"),
            prompt: Some("Plain check"),
            ..Default::default()
        },
        start,
    )
    .await;
    let conv: Uuid = q1(
        &s,
        "SELECT conversation_id FROM public.routines WHERE routine_id = $1",
        &[&monthly_id.0],
    )
    .await;

    // Open and close a monthly goal in the same conversation: routine must stay 'on'.
    s.scoped(&alpha(), async |tx| {
        let g = goals::goal_open(tx, &alpha(), conv, "Jan report", "Close Jan", None, None).await?;
        goals::goal_done(tx, g, Some("Jan finished"), &[], &[]).await?;
        affection::apply(
            tx,
            &BondEventInput {
                person_id: "owner".to_owned(),
                kind: EventKind::RoughWords,
                source_origin: SourceOrigin::DeriverReading,
                episode_key: "disagreement-jan".to_owned(),
                observed_on: chrono::NaiveDate::from_ymd_opt(2030, 1, 1).unwrap(),
                occurred_at: start + TimeDelta::hours(1),
                message_id: None,
                source_revision: None,
                goal_id: None,
                taste_id: None,
                turn_id: None,
                about_phrase: Some("jan review".to_owned()),
                expected_phrase: None,
                agent_caused: false,
                indirect: false,
                strength_cap: None,
            },
        )
        .await
        .expect("disagreement recorded");
        Ok(())
    })
    .await
    .unwrap();

    // Closing the monthly goal cannot end the next check.
    assert_eq!(
        q1::<String>(
            &s,
            "SELECT state FROM public.routines WHERE routine_id = $1",
            &[&monthly_id.0],
        )
        .await,
        "on"
    );

    // Restart and replay racing ticks after the disagreement: exactly one fire for Jan,
    // and because stop_condition is configured on a built-in check, it wakes with both
    // the built-in reading and the stop condition.
    drop(s);
    let s = Store::connect(&db.app_dsn(), 4).await.unwrap();
    race(&s, first_slot).await;
    drop(s);
    let s = Store::connect(&db.app_dsn(), 4).await.unwrap();
    race(&s, first_slot + TimeDelta::minutes(1)).await;
    assert_eq!(
        q1::<i64>(
            &s,
            "SELECT count(*) FROM public.fires WHERE routine_id = $1",
            &[&monthly_id.0],
        )
        .await,
        1
    );
    let jan_turn: Uuid = q1(
        &s,
        "SELECT turn_id FROM public.fires WHERE routine_id = $1",
        &[&monthly_id.0],
    )
    .await;
    let jan_msg: String = sq1(
        &s,
        "alpha",
        "SELECT content FROM talk.messages WHERE conversation_id = $1 AND turn_id = $2 AND role = 'user'",
        &[&conv.to_string(), &jan_turn],
    )
    .await;
    assert!(
        jan_msg.contains("Built-in check result: monthly-review: 0 open to-dos.")
            && jan_msg.contains("Stop condition: Owner closes account")
            && jan_msg.contains("stop_condition_met"),
        "{jan_msg}"
    );

    // Stopping on a condition fails when the routine has no stop_condition or no evidence.
    let err_no_cond = s
        .scoped(&alpha(), async |tx| {
            scheduler::end_check(
                tx,
                &alpha(),
                no_cond_id,
                EndRequest::StopConditionMet {
                    evidence: "Some reason",
                },
            )
            .await
        })
        .await
        .unwrap();
    assert!(matches!(err_no_cond, Err(RoutineError::NoStopCondition)));

    // Stopping the monthly routine on its own condition succeeds and prevents Feb from firing.
    let ended = s
        .scoped(&alpha(), async |tx| {
            scheduler::end_check(
                tx,
                &alpha(),
                monthly_id,
                EndRequest::StopConditionMet {
                    evidence: "Account archived by owner",
                },
            )
            .await
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        ended,
        EndOutcome::Ended {
            reason: EndReason::StopConditionMet,
            report_uid: None,
        }
    );
    tick(&s, second_slot).await;
    assert_eq!(
        q1::<i64>(
            &s,
            "SELECT count(*) FROM public.fires WHERE routine_id = $1",
            &[&monthly_id.0],
        )
        .await,
        1
    );
}

#[tokio::test]
async fn record_external_wait_preserves_revision_and_in_flight_scripted_check_resolves() {
    use lina_core::scheduler::{self, Decision};

    let (_db, s) = store("tick_wait_inflight_check").await;
    let start = instant("2030-01-01T00:00:00Z");
    let due = instant("2030-01-01T01:00:00Z");
    let id = set(
        &s,
        "scripted-wait",
        RoutineChange {
            cron: Some("0 * * * *"),
            zone: Some("UTC"),
            prompt: Some("Check."),
            check_script: Some("check-news"),
            ..Default::default()
        },
        start,
    )
    .await;

    let batch = tick(&s, due).await;
    assert_eq!(batch.checks.len(), 1);
    let check = batch.checks.into_iter().next().unwrap();
    let rev_before: i64 = q1(
        &s,
        "SELECT routine_revision FROM public.routines WHERE routine_id = $1",
        &[&id.0],
    )
    .await;

    let kept = shared(&s, async |tx| {
        scheduler::record_external_wait(tx, &alpha(), id, Some("Waiting on partner")).await
    })
    .await;
    assert_eq!(kept, Some(instant("2030-01-01T02:00:00Z")));
    let rev_after_set: i64 = q1(
        &s,
        "SELECT routine_revision FROM public.routines WHERE routine_id = $1",
        &[&id.0],
    )
    .await;
    assert_eq!(rev_after_set, rev_before);

    shared(&s, async |tx| {
        scheduler::record_external_wait(tx, &alpha(), id, None).await
    })
    .await;
    let rev_after_clear: i64 = q1(
        &s,
        "SELECT routine_revision FROM public.routines WHERE routine_id = $1",
        &[&id.0],
    )
    .await;
    assert_eq!(rev_after_clear, rev_before);

    assert!(check.finish(&s, Decision::Skip).await.unwrap().is_none());
    let (dispatch, outcome): (String, Option<String>) = row2(
        &s,
        "SELECT dispatch, outcome FROM public.fires WHERE routine_id = $1",
        &[&id.0],
    )
    .await;
    assert_eq!(
        (dispatch.as_str(), outcome.as_deref()),
        ("skipped", Some("skipped_by_check"))
    );
}

#[tokio::test]
async fn routine_set_tool_wires_promise_metadata_wait_and_end_reasons() {
    use lina_core::adapters::routine_set_apply;
    use lina_core::scheduler;

    let (_db, s) = store("tick_tool_promise_wire").await;
    let now = instant("2030-01-01T09:00:00Z");
    let promised = instant("2030-01-01T10:00:00Z");
    let conv: Uuid = s
        .scoped(&alpha(), async |tx| {
            let conv = Uuid::new_v4();
            tx.execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES ($1, 'alpha', 'app', 'Alpha.')",
                &[&conv],
            )
            .await?;
            Ok(conv)
        })
        .await
        .unwrap();

    let call = |args: Value| {
        let s = &s;
        async move {
            s.scoped(&alpha(), async |tx| {
                Ok(routine_set_apply(tx, &alpha(), conv, &args, now).await)
            })
            .await
            .unwrap()
        }
    };

    let created = call(json!({
        "name": "tool-watch",
        "cron": "*/30 * * * *",
        "zone": "UTC",
        "prompt": "Check count",
        "builtin_check": {"kind": "count"},
        "occurrence_key": "tool:occ:1",
        "volunteered": true,
        "promised_report_at": promised.to_rfc3339(),
        "stop_condition": "Account closed"
    }))
    .await
    .unwrap();
    let id = scheduler::RoutineId(Uuid::parse_str(created["id"].as_str().unwrap()).unwrap());

    // Repeating with same occurrence_key under another name resumes the same ID.
    let resumed = call(json!({
        "name": "tool-watch-dup",
        "cron": "0 12 * * *",
        "zone": "UTC",
        "prompt": "Check count again",
        "occurrence_key": "tool:occ:1"
    }))
    .await
    .unwrap();
    assert_eq!(resumed["id"], created["id"]);

    // Adjusting cron preserves promised_report_at and stop_condition.
    call(json!({
        "name": "tool-watch",
        "cron": "0 12 * * *"
    }))
    .await
    .unwrap();
    let auto = shared(&s, async |tx| scheduler::automation(tx, &alpha(), id).await)
        .await
        .unwrap();
    assert!(auto.volunteered);
    assert_eq!(auto.promised_report_at, Some(promised.timestamp()));
    assert_eq!(auto.stop_condition.as_deref(), Some("Account closed"));

    // External wait rejects mixing with schedule fields, otherwise preserves revision and next_run.
    assert!(
        call(json!({
            "name": "tool-watch",
            "cron": "0 13 * * *",
            "external_wait_reason": "Partner reply"
        }))
        .await
        .is_err()
    );
    let rev_before = auto.revision;
    let waited = call(json!({
        "name": "tool-watch",
        "external_wait_reason": "Partner reply"
    }))
    .await
    .unwrap();
    assert_eq!(waited["external_wait_reason"], "Partner reply");
    let after_wait = shared(&s, async |tx| scheduler::automation(tx, &alpha(), id).await)
        .await
        .unwrap();
    assert_eq!(after_wait.revision, rev_before);
    assert_eq!(after_wait.next_run, auto.next_run);

    // Unattainable requires evidence and alternatives; once provided it posts the report and ends.
    assert!(
        call(json!({
            "name": "tool-watch",
            "end_reason": "unattainable",
            "end_evidence": "API retired"
        }))
        .await
        .is_err()
    );
    let ended = call(json!({
        "name": "tool-watch",
        "end_reason": "unattainable",
        "end_evidence": "API retired (HTTP 410)",
        "end_alternatives": ["Use CSV export"]
    }))
    .await
    .unwrap();
    assert_eq!(ended["end_reason"], "unattainable");
    let uid = ended["report_uid"].as_str().unwrap();
    let msg: String = sq1(
        &s,
        "alpha",
        "SELECT content FROM talk.messages WHERE conversation_id = $1 AND uid = $2",
        &[&conv.to_string(), &uid],
    )
    .await;
    assert!(msg.contains("API retired (HTTP 410)") && msg.contains("Use CSV export"));

    // Ending on a routine's own stop condition works via the tool too.
    let cond_created = call(json!({
        "name": "tool-cond",
        "cron": "0 9 1 * *",
        "zone": "UTC",
        "prompt": "Monthly check",
        "stop_condition": "Project archived"
    }))
    .await
    .unwrap();
    assert_eq!(cond_created["set"], "tool-cond");
    let cond_ended = call(json!({
        "name": "tool-cond",
        "end_reason": "stop_condition_met",
        "end_evidence": "Project archived on 2030-01-01"
    }))
    .await
    .unwrap();
    assert_eq!(cond_ended["end_reason"], "stop_condition_met");
}

#[tokio::test]
async fn promised_report_on_conditional_routine_and_monitor_bypasses_quiet_outcome() {
    use lina_core::scheduler::{self, Outcome, ReadingOutcome, Recorded};

    let (_db, s) = store("tick_promised_no_quiet").await;
    let start = instant("2030-01-01T09:00:00Z");
    let promised = instant("2030-01-01T10:00:00Z");

    let cond_id = set(
        &s,
        "cond-promised",
        RoutineChange {
            cron: Some("0 12 * * *"),
            zone: Some("UTC"),
            condition: Some("errors > 0"),
            prompt: Some("Alert on errors."),
            promised_report_at: Some(promised),
            ..Default::default()
        },
        start,
    )
    .await;
    let mon_id = set(
        &s,
        "mon-promised",
        RoutineChange {
            promised_report_at: Some(promised),
            ..structured_monitor("0 12 * * *", "UTC", instant("2030-01-02T00:00:00Z"))
        },
        start,
    )
    .await;

    let batch = tick(&s, promised).await;
    assert_eq!(batch.turns.len(), 2);

    let (cond_turn, cond_conv): (Uuid, Uuid) = row2(
        &s,
        "SELECT f.turn_id, r.conversation_id FROM public.fires f JOIN public.routines r USING (routine_id) WHERE r.routine_id = $1",
        &[&cond_id.0],
    )
    .await;
    let cond_msg: String = sq1(
        &s,
        "alpha",
        "SELECT content FROM talk.messages WHERE turn_id = $1 AND role = 'user'",
        &[&cond_turn],
    )
    .await;
    assert!(
        cond_msg.contains("do not call routine_no_update")
            && !cond_msg.contains("If false, call routine_no_update")
            && cond_msg.contains("Only if true:\nAlert on errors."),
        "{cond_msg}"
    );
    let quiet_res = s
        .scoped(&alpha(), async |tx| {
            scheduler::record(tx, &alpha(), cond_conv, cond_turn, &Outcome::Quiet).await
        })
        .await
        .unwrap();
    assert!(matches!(quiet_res, Recorded::Refused));
    let cond_quiet: bool = q1(
        &s,
        "SELECT quiet FROM public.fires WHERE routine_id = $1",
        &[&cond_id.0],
    )
    .await;
    assert!(!cond_quiet);

    let (mon_turn, mon_conv): (Uuid, Uuid) = row2(
        &s,
        "SELECT f.turn_id, r.conversation_id FROM public.fires f JOIN public.routines r USING (routine_id) WHERE r.routine_id = $1",
        &[&mon_id.0],
    )
    .await;
    let mon_msg: String = sq1(
        &s,
        "alpha",
        "SELECT content FROM talk.messages WHERE turn_id = $1 AND role = 'user'",
        &[&mon_turn],
    )
    .await;
    assert!(
        mon_msg.contains("do not call routine_no_update")
            && mon_msg.contains("even if the threshold was not crossed")
            && mon_msg.contains(
                "If you cannot obtain a verified reading, call routine_report_failure and still report the failure instead of performing the action below."
            )
            && mon_msg.contains(
                "Only if monitor_report_reading returns crossed: true (and not already_crossed):\nAlert the person."
            ),
        "{mon_msg}"
    );
    let reading = s
        .scoped(&alpha(), async |tx| {
            scheduler::record_reading(
                tx,
                &alpha(),
                mon_conv,
                mon_turn,
                100.0,
                Some("Checked price feed"),
                promised,
            )
            .await
        })
        .await
        .unwrap();
    assert!(matches!(reading, ReadingOutcome::NotCrossed { .. }));
    let mon_quiet: bool = q1(
        &s,
        "SELECT quiet FROM public.fires WHERE routine_id = $1",
        &[&mon_id.0],
    )
    .await;
    assert!(!mon_quiet);
}

#[tokio::test]
async fn reenabling_notifications_drops_overdue_waiting_follow_up_and_keeps_future_one() {
    use lina_core::goals;
    use lina_core::outgoing;
    use lina_core::scheduler::{self, RoutineKind, TargetKind};

    let (_db, s) = store("tick_reenable_overdue_fu").await;
    let start = instant("2030-01-01T09:00:00Z");
    let overdue_at = instant("2030-01-01T10:00:00Z");
    let reenable_at = instant("2030-01-01T10:30:00Z");
    let future_at = instant("2030-01-01T12:00:00Z");

    let task = s
        .scoped(&alpha(), async |tx| {
            let conv = Uuid::new_v4();
            tx.execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES ($1, 'alpha', 'app', 'Alpha.')",
                &[&conv],
            )
            .await?;
            let goal = goals::goal_open(tx, &alpha(), conv, "Ship", "Ship it", None, None).await?;
            let added = goals::plan_change_in(
                tx,
                goal,
                &[new_task("Verify", goals::TaskKind::Other { doer: None })],
                &[],
                None,
                &[None],
            )
            .await
            .unwrap();
            outgoing::write_notifications_enabled(
                tx,
                false,
                &serde_json::json!({"kind": "person"}),
                start,
            )
            .await
            .unwrap();
            Ok(added[0])
        })
        .await
        .unwrap();

    let overdue_id = set(
        &s,
        "overdue-fu",
        RoutineChange {
            kind: Some(RoutineKind::FollowUp),
            zone: Some("UTC"),
            prompt: Some("Overdue task reminder"),
            at: Some(overdue_at),
            target_kind: Some(TargetKind::Task),
            target_id: Some(task.0),
            ..Default::default()
        },
        start,
    )
    .await;
    let future_id = set(
        &s,
        "future-fu",
        RoutineChange {
            kind: Some(RoutineKind::FollowUp),
            zone: Some("UTC"),
            prompt: Some("Future task reminder"),
            at: Some(future_at),
            target_kind: Some(TargetKind::Task),
            target_id: Some(task.0),
            ..Default::default()
        },
        start,
    )
    .await;

    // Re-enable after overdue_at while the scheduler has not yet claimed overdue_id (still 'waiting').
    shared(&s, async |tx| {
        outgoing::write_notifications_enabled(
            tx,
            true,
            &serde_json::json!({"kind": "person"}),
            reenable_at,
        )
        .await
        .unwrap();
        Ok(())
    })
    .await;

    let overdue_key = scheduler::follow_up_once_key(overdue_id.0, 1);
    let future_key = scheduler::follow_up_once_key(future_id.0, 1);
    let overdue_state: String = q1(
        &s,
        "SELECT state FROM public.outgoing WHERE once_key = $1",
        &[&overdue_key],
    )
    .await;
    let future_state: String = q1(
        &s,
        "SELECT state FROM public.outgoing WHERE once_key = $1",
        &[&future_key],
    )
    .await;
    assert_eq!(overdue_state, "dropped");
    assert_eq!(future_state, "pending");

    // Firing the overdue follow-up later must not resurrect or emit a catch-up alert.
    assert_eq!(tick(&s, reenable_at).await.turns.len(), 1);
    let batch = shared(&s, async |tx| {
        outgoing::dispatch_due(tx, instant("2030-01-01T18:00:00Z"), "UTC").await
    })
    .await;
    assert!(
        batch
            .released
            .iter()
            .all(|r| !format!("{r:?}").contains(&overdue_key)),
        "{batch:?}"
    );
    let overdue_state_after: String = q1(
        &s,
        "SELECT state FROM public.outgoing WHERE once_key = $1",
        &[&overdue_key],
    )
    .await;
    assert_eq!(overdue_state_after, "dropped");
    let future_state_after: String = q1(
        &s,
        "SELECT state FROM public.outgoing WHERE once_key = $1",
        &[&future_key],
    )
    .await;
    assert_eq!(future_state_after, "pending");
}

#[tokio::test]
async fn overdue_promised_report_on_expired_monitor_still_delivers_once_after_restart() {
    use lina_core::scheduler::{self, EndRequest, ReadingOutcome};

    let (db, s) = store("tick_expired_mon_promise").await;
    let start = instant("2030-01-01T08:00:00Z");
    let first_slot = instant("2030-01-01T08:30:00Z");
    let promised = instant("2030-01-01T09:00:00Z");
    let deadline = instant("2030-01-01T10:00:00Z");
    let restart_at = instant("2030-01-01T11:00:00Z");

    let expired_id = set(
        &s,
        "mon-expired-promise",
        RoutineChange {
            promised_report_at: Some(promised),
            ..structured_monitor("*/30 * * * *", "UTC", deadline)
        },
        start,
    )
    .await;
    let stopped_id = set(
        &s,
        "mon-stopped-promise",
        RoutineChange {
            promised_report_at: Some(promised),
            ..structured_monitor("*/30 * * * *", "UTC", deadline)
        },
        start,
    )
    .await;
    s.scoped(&alpha(), async |tx| {
        scheduler::end_check(
            tx,
            &alpha(),
            stopped_id,
            EndRequest::UserStop {
                note: Some("No longer needed"),
            },
        )
        .await
    })
    .await
    .unwrap()
    .unwrap();

    drop(s);
    let s = Store::connect(&db.app_dsn(), 4).await.unwrap();

    let batch = tick(&s, restart_at).await;
    assert_eq!(batch.turns.len(), 1);

    let (state, end_reason): (String, Option<String>) = row2(
        &s,
        "SELECT state, end_reason FROM public.routines WHERE routine_id = $1",
        &[&expired_id.0],
    )
    .await;
    assert_eq!(
        (state.as_str(), end_reason.as_deref()),
        ("ended", Some("deadline_expired"))
    );
    let (next_due, reported_at): (SystemTime, Option<SystemTime>) = row2(
        &s,
        "SELECT next_due, promised_reported_at FROM public.routines WHERE routine_id = $1",
        &[&expired_id.0],
    )
    .await;
    assert_eq!(DateTime::<Utc>::from(next_due), first_slot);
    assert_eq!(reported_at.map(DateTime::<Utc>::from), Some(promised));

    let (stopped_reason, stopped_reported): (Option<String>, Option<SystemTime>) = row2(
        &s,
        "SELECT end_reason, promised_reported_at FROM public.routines WHERE routine_id = $1",
        &[&stopped_id.0],
    )
    .await;
    assert_eq!(stopped_reason.as_deref(), Some("user_stopped"));
    assert!(stopped_reported.is_none());
    let stopped_fires: i64 = q1(
        &s,
        "SELECT count(*) FROM public.fires WHERE routine_id = $1",
        &[&stopped_id.0],
    )
    .await;
    assert_eq!(stopped_fires, 0);

    let (fire_slot, missed): (SystemTime, i32) = row2(
        &s,
        "SELECT slot, missed FROM public.fires WHERE routine_id = $1",
        &[&expired_id.0],
    )
    .await;
    assert_eq!(DateTime::<Utc>::from(fire_slot), promised);
    assert_eq!(missed, 0);

    let (turn, conv): (Uuid, Uuid) = row2(
        &s,
        "SELECT f.turn_id, r.conversation_id FROM public.fires f JOIN public.routines r USING (routine_id) WHERE r.routine_id = $1",
        &[&expired_id.0],
    )
    .await;
    let reading = s
        .scoped(&alpha(), async |tx| {
            scheduler::record_reading(
                tx,
                &alpha(),
                conv,
                turn,
                100.0,
                Some("Post-restart check"),
                restart_at,
            )
            .await
        })
        .await
        .unwrap();
    assert!(matches!(reading, ReadingOutcome::Ended));
    let quiet: bool = q1(
        &s,
        "SELECT quiet FROM public.fires WHERE routine_id = $1",
        &[&expired_id.0],
    )
    .await;
    assert!(!quiet);

    assert!(
        tick(&s, restart_at + TimeDelta::minutes(5))
            .await
            .turns
            .is_empty()
    );
    let fires: i64 = q1(
        &s,
        "SELECT count(*) FROM public.fires WHERE routine_id = $1",
        &[&expired_id.0],
    )
    .await;
    assert_eq!(fires, 1);
}

#[tokio::test]
async fn stop_condition_reaches_scheduled_promised_manual_and_scripted_turns() {
    use lina_core::scheduler::{self, BuiltinCheck, Decision, ManualRun};

    let (_db, s) = store("tick_stop_cond_exec").await;
    let start = instant("2030-01-01T09:00:00Z");
    let due = instant("2030-01-01T10:00:00Z");
    let promised = instant("2030-01-01T09:30:00Z");

    let plain_id = set(
        &s,
        "stop-plain",
        RoutineChange {
            cron: Some("0 10 * * *"),
            zone: Some("UTC"),
            prompt: Some("Check status."),
            stop_condition: Some("Account closed"),
            ..Default::default()
        },
        start,
    )
    .await;
    let promised_id = set(
        &s,
        "stop-promised",
        RoutineChange {
            cron: Some("0 12 * * *"),
            zone: Some("UTC"),
            prompt: Some("Check status."),
            promised_report_at: Some(promised),
            stop_condition: Some("Contract signed"),
            ..Default::default()
        },
        start,
    )
    .await;
    let scripted_id = set(
        &s,
        "stop-scripted",
        RoutineChange {
            cron: Some("0 10 * * *"),
            zone: Some("UTC"),
            prompt: Some("Check status."),
            check_script: Some("check-news"),
            stop_condition: Some("Feed retired"),
            ..Default::default()
        },
        start,
    )
    .await;
    let builtin_id = set(
        &s,
        "stop-builtin",
        RoutineChange {
            cron: Some("0 12 * * *"),
            zone: Some("UTC"),
            prompt: Some("Check open count."),
            builtin_check: Some(Some(BuiltinCheck::Count)),
            stop_condition: Some("Zero todos forever"),
            ..Default::default()
        },
        start,
    )
    .await;

    let promised_batch = tick(&s, promised).await;
    assert_eq!(promised_batch.turns.len(), 1);
    let promised_turn: Uuid = q1(
        &s,
        "SELECT turn_id FROM public.fires WHERE routine_id = $1",
        &[&promised_id.0],
    )
    .await;
    let promised_msg: String = sq1(
        &s,
        "alpha",
        "SELECT content FROM talk.messages WHERE turn_id = $1 AND role = 'user'",
        &[&promised_turn],
    )
    .await;
    assert!(
        promised_msg.contains("Stop condition: Contract signed")
            && promised_msg.contains("name=\"stop-promised\"")
            && promised_msg.contains("stop_condition_met"),
        "{promised_msg}"
    );

    let due_batch = tick(&s, due).await;
    assert_eq!(due_batch.turns.len(), 1);
    assert_eq!(due_batch.checks.len(), 1);
    let plain_turn: Uuid = q1(
        &s,
        "SELECT turn_id FROM public.fires WHERE routine_id = $1",
        &[&plain_id.0],
    )
    .await;
    let plain_msg: String = sq1(
        &s,
        "alpha",
        "SELECT content FROM talk.messages WHERE turn_id = $1 AND role = 'user'",
        &[&plain_turn],
    )
    .await;
    assert!(
        plain_msg.contains("Stop condition: Account closed")
            && plain_msg.contains("name=\"stop-plain\"")
            && plain_msg.contains("stop_condition_met"),
        "{plain_msg}"
    );

    let check = due_batch.checks.into_iter().next().unwrap();
    assert!(check.finish(&s, Decision::Wake).await.unwrap().is_some());
    let scripted_turn: Uuid = q1(
        &s,
        "SELECT turn_id FROM public.fires WHERE routine_id = $1",
        &[&scripted_id.0],
    )
    .await;
    let scripted_msg: String = sq1(
        &s,
        "alpha",
        "SELECT content FROM talk.messages WHERE turn_id = $1 AND role = 'user'",
        &[&scripted_turn],
    )
    .await;
    assert!(
        scripted_msg.contains("Stop condition: Feed retired")
            && scripted_msg.contains("name=\"stop-scripted\"")
            && scripted_msg.contains("stop_condition_met"),
        "{scripted_msg}"
    );

    let manual = s
        .scoped(&alpha(), async |tx| {
            scheduler::routine_run_or_report(tx, &alpha(), builtin_id, Uuid::new_v4(), due).await
        })
        .await
        .unwrap();
    let Some(ManualRun::Turn(_, manual_prompt)) = manual else {
        panic!("expected manual turn for builtin routine with stop_condition");
    };
    assert!(
        manual_prompt.contains("Built-in check result: stop-builtin: 0 open to-dos.")
            && manual_prompt.contains("Stop condition: Zero todos forever")
            && manual_prompt.contains("name=\"stop-builtin\"")
            && manual_prompt.contains("stop_condition_met"),
        "{manual_prompt}"
    );
}

#[tokio::test]
async fn late_monitor_reading_records_deadline_expired_and_preserves_promised_report() {
    use lina_core::scheduler::{self, ReadingOutcome};

    let (_db, s) = store("tick_late_reading_expire").await;
    let start = instant("2030-01-01T08:00:00Z");
    let first_slot = instant("2030-01-01T08:30:00Z");
    let promised = instant("2030-01-01T09:00:00Z");
    let deadline = instant("2030-01-01T10:00:00Z");
    let late_read_at = instant("2030-01-01T10:05:00Z");

    let mon_id = set(
        &s,
        "mon-late-reading",
        RoutineChange {
            promised_report_at: Some(promised),
            ..structured_monitor("*/30 * * * *", "UTC", deadline)
        },
        start,
    )
    .await;

    let initial = tick(&s, first_slot).await;
    assert_eq!(initial.turns.len(), 1);
    let (turn, conv): (Uuid, Uuid) = row2(
        &s,
        "SELECT f.turn_id, r.conversation_id FROM public.fires f JOIN public.routines r USING (routine_id) WHERE r.routine_id = $1",
        &[&mon_id.0],
    )
    .await;

    let reading = s
        .scoped(&alpha(), async |tx| {
            scheduler::record_reading(
                tx,
                &alpha(),
                conv,
                turn,
                100.0,
                Some("Delayed reading"),
                late_read_at,
            )
            .await
        })
        .await
        .unwrap();
    assert!(matches!(reading, ReadingOutcome::Ended));

    let (state, end_reason): (String, Option<String>) = row2(
        &s,
        "SELECT state, end_reason FROM public.routines WHERE routine_id = $1",
        &[&mon_id.0],
    )
    .await;
    assert_eq!(
        (state.as_str(), end_reason.as_deref()),
        ("ended", Some("deadline_expired"))
    );

    let after = tick(&s, late_read_at + TimeDelta::minutes(5)).await;
    assert_eq!(after.turns.len(), 1);
    let reported_at: Option<SystemTime> = q1(
        &s,
        "SELECT promised_reported_at FROM public.routines WHERE routine_id = $1",
        &[&mon_id.0],
    )
    .await;
    assert_eq!(reported_at.map(DateTime::<Utc>::from), Some(promised));
    assert!(
        tick(&s, late_read_at + TimeDelta::minutes(10))
            .await
            .turns
            .is_empty()
    );
}

#[tokio::test]
async fn cancelling_waiting_follow_up_with_external_wait_clears_wait_and_removes() {
    use lina_core::scheduler::{self, RoutineKind};

    let (_db, s) = store("tick_cancel_wait_fu").await;
    let start = instant("2030-01-01T08:00:00Z");
    let due = instant("2030-01-01T12:00:00Z");
    let fu_id = set(
        &s,
        "fu-with-wait",
        RoutineChange {
            kind: Some(RoutineKind::FollowUp),
            zone: Some("UTC"),
            prompt: Some("Check back"),
            at: Some(due),
            ..Default::default()
        },
        start,
    )
    .await;

    let kept = shared(&s, async |tx| {
        scheduler::record_external_wait(tx, &alpha(), fu_id, Some("Waiting on partner")).await
    })
    .await;
    assert_eq!(kept, Some(due));

    let cancelled = shared(&s, async |tx| {
        scheduler::cancel_waiting_follow_up(tx, fu_id).await
    })
    .await;
    assert!(cancelled);

    let (state, wait_reason): (String, Option<String>) = row2(
        &s,
        "SELECT state, external_wait_reason FROM public.routines WHERE routine_id = $1",
        &[&fu_id.0],
    )
    .await;
    assert_eq!(state, "removed");
    assert!(wait_reason.is_none());
}

#[tokio::test]
async fn promised_report_still_delivers_once_after_monitor_crosses_and_restart() {
    use lina_core::scheduler::{self, ReadingOutcome};

    let (db, s) = store("tick_crossed_mon_promise").await;
    let start = instant("2030-01-01T08:00:00Z");
    let first_slot = instant("2030-01-01T08:30:00Z");
    let cross_at = instant("2030-01-01T08:35:00Z");
    let promised = instant("2030-01-01T09:00:00Z");
    let deadline = instant("2030-01-01T12:00:00Z");

    let mon_id = set(
        &s,
        "mon-crossed-promise",
        RoutineChange {
            promised_report_at: Some(promised),
            ..structured_monitor("*/30 * * * *", "UTC", deadline)
        },
        start,
    )
    .await;

    let initial = tick(&s, first_slot).await;
    assert_eq!(initial.turns.len(), 1);
    let (first_turn, conv): (Uuid, Uuid) = row2(
        &s,
        "SELECT f.turn_id, r.conversation_id FROM public.fires f JOIN public.routines r USING (routine_id) WHERE r.routine_id = $1",
        &[&mon_id.0],
    )
    .await;

    let crossed = s
        .scoped(&alpha(), async |tx| {
            scheduler::record_reading(
                tx,
                &alpha(),
                conv,
                first_turn,
                5.0,
                Some("Stock fell to 5"),
                cross_at,
            )
            .await
        })
        .await
        .unwrap();
    assert!(matches!(crossed, ReadingOutcome::Crossed { .. }));

    drop(s);
    let s = Store::connect(&db.app_dsn(), 4).await.unwrap();

    let promised_batch = tick(&s, promised).await;
    assert_eq!(promised_batch.turns.len(), 1);

    let (state, next_due, reported_at): (String, SystemTime, Option<SystemTime>) = s
        .shared(async |tx| {
            let row = tx
                .query_one(
                    "SELECT state, next_due, promised_reported_at FROM public.routines WHERE routine_id = $1",
                    &[&mon_id.0],
                )
                .await?;
            Ok((row.get(0), row.get(1), row.get(2)))
        })
        .await
        .unwrap();
    assert_eq!(state, "crossed");
    assert_eq!(DateTime::<Utc>::from(next_due), promised);
    assert_eq!(reported_at.map(DateTime::<Utc>::from), Some(promised));

    let promised_turn: Uuid = q1(
        &s,
        "SELECT turn_id FROM public.fires WHERE routine_id = $1 AND slot = $2",
        &[&mon_id.0, &SystemTime::from(promised)],
    )
    .await;
    let promised_msg: String = sq1(
        &s,
        "alpha",
        "SELECT content FROM talk.messages WHERE turn_id = $1 AND role = 'user'",
        &[&promised_turn],
    )
    .await;
    assert!(
        promised_msg.contains("already crossed")
            && promised_msg.contains(
                "Only if monitor_report_reading returns crossed: true (and not already_crossed):"
            ),
        "{promised_msg}"
    );

    let second_reading = s
        .scoped(&alpha(), async |tx| {
            scheduler::record_reading(
                tx,
                &alpha(),
                conv,
                promised_turn,
                4.0,
                Some("Still below threshold"),
                promised,
            )
            .await
        })
        .await
        .unwrap();
    assert!(matches!(second_reading, ReadingOutcome::AlreadyCrossed));
    let promised_quiet: bool = q1(
        &s,
        "SELECT quiet FROM public.fires WHERE routine_id = $1 AND slot = $2",
        &[&mon_id.0, &SystemTime::from(promised)],
    )
    .await;
    assert!(!promised_quiet);

    assert!(
        tick(&s, promised + TimeDelta::minutes(30))
            .await
            .turns
            .is_empty()
    );
}
