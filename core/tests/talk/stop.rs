use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use super::*;

const STOPPED: Duration = Duration::from_secs(5);
const UNREAD: usize = 16 << 20;
const ANSWERS: &str = "SELECT content FROM talk.messages WHERE role = 'assistant'";
const SLOW_ANSWERS: &str = "BEGIN; SELECT 1 FROM talk.messages WHERE role = 'assistant' FOR UPDATE";
const REL: &str = "DROP TRIGGER hold ON talk.messages; SELECT pg_advisory_unlock(1089);";

fn streamed(frames: &[Frame]) -> String {
    data(frames, "assistant.delta")
        .iter()
        .map(|d| vs(d, "delta"))
        .collect()
}

fn last_turn(h: &Value) -> (Value, Value) {
    let msgs = arr(&h["messages"]);
    let i = msgs.iter().rposition(|m| m["role"] == "user").unwrap();
    let r = msgs
        .get(i + 1)
        .map_or(Value::Null, |r| json!([r["id"], r["role"], r["content"]]));
    (json!([msgs[i]["content"], msgs[i]["state"]]), r)
}

async fn refused(core: &Core) {
    let exp =
        json!({"error":{"code":"unauthorized","message":"the session token is missing or wrong"}});
    for tok in [None, Some("wrong-token")] {
        let r = stop(core, "alpha", tok).await;
        assert!(r.status() == 401 && r.json::<Value>().await.unwrap() == exp);
    }
}

async fn stop_204(core: &Core) {
    assert!(stop(core, "alpha", Some(TOKEN)).await.status() == 204);
}

async fn stop_reply(core: &Core, message: &str) {
    let response = client()
        .post(format!("{}/alpha/talk/stop", core.agents))
        .query(&[("message_id", message)])
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 204);
}

#[tokio::test]
async fn delayed_stop_leaves_the_next_reply_and_its_queue_running() {
    let (release, gate) = mpsc::channel();
    let replies = rs! { says("First answer."), Reply::BetweenDeltas("Second answer.".into(), gate, " Still here.".into()), says("Third answer.") };
    let (db, _m, core) = start_alpha("talk_late_stop", replies);
    let first = say(&core, "First.").await;
    let old = vs(&first[0].data, "message_id");
    let (mut second, mut body) = (send(&core, "alpha", "Second.").await, String::new());
    read(&mut second, &mut body, Some("Second answer.")).await;
    let (mut third, mut queued) = (
        talk(&core, "alpha", typed_after("Third.")).await,
        String::new(),
    );
    read(&mut third, &mut queued, Some("event: talk.started")).await;
    let pending = frames(&queued);
    for target in [old, old, "unknown", "", vs(&pending[0].data, "message_id")] {
        stop_reply(&core, target).await;
    }
    release.send(()).unwrap();
    read(&mut second, &mut body, None).await;
    ev_end(&frames(&body), "assistant.completed run.completed done");
    assert_eq!(streamed(&frames(&body)), "Second answer. Still here.");
    read(&mut third, &mut queued, None).await;
    assert_eq!(reply_text(&frames(&queued)), "Third answer.");
    assert_eq!(turns(&db).await, ["complete", "complete", "complete"]);
}

#[tokio::test]
async fn stop_racing_completion_cannot_follow_the_next_opener() {
    let (release, gate) = mpsc::channel();
    let replies = rs! { Reply::Gated(vec!["Visible.".into()], gate), says("Next answer.") };
    let (db, _m, core) = start_alpha("talk_stop_switch", replies);
    let (mut first, mut body) = (send(&core, "alpha", "First.").await, String::new());
    read(&mut first, &mut body, Some("Visible.")).await;
    let started = frames(&body);
    let target = vs(&started[0].data, "message_id");
    let ((), next) = tokio::join!(stop_reply(&core, target), async {
        release.send(()).unwrap();
        read(&mut first, &mut body, None).await;
        say(&core, "Next.").await
    });
    assert_eq!(streamed(&frames(&body)), "Visible.");
    assert_eq!(reply_text(&next), "Next answer.");
    let states = turns(&db).await;
    assert!(states == ["complete", "complete"] || states == ["interrupted", "complete"]);
}

