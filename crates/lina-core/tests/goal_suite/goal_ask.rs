use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::common::*;

const BANNED: [&str; 6] = [
    "is stuck",
    "Tell it what to change",
    "Say whether",
    "it used its",
    "three wakes changed nothing",
    "its session made no progress in three tries",
];
const NO_PROGRESS: &str = "The search for chair vendors made no progress.";
const RECORDED: &str = "API 개선 완료";
const SPANISH: &str = "Buscar proveedores de sillas";
const CLOSED: &str = "closed early";
const TWO_LINES: &str = "The search made no progress.\nYou should change the plan.";
const SPLIT: &str = "split the reply";
const RUNS_LINE: &str = "Listing the mills used every run.";
const ERROR: &str = "provider closed the stream";

const CASES: &[(&str, &str, &str, &str, bool)] = &[
    (
        "Find chair vendors",
        "no_progress",
        "no_progress",
        NO_PROGRESS,
        true,
    ),
    ("API 개선", "recorded", ERROR, RECORDED, true),
    ("Order more chairs", "spanish", CLOSED, "", true),
    ("Pack the chairs", "split", SPLIT, "", true),
    ("Ship the chairs", "wakes", "wakes", "", false),
    ("List the mills", "runs", "runs", RUNS_LINE, false),
];
fn replies() -> Vec<(&'static str, Reply)> {
    vec![
        ("no_progress", text(NO_PROGRESS)),
        ("recorded", text(RECORDED)),
        ("spanish", text(SPANISH)),
        ("split", text(TWO_LINES)),
        ("wakes", failed()),
        ("runs", text(RUNS_LINE)),
    ]
}
fn ask_key(req: &Request) -> &'static str {
    let body = req.body.to_string();
    if body.contains("Why you are woken: this goal ended.") {
        return "end";
    }
    let t = user_text(req);
    CASES
        .iter()
        .find_map(|(_, k, w, ..)| t.contains(&format!("cause: {w}")).then_some(*k))
        .unwrap_or("other")
}
fn user_text(req: &Request) -> &str {
    req.body["messages"]
        .as_array()
        .and_then(|ms| {
            ms.iter().rev().find_map(|m| {
                (m["role"] == "user")
                    .then(|| m["content"].as_str())
                    .flatten()
            })
        })
        .unwrap_or("")
}
fn core_words(s: &str) -> bool {
    BANNED.iter().any(|w| s.contains(w))
}
async fn set_counts(s: &Store, goal: GoalId, wake_tries: i32, wakes: i32) {
    let sql = "UPDATE work.goals SET wake_tries = $2, wakes = $3 WHERE goal_id = $1";
    exec(s, sql, &[&goal.0, &wake_tries, &wakes]).await;
}
async fn fail_turn(s: &Store, conv: Uuid, err: &str) {
    let sql = "INSERT INTO memory.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort, error, ended_at) VALUES (gen_random_uuid(), 'alpha', $1, 'failed', 'test-model', 'medium', $2, now())";
    scoped(s, "alpha", async |tx| {
        tx.execute(sql, &[&conv, &err]).await?;
        Ok(())
    })
    .await;
}
async fn cancel_runs(s: &Store, task: TaskId) {
    let sql = "INSERT INTO work.runs (run_id, task_id, attempt, brief, started_by, state) VALUES (gen_random_uuid(), $1, $2, 'list the mills', 'plan', 'cancelled')";
    shared(s, async |tx| {
        for a in 1..=40 {
            tx.execute(sql, &[&task.0, &a]).await?;
        }
        Ok(())
    })
    .await;
}
async fn prepare(s: &Store) -> Vec<(GoalId, usize)> {
    let mut opened = Vec::new();
    for (idx, &(title, key, ..)) in CASES.iter().enumerate() {
        let tasks = if key == "runs" {
            vec![new_task("List mills", other())]
        } else {
            Vec::new()
        };
        let (goal, conv, tasks) = open_goal(s, "alpha", title, "do it well", &tasks).await;
        match key {
            "recorded" => fail_turn(s, conv, ERROR).await,
            "spanish" => fail_turn(s, conv, CLOSED).await,
            "split" => fail_turn(s, conv, SPLIT).await,
            "runs" => cancel_runs(s, tasks[0]).await,
            _ => {}
        }
        let (tries, wakes) = match key {
            "wakes" => (0, 60),
            "runs" => (0, 0),
            _ => (3, 0),
        };
        set_counts(s, goal, tries, wakes).await;
        opened.push((goal, idx));
    }
    opened
}
async fn got(s: &Store, goal: GoalId) -> Option<tokio_postgres::Row> {
    let sql = "SELECT t.what, t.why, t.recommend, t.line, t.once_key, t.options, t.state = 'open', g.state, g.state_why, g.wake_tries, (SELECT count(*) FROM memory.messages WHERE native #>> '{ref,id}' = t.todo_id::text), (SELECT coalesce(string_agg(content, chr(10)), '') FROM memory.messages WHERE native #>> '{ref,id}' = t.todo_id::text), i.on_person FROM work.todos t JOIN work.goals g USING (goal_id) JOIN work.items i ON i.item_id = t.todo_id WHERE t.goal_id = $1";
    scoped(s, "alpha", async |tx| {
        Ok(tx.query_opt(sql, &[&goal.0]).await?)
    })
    .await
}
async fn check(s: &Store, m: &Magpie, goals: &[(GoalId, usize)]) -> Result<(), String> {
    let reqs = m.requests();
    let msql = "SELECT coalesce(string_agg(content, chr(10)), '') FROM memory.messages";
    let msgs: String = sq1(s, "alpha", msql, &[]).await;
    if core_words(&msgs) {
        return Err(format!("core wrote into a message: {msgs}"));
    }
    let others = reqs.iter().filter(|r| ask_key(r) == "other").count();
    if others != 0 {
        return Err(format!("a request was not one of the asks: {others}"));
    }
    let (mut waiting, mut banned) = (Vec::new(), Vec::new());
    for &(goal, idx) in goals {
        let (title, key, why_e, line_e, stuck) = CASES[idx];
        let (what_e, rec_e, opts_e, pref, gs_e, sw_e, wt_e) = if stuck {
            (
                "stuck",
                "change",
                ["change", "stop"],
                "stuck",
                "open",
                "",
                Some(3),
            )
        } else {
            (
                "stopped",
                "continue",
                ["continue", "stop"],
                "limit",
                "stopped",
                why_e,
                None,
            )
        };
        let Some(r) = got(s, goal).await else {
            waiting.push(format!("{key} has no to-do yet"));
            continue;
        };
        let (what, why, rec, line): (String, String, String, String) =
            (r.get(0), r.get(1), r.get(2), r.get(3));
        let (once_key, options, open): (String, Vec<String>, bool) = (r.get(4), r.get(5), r.get(6));
        let (gs, sw, wt, cards): (String, String, i32, i64) =
            (r.get(7), r.get(8), r.get(9), r.get(10));
        let (card, on_person): (String, bool) = (r.get(11), r.get(12));
        let full = format!("{what}\n{why}\n{rec}\n{line}\n{sw}\n{card}\n{msgs}");
        if core_words(&full) {
            banned.push(format!("{key}: {what}"));
            continue;
        }
        let mut gaps = Vec::new();
        let got_opts: Vec<_> = options.iter().map(String::as_str).collect();
        let ok = what == what_e
            && why == why_e
            && rec == rec_e
            && got_opts == opts_e
            && line == line_e
            && once_key == format!("{pref}:{}", goal.0)
            && open
            && gs == gs_e
            && sw == sw_e
            && cards == 1
            && on_person
            && card.is_empty()
            && wt_e.is_none_or(|t| wt == t);
        if !ok {
            gaps.push(format!(
                "{key}: {what} {why} {rec} {line} {once_key} {options:?}"
            ));
        }
        let mine: Vec<_> = reqs.iter().filter(|rq| ask_key(rq) == key).collect();
        if let [rq] = mine.as_slice() {
            let txt = user_text(rq);
            let want = [
                format!("goal: {title}"),
                format!("state: {what_e}"),
                format!("cause: {why_e}"),
                format!("recommend: {rec_e}"),
            ];
            let has_tools = rq.body["tools"].as_array().is_some_and(|t| !t.is_empty());
            if has_tools || want.iter().any(|l| !txt.contains(l)) {
                gaps.push(format!("{key} request was not the data: {txt}"));
            }
        } else {
            gaps.push(format!("{key} requests: {}", mine.len()));
        }
        if !gaps.is_empty() {
            waiting.push(gaps.join("; "));
        }
    }
    if !banned.is_empty() {
        return Err(format!("core wrote: {}", banned.join("\n")));
    }
    if waiting.is_empty() {
        Ok(())
    } else {
        Err(waiting.join("\n"))
    }
}