async fn stop_at_hold(
    db_name: &str,
    cond: &str,
    r: Vec<Reply>,
    setup: impl FnOnce(&Database, &PathBuf),
) -> (Database, Magpie, Core, Vec<Frame>) {
    let (db, m, core) = start_alpha(db_name, r);
    setup(&db, &core.home);
    let own = owner(&db).await;
    hold(&own, cond).await;
    let mut first = send(&core, "alpha", "First.").await;
    held(&own).await;
    if cond.contains("call_b") {
        until_requests(&m, 2).await;
    }
    tokio::time::timeout(STOPPED, async {
        stop_204(&core).await;
        while turns(&db).await != ["interrupted"] {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the stop did not end the turn within STOPPED");
    let mut body = String::new();
    tokio::time::timeout(STOPPED, read(&mut first, &mut body, None))
        .await
        .expect("stream did not end");
    ev_end(&frames(&body), "run.cancelled done");
    db_batch(&db, REL).await;
    let second = say(&core, "Second.").await;
    (db, m, core, second)
}

/// The stop locks the message and then waits for the events lock. The wake holds that lock and would tell the message.
#[tokio::test]
async fn stopping_a_message_while_a_wake_tells_it_settles_both() {
    let words = "Skip the vendor in Busan.";
    let half = Reply::Hold(vec!["Half of ".into(), "an answer".into()]);
    let (db, _m, core) = start_alpha("talk_stop_told", rs! { half });
    let (mut stream, mut body) = (send(&core, "alpha", words).await, String::new());
    read(&mut stream, &mut body, Some("an answer")).await;
    let (pool, alpha) = (store(&db).await, lina_core::store::AgentId::new("alpha"));
    let session = uuid::Uuid::new_v4();
    let goal = pool
        .scoped(&alpha, async |tx| {
            tx.execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES ($1, 'alpha', 'goal', 'sys')",
                &[&session],
            )
            .await?;
            lina_core::goals::goal_open(tx, &alpha, session, "Vendors", "Find five", None, None)
                .await
        })
        .await
        .unwrap();
    let refer = format!(
        "UPDATE talk.messages SET native = coalesce(native, '{{}}')
             || '{{\"ref\": {{\"kind\": \"goal\", \"id\": \"{}\"}}}}' WHERE role = 'user'",
        goal.0
    );
    db_batch(&db, &refer).await;
    // Stops the wake at the goal's conversation, where it has the events lock and has yet to reach the message.
    let row = owner(&db).await;
    row.batch_execute(&format!(
        "BEGIN; SELECT FROM talk.conversations WHERE conversation_id = '{session}' FOR KEY SHARE"
    ))
    .await
    .unwrap();
    let pid: i32 = row
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .unwrap()
        .get(0);
    let waking = pool.scoped(&alpha, async |tx| {
        lina_core::goals::test_admit_wake(tx, &alpha, session).await
    });
    let stopping = async {
        let wake = format!(
            "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE {pid} = ANY(pg_blocking_pids(pid)))"
        );
        until("the wake at the conversation", || async {
            db_one::<bool>(&db, &wake).await.then_some(())
        })
        .await;
        stop_204(&core).await;
        // Other loops of the core may wait for the wake too. Only the stop has written messages.
        let stop = format!(
            "SELECT EXISTS (SELECT FROM pg_stat_activity AS a JOIN pg_locks AS l ON l.pid = a.pid
                 JOIN pg_stat_activity AS w ON w.pid = ANY(pg_blocking_pids(a.pid))
             WHERE l.relation = 'talk.messages'::regclass AND l.mode = 'RowExclusiveLock'
                 AND {pid} = ANY(pg_blocking_pids(w.pid)))"
        );
        until("the stop behind the wake", || async {
            db_one::<bool>(&db, &stop).await.then_some(())
        })
        .await;
        row.batch_execute("COMMIT").await.unwrap();
    };
    let (woken, ()) = tokio::join!(waking, stopping);
    let woken = woken.unwrap();
    read(&mut stream, &mut body, None).await;
    let ended: String = db_one(
        &db,
        "SELECT t.state FROM talk.turns AS t JOIN talk.conversations AS c USING (conversation_id) WHERE c.kind = 'app'",
    )
    .await;
    assert_eq!(ended, "interrupted");
    assert!(!woken.contains(words), "{woken}");
}

#[tokio::test]
async fn stop_stream_history_auth_and_idle() {
    // 1. Running + queued turn stopped; next turn gets partial reply + queued prompt.
    for targeted in [false, true] {
        let r = rs! { Reply::Hold(vec!["Half of ".into(), "an answer".into()]), says("A whole answer.") };
        let name = if targeted {
            "talk_stop_target"
        } else {
            "talk_stop_stream"
        };
        let (db, m, core) = start_alpha(name, r);
        let (mut f1, mut b1) = (send(&core, "alpha", "First.").await, String::new());
        read(&mut f1, &mut b1, Some("an answer")).await;
        let q = typed_after("Second.");
        let (mut f2, mut b2) = (talk(&core, "alpha", q).await, String::new());
        read(&mut f2, &mut b2, Some("event: talk.started")).await;
        if targeted {
            stop_reply(&core, vs(&frames(&b1)[0].data, "message_id")).await;
        } else {
            stop_204(&core).await;
        }
        read(&mut f1, &mut b1, None).await;
        read(&mut f2, &mut b2, None).await;
        let (first, second) = (frames(&b1), frames(&b2));
        ev_is(
            &first,
            "talk.started run.started message.started assistant.delta run.cancelled done",
        );
        ev_is(&second, "talk.started run.cancelled done");
        assert!(second[0].data["delivery"] == "queued");
        assert!(
            f0(&first, "run.cancelled")["message_id"]
                == f0(&first, "message.started")["message"]["id"]
        );
        assert!(f0(&second, "run.cancelled")["message_id"] == second[0].data["message_id"]);
        let (ts, msgs) = stored(&db).await;
        assert!(
            ts == ["interrupted", "interrupted"]
                && msgs.iter().map(|m| m.0.as_str()).collect::<Vec<_>>()
                    == ["user", "assistant", "user"]
        );
        assert!(msgs[1].1 == streamed(&first) && msgs[1].1 == "Half of an answer");
        let third = say(&core, "Third.").await;
        assert!(reply_text(&third) == "A whole answer.");
        let sent = requests(&m);
        assert!(sent.len() == 2 && roles(&sent[1][1..]) == ["user", "assistant", "user", "user"]);
        heard(&sent[1][1], &json!(msgs[0].1));
        assert!(text_of(&sent[1][2]) == "Half of an answer" && text_of(&sent[1][3]) == msgs[2].1);
        heard(
            sent[1].last().unwrap(),
            &third[1].data["user_message"]["content"],
        );
    }
    // 2. Reload mid-answer shows its text so far; after a stop, the interrupted turn and its partial reply.
    {
        let hold = Reply::Hold(vec!["stop01 ".into(), "stop02 ".into(), "stop03".into()]);
        let (db, _m, core) = start_alpha("talk_stop_history", rs! { hold });
        let (mut stream, mut body) = (send(&core, "alpha", "Count.").await, String::new());
        read(&mut stream, &mut body, Some("stop03")).await;
        let content = stored(&db).await.1[0].1.clone();
        let running = hist(&core).await;
        assert_eq!(
            last_turn(&running),
            (json!([content, "running"]), Value::Null)
        );
        let id = f0(&frames(&body), "message.started")["message"]["id"].clone();
        assert_eq!(
            running["reply"],
            json!([{"id": id, "content": "stop01 stop02 stop03"}])
        );
        let opening = vs(arr(&running["messages"]).last().unwrap(), "id");
        stop_reply(&core, opening).await;
        read(&mut stream, &mut body, None).await;
        let f = frames(&body);
        assert!(f0(&f, "run.cancelled")["message_id"] == id);
        for _ in 0..2 {
            let seen = hist(&core).await;
            let exp = (
                json!([content, "interrupted"]),
                json!([id, "assistant", "stop01 stop02 stop03"]),
            );
            assert!(last_turn(&seen) == exp && seen["reply"].is_null());
        }
    }
    // 3. Auth refusal while idle/running + no-op stop when idle.
    {
        let db = alpha_db("talk_stop_idle");
        let (release, gate) = mpsc::channel();
        let (_m, core) = run(&db, rs! { Reply::Gated(vec!["An answer.".into()], gate) });
        refused(&core).await;
        let (mut running, mut body) = (send(&core, "alpha", "Hello.").await, String::new());
        read(&mut running, &mut body, Some("event: assistant.delta")).await;
        refused(&core).await;
        release.send(()).unwrap();
        read(&mut running, &mut body, None).await;
        ev_end(&frames(&body), "assistant.completed run.completed done");
        let before = hist(&core).await;
        for agent in ["alpha", "beta"] {
            assert!(stop(&core, agent, Some(TOKEN)).await.status() == 204);
        }
        assert!(turns(&db).await == ["complete"] && hist(&core).await == before);
    }
}

#[tokio::test]
async fn stop_and_kill_preserve_stored_results_and_cut_running_commands() {
    let ran = |id: &str, log: &str| bash(id, &format!(r#"echo run >> "$TMPDIR/{log}"; echo ok"#));
    let holds = |id: &str, log: &str| {
        call(
            id,
            "bash",
            json!({
                "command": format!(
                    r#"echo run >> "$TMPDIR/{log}"; echo "pid $$" >> "$TMPDIR/{log}"; exec sleep 300"#
                )
            }),
        )
    };
    for (db_name, kill) in [
        ("talk_kill_after_result", true),
        ("talk_stop_after_result", false),
    ] {
        let r = rs! { call1("call_list", "work_list", json!({})), ran("call_run", "log"), Reply::Hold(vec!["Half of ".into(), "an answer".into()]), says("A whole answer.") };
        let (db, m, core) = start_alpha(db_name, r);
        let (mut first, mut body) = (send(&core, "alpha", "First.").await, String::new());
        // The stop keeps only what the stream sent (lina#286), so it comes once the whole held answer was sent.
        read(&mut first, &mut body, Some("an answer")).await;
        let log = written(&core.home, "log").await;
        let core = if kill {
            drop(core);
            Core::start(&db, &m)
        } else {
            stop_204(&core).await;
            read(&mut first, &mut body, None).await;
            let f = frames(&body);
            ev_is(
                &f,
                "talk.started run.started tool.started tool.completed tool.started tool.completed message.started assistant.delta run.cancelled done",
            );
            assert!(
                f0(&f, "run.cancelled")["message_id"] == f0(&f, "message.started")["message"]["id"]
                    && turns(&db).await == ["interrupted"]
            );
            core
        };
        let second = say(&core, "Second.").await;
        ev_end(&second, "assistant.completed run.completed done");
        assert!(stored(&db).await.0 == ["interrupted", "complete"]);
        let sent = requests(&m);
        assert!(
            sent.len() == 4
                && roles(&sent[2][1..]) == ["user", "assistant", "tool", "assistant", "tool"]
        );
        assert!(
            sent[2][2]["tool_calls"][0]["id"] == "call_list"
                && sent[2][3]["tool_call_id"] == "call_list"
        );
        assert!(
            sent[2][4]["tool_calls"][0]["id"] == "call_run"
                && sent[2][5]["tool_call_id"] == "call_run"
        );
        let out = vs(&sent[2][5], "content");
        assert!(
            out.lines().next() == Some("ok") && (out == "ok\n" || out.contains("[took ")),
            "{out}"
        );
        assert!(sent[3][..sent[2].len()] == sent[2]);
        heard(
            sent[3].last().unwrap(),
            &second[1].data["user_message"]["content"],
        );
        if kill {
            assert!(sent[3].len() == sent[2].len() + 1);
        } else {
            assert!(
                sent[3].len() == sent[2].len() + 2
                    && sent[3][sent[2].len()]["role"] == "assistant"
                    && text_of(&sent[3][sent[2].len()]) == "Half of an answer"
            );
        }
        assert!(
            runs(&log) == 1
                && states(&db).await
                    == [
                        ("call_list".into(), "done".into()),
                        ("call_run".into(), "done".into()),
                    ]
        );
    }
    for (db_name, kill) in [("talk_stop_tools", false), ("talk_kill_tools", true)] {
        let cs = Reply::Calls(vec![holds("call_one", "one"), holds("call_other", "other")]);
        let (db, m, core) = start_alpha(db_name, rs! { cs, says("Moving on.") });
        let (mut first, mut body) = (send(&core, "alpha", "First.").await, String::new());
        read(&mut first, &mut body, Some(r#""call_id":"call_other""#)).await;
        let (one, other) = (
            written(&core.home, "one").await,
            written(&core.home, "other").await,
        );
        let pids = [pid(&one).await, pid(&other).await];
        let core = if kill {
            drop(core);
            Core::start(&db, &m)
        } else {
            stop_reply(&core, vs(&frames(&body)[0].data, "message_id")).await;
            read(&mut first, &mut body, None).await;
            ev_is(
                &frames(&body),
                "talk.started run.started tool.started tool.started tool.failed tool.failed run.cancelled done",
            );
            core
        };
        for p in &pids {
            gone(p).await;
        }
        let (ts, msgs) = stored(&db).await;
        assert!(ts == ["interrupted"]);
        let rows: Vec<_> = msgs
            .iter()
            .map(|(r, _, c, id)| (r.as_str(), *c, id.as_deref()))
            .collect();
        let closed = [
            ("tool", None, Some("call_one")),
            ("tool", None, Some("call_other")),
        ];
        assert_eq!(
            rows[..2],
            [("user", None, None), ("assistant", Some(2), None)]
        );
        assert_eq!(rows[2..], closed);
        let expected_state = if kill { "unknown" } else { "done" };
        assert_eq!(
            states(&db).await,
            [
                ("call_one".into(), expected_state.into()),
                ("call_other".into(), expected_state.into()),
            ]
        );
        let second = say(&core, "Second.").await;
        assert!(
            events(&second) == TURN_EVENTS && stored(&db).await.0 == ["interrupted", "complete"]
        );
        let sent = m.requests();
        assert!(sent.len() == 2 && res_ids(&sent[1].body) == ["call_one", "call_other"]);
        let told = if kill {
            "outcome_unknown"
        } else {
            "[cancelled]"
        };
        for (_, r) in results(&sent[1].body) {
            has! { &r; told };
        }
        heard(
            arr(&sent[1].body["messages"]).last().unwrap(),
            &second[1].data["user_message"]["content"],
        );
        assert!((runs(&one), runs(&other)) == (1, 1));
    }
}

#[tokio::test]
async fn stop_during_stalled_reader_fetch_steer_and_db_locks() {
    // 1. Stalled reader.
    {
        let chunk = "x".repeat(32 << 10);
        let (db, m, core) = start_alpha(
            "talk_stop_stalled_reader",
            rs! { Reply::Hold(vec![chunk; UNREAD / (32 << 10)]) },
        );
        let mut unread = send(&core, "alpha", "Say a lot.").await;
        until("magpie written", || async {
            (m.written() > 0).then_some(())
        })
        .await;
        // Every answer row stored while the stop settles is watched, and the store is made slow on the first one that
        // holds anything but the model's `x`: no store, however slow, may hold text the stream did not send (lina#735).
        let (watch, locker, done) = (
            owner(&db).await,
            owner(&db).await,
            Arc::new(AtomicBool::new(false)),
        );
        let watcher = tokio::spawn({
            let done = done.clone();
            async move {
                let (mut seen, mut locked, mut held) =
                    (Vec::<String>::new(), false, None::<tokio::time::Instant>);
                while !done.load(Ordering::SeqCst) {
                    for row in watch.query(ANSWERS, &[]).await.unwrap() {
                        let c: String = row.get(0);
                        if !locked && c.contains(|ch| ch != 'x') {
                            locker.batch_execute(SLOW_ANSWERS).await.unwrap();
                            (locked, held) = (true, Some(tokio::time::Instant::now()));
                        }
                        if !seen.contains(&c) {
                            seen.push(c);
                        }
                    }
                    if held.is_some_and(|t| t.elapsed() > Duration::from_secs(2)) {
                        locker.batch_execute("COMMIT").await.unwrap();
                        held = None;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                if held.is_some() {
                    locker.batch_execute("COMMIT").await.unwrap();
                }
                seen
            }
        });
        stop_204(&core).await;
        tokio::time::timeout(STOPPED, async {
            while turns(&db).await != ["interrupted"] {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the stop did not end the turn within STOPPED");
        let mut body = String::new();
        read(&mut unread, &mut body, None).await;
        let f = frames(&body);
        ev_end(&f, "run.cancelled done");
        done.store(true, Ordering::SeqCst);
        // The stored reply keeps only what the stream sent, not the rest of what the model produced, at every moment.
        let said = streamed(&f);
        for c in watcher.await.unwrap() {
            assert!(
                said.starts_with(&c),
                "stored for a moment: {} characters ending {:?}",
                c.chars().count(),
                c.chars()
                    .rev()
                    .take(60)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect::<String>()
            );
        }
        let (_, msgs) = stored(&db).await;
        let kept: Vec<_> = msgs.iter().filter(|m| m.0 == "assistant").collect();
        assert!(
            kept.len() == 1 && !kept[0].1.is_empty() && said.starts_with(&kept[0].1),
            "{} stored, {} sent",
            kept.iter().map(|m| m.1.len()).sum::<usize>(),
            said.len()
        );
    }
    // 2. Stop while @url is being fetched.
    {
        let (db, m, core) = start_alpha("talk_stop_during_fetch", rs! { says("Should not run.") });
        let ((acc_tx, acc_rx), (rel_tx, rel_rx)) =
            (mpsc::channel(), tokio::sync::oneshot::channel::<()>());
        let (acc_tx, rel_rx) = (
            Arc::new(Mutex::new(Some(acc_tx))),
            Arc::new(Mutex::new(Some(rel_rx))),
        );
        let addr = serve(axum::Router::new().route(
            "/page.txt",
            axum::routing::get(move || {
                let (acc, rel) = (acc_tx.lock().unwrap().take(), rel_rx.lock().unwrap().take());
                async move {
                    acc.unwrap().send(()).unwrap();
                    let _ = rel.unwrap().await;
                    "fetched-during-stop-1435"
                }
            }),
        ))
        .await;
        let (agents, msg) = (
            core.agents.clone(),
            format!("Summarize @url:http://{addr}/page.txt."),
        );
        let posted = tokio::spawn(async move {
            let r = client()
                .post(format!("{agents}/alpha/talk"))
                .header("x-lina-token", TOKEN)
                .json(&typed(&msg))
                .send()
                .await
                .unwrap();
            assert!(r.status() == 200);
            whole(r).await
        });
        until("fetch start", || async { acc_rx.try_recv().ok() }).await;
        stop_204(&core).await;
        let _ = rel_tx.send(());
        let stream = frames(&posted.await.unwrap());
        ev_is(&stream, "talk.started run.cancelled done");
        assert!(f0(&stream, "run.cancelled")["message_id"] == stream[0].data["message_id"]);
        let (ts, msgs) = stored(&db).await;
        assert!(ts == ["interrupted"] && msgs[0].0 == "user" && m.requests().is_empty());
        has! { &msgs[0].1; "fetched-during-stop-1435" };
    }
    // 3. Steer cut by stop reaches next turn with its image.
    {
        let r = rs! { Reply::Hold(vec!["Half of ".into(), "an answer".into()]), says("A whole answer.") };
        let (db, m, core) = start_alpha("talk_stop_steer", r);
        let (mut f1, mut b1) = (send(&core, "alpha", "First.").await, String::new());
        read(&mut f1, &mut b1, Some("an answer")).await;
        let q = typed_with("Wait, one more thing.", &[url()]);
        let (mut f2, mut b2) = (talk(&core, "alpha", q).await, String::new());
        read(&mut f2, &mut b2, Some("event: talk.started")).await;
        stop_204(&core).await;
        read(&mut f1, &mut b1, None).await;
        read(&mut f2, &mut b2, None).await;
        let third = say(&core, "Third.").await;
        let (_, msgs) = stored(&db).await;
        let steer = msgs
            .iter()
            .find(|m| m.0 == "user" && m.1.contains("Wait, one more thing."))
            .unwrap()
            .1
            .strip_suffix("\n[image]")
            .unwrap();
        let words = |m: &Value| {
            arr(&m["content"])
                .iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<String>()
        };
        let sent = requests(&m);
        assert!(
            sent.len() == 2
                && sent[1]
                    .iter()
                    .any(|m| m["role"] == "user" && words(m) == steer)
                && images(&sent[1]) == [url()]
        );
        heard(
            sent[1].last().unwrap(),
            &third[1].data["user_message"]["content"],
        );
    }
    // 4. Stop before new conversation has a line; while tool results wait; while answer waits.
    {
        let (_db, m, _c, second) = stop_at_hold(
            "talk_stop_unlined",
            "NEW.native ? 'skills'",
            rs! { says("A whole answer.") },
            |_, h| {
                write_skill(
                    &h.join("skills/notes"),
                    "name: notes\ndescription: The notes skill.",
                    "# notes\n",
                );
            },
        )
        .await;
        assert!(reply_text(&second) == "A whole answer.");
        let sent = requests(&m);
        assert!(sent.len() == 1);
        let said: Vec<_> = sent[0][1..]
            .iter()
            .filter(|m| m["role"] == "user")
            .map(text_of)
            .collect();
        assert!(
            said.len() == 2 && said[0].ends_with("First.") && said[1].ends_with("Second."),
            "{said:?}"
        );
    }
    {
        let wd = scratch("talk_stop_storing_wd");
        for n in ["a", "b"] {
            fs::write(wd.join(format!("{n}.txt")), format!("file {n}\n")).unwrap();
        }
        let rc =
            |id: &str, f: &str| call(id, "read", json!({"path": wd.join(f).to_str().unwrap()}));
        let r = rs! { Reply::Calls(vec![rc("call_a", "a.txt"), rc("call_b", "b.txt")]), Reply::Hold(vec!["Waiting.".into()]), says("Next answer.") };
        let (db, m, _c, second) = stop_at_hold(
            "talk_stop_storing",
            "NEW.tool_call_id = 'call_b'",
            r,
            |db, _| {
                db.lina_core(&["agent", "set", "alpha", "--workdir", wd.to_str().unwrap()]);
            },
        )
        .await;
        ev_end(&second, "assistant.completed run.completed done");
        assert!(stored(&db).await.1.iter().all(|m| !m.1.contains("file b")));
        let last = last_body(&m);
        assert!(results(&last).iter().all(|(_, t)| !t.contains("file b")));
        heard(
            arr(&last["messages"]).last().unwrap(),
            &second[1].data["user_message"]["content"],
        );
    }
    {
        let r = rs! { says("A first answer."), says("A second answer.") };
        let (db, m, _c, second) = stop_at_hold(
            "talk_stop_answering",
            "NEW.role = 'assistant'",
            r,
            |_, _| {},
        )
        .await;
        assert!(reply_text(&second) == "A second answer.");
        let (ts, msgs) = stored(&db).await;
        assert!(
            ts == ["interrupted", "complete"]
                && msgs.iter().map(|m| m.0.as_str()).collect::<Vec<_>>()
                    == ["user", "user", "assistant"]
        );
        let sent = requests(&m);
        assert!(sent.len() == 2 && roles(&sent[1][1..]) == ["user", "user"]);
    }
}

#[tokio::test]
async fn stop_closes_open_cards_and_withdraws_them() {
    let stopped = async |name: &str, c: (&str, &str, Value), after: Vec<Reply>| {
        let mut r =
            rs! { call1(c.0, c.1, c.2), Reply::Hold(vec!["Half of ".into(), "an answer".into()]) };
        r.extend(after);
        let (db, m, core) = start_alpha(name, r);
        let (mut stream, mut body) = (
            send(&core, "alpha", "Tidy the folder.").await,
            String::new(),
        );
        read(&mut stream, &mut body, Some("an answer")).await;
        let cards = on_person(&core).await;
        assert!(cards.len() == 1, "{cards:?}");
        stop_204(&core).await;
        read(&mut stream, &mut body, None).await;
        ev_end(&frames(&body), "run.cancelled done");
        assert!(turns(&db).await == ["interrupted"]);
        (db, m, core, cards[0].clone())
    };
    let closed = async |core: &Core, id: &str, ans: Value| {
        assert!(on_person(core).await.is_empty());
        let ended = item_json(core, id).await;
        assert!(
            ended["state"] == "done"
                && ended["todo"]["answered_by"] == "core"
                && ended["todo"]["answer"].is_null()
        );
        let (st, err) = answer_card(core, id, ans).await;
        assert!(st == 409 && err["error"]["code"] == "not_open");
    };
    // 1. Approval card closed and late approve gives no grant.
    {
        let cmd = r#"chmod 777 no-such-file; echo run >> "$TMPDIR/ran""#;
        let c = ("call_find", "bash", json!({"command": cmd}));
        let (db, m, core, card) = stopped(
            "talk_stop_approval_card",
            c,
            rs! { bash("call_again", cmd), says("I asked again.") },
        )
        .await;
        assert!(card["todo"]["options"] == json!(["approve", "reject"]));
        closed(&core, vs(&card, "id"), json!({"option": "approve"})).await;
        assert!(
            db_cnt(&db, "permissions.call_grants").await == 0
                && turns(&db).await == ["interrupted"]
        );
        say_ok(&core, "Go on.").await;
        let (id, res) = results(&last_body(&m)).pop().unwrap();
        assert!(
            id == "call_again"
                && res.contains(CARD)
                && !in_scratch(&core.home, "ran").is_some_and(|r| r.exists())
        );
        let again = on_person(&core).await;
        assert!(again.len() == 1 && again[0]["id"] != card["id"]);
    }
    // 2. Question card closed and late answer starts no turn.
    {
        let (db, m, core, card) = stopped(
            "talk_stop_question_card",
            (
                "call_ask",
                "clarify",
                json!({"question": "Which day?", "recommend": "Monday", "reason": "Everyone is free on Monday."}),
            ),
            vec![],
        )
        .await;
        assert!(card["title"] == "Which day?");
        closed(&core, vs(&card, "id"), json!({"text": "Friday"})).await;
        assert!(turns(&db).await == ["interrupted"] && m.requests().len() == 2);
    }
    // 3. Next turn tells model question is withdrawn, once.
    {
        let (_db, m, core, _card) = stopped(
            "talk_stop_card_withdrawn",
            (
                "call_ask",
                "clarify",
                json!({"question": "Which day?", "recommend": "Monday", "reason": "Everyone is free on Monday."}),
            ),
            rs! { says("Noted."), says("Yes.") },
        )
        .await;
        let next = say_ok(&core, "Never mind.").await;
        let told = heard(
            requests(&m)[2].last().unwrap(),
            &next[1].data["user_message"]["content"],
        );
        has! { &told; "they are withdrawn, no answer to them will come" };
        assert!(told.ends_with("\n- Which day?"), "{told}");
        let later = say(&core, "Are you there?").await;
        lacks! { &heard(requests(&m)[3].last().unwrap(), &later[1].data["user_message"]["content"]); "withdrawn" };
    }
}