#[tokio::test]
async fn a_stuck_or_stopped_goal_asks_with_data_and_its_agent_writes_the_sentence() {
    let (db, s) = store("goal_ask").await;
    let goals = prepare(&s).await;
    let m = Magpie::keyed(ask_key, replies());
    let _core = driver(&db, &m);
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        match check(&s, &m, &goals).await {
            Ok(()) => break,
            Err(err) => {
                assert!(!err.starts_with("core wrote"), "{err}");
                assert!(Instant::now() < deadline, "{err}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    let res = check(&s, &m, &goals).await;
    res.unwrap_or_else(|e| panic!("a later pass changed the ask: {e}"));
}

#[tokio::test]
async fn a_stalled_sentence_does_not_delay_another_goals_pass() {
    let (db, s) = store("goal_ask_stall").await;
    let (stuck, _, _) = open_goal(&s, "alpha", "Find chair vendors", "do it well", &[]).await;
    set_counts(&s, stuck, 3, 0).await;
    let (release, gate) = mpsc::channel();
    let reply = Reply::Gated(vec![NO_PROGRESS.into()], gate);
    let m = Magpie::keyed(ask_key, vec![("no_progress", reply)]);
    let _core = driver(&db, &m);
    let started = Instant::now();
    while !m.requests().iter().any(|r| ask_key(r) == "no_progress") {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the sentence request never started"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let msg = "the to-do is already open while its sentence is still out";
    let open = got(&s, stuck).await.expect(msg);
    assert!(
        open.get::<_, bool>(6)
            && open.get::<_, String>(3).is_empty()
            && open.get::<_, String>(0) == "stuck"
    );
    let task = [new_task("Count chairs", other())];
    let (other_g, _, _) = open_goal(&s, "alpha", "Count the chairs", "do it well", &task).await;
    let opened = Instant::now();
    let sql =
        "SELECT count(*) FROM work.runs r JOIN work.tasks t USING (task_id) WHERE t.goal_id = $1";
    while q1::<i64>(&s, sql, &[&other_g.0]).await == 0 {
        let el = opened.elapsed();
        assert!(
            el < Duration::from_secs(15),
            "a stalled sentence held the next pass for {el:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    release.send(()).unwrap();
}
