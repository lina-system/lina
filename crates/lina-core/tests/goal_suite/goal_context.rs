use crate::common::*;
use tokio_postgres::NoTls;

const CHANGE: &str = "Only vendors that deliver to Berlin.";
const DECISION: &str = "Compare prices in euros.";

fn refusal() -> Reply {
    Reply::Status(400, r#"{"error":{"code":"context_length_exceeded","message":"maximum context length exceeded"}}"#.into())
}

#[derive(Clone, Copy, PartialEq)]
enum Case {
    Pressure,
    Refusal,
    NoGain,
    Stop,
}

async fn replay(name: &str, case: Case) {
    let (db, s) = store(name).await;
    let (owner, conn) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    owner
        .execute(
            "UPDATE world.agents SET context_window = 32000 WHERE agent_id = 'alpha'",
            &[],
        )
        .await
        .unwrap();
    let spec = NewTask {
        done_when: (0..500).map(|i| format!("Check invoice {i}. ")).collect(),
        ..new_task("Collect vendors", other())
    };
    let (goal, conv, _) = open_goal(
        &s,
        "alpha",
        "Find vendors",
        "Which wood remains undecided?",
        &[spec],
    )
    .await;
    let (decision, release) = held("plan", json!({"decided":[{"said":DECISION,"tier":2}]}));
    let mut replies = vec![
        ("app", goal_tell(goal)),
        ("app", text("Noted.")),
        ("goal", decision),
        ("app", goal_tell(goal)),
        ("app", text("Updated.")),
    ];
    for page in 0..10 {
        let p = if page == 9 && case == Case::Pressure {
            25_000
        } else {
            16_000 + 200 * page
        };
        replies.push((
            "goal",
            Reply::Asked(
                vec![(
                    format!("page_{page}"),
                    "plan".into(),
                    json!({"read":1,"at":650*page}),
                )],
                json!({"prompt_tokens":p,"completion_tokens":10,"total_tokens":p+10}),
            ),
        ));
    }
    let refused = case != Case::Pressure;
    if refused {
        replies.push(("goal", refusal()));
    }
    let (late_call, late) = held(
        "plan",
        json!({"decided":[{"said":"Late comparison.","tier":2}]}),
    );
    match case {
        Case::Stop => replies.push(("goal", late_call)),
        // A failed delivery wakes the goal again. Distinguish that fresh turn from another retry.
        Case::NoGain => {
            replies.extend([("goal", refusal()), ("goal", text("Received the change."))])
        }
        _ => replies.extend([
            ("goal", text("Compared the invoices.")),
            ("app", goal_tell(goal)),
            ("app", text("Passed on.")),
            ("goal", text("One short wake.")),
        ]),
    }
    let m = keyed(replies);
    let core = driver(&db, &m);
    reads(&s, goal, Reading::Waiting, &["queued: Collect vendors"]).await;
    talk(&core, "Compare delivery times.").await;
    wait_asked(&m, "goal", 1).await;
    talk(&core, CHANGE).await;
    release.send(()).unwrap();
    let count = 12 + usize::from(refused);
    let total = count + usize::from(case == Case::NoGain);
    wait_asked(&m, "goal", total).await;
    if case == Case::Stop {
        let stop = http()
            .post(format!("{}/alpha/talk/stop", core.agents))
            .header("x-lina-token", TOKEN);
        assert_eq!(
            stop.send().await.unwrap().status(),
            reqwest::StatusCode::NO_CONTENT
        );
        late.send(()).unwrap();
    }
    wait_settled(&s, conv).await;
    let requests = asked(&m, "goal");
    assert_eq!(requests.len(), total);
    let sizes: Vec<_> = requests[..count]
        .iter()
        .map(|r| r.body.to_string().len())
        .collect();
    assert!(sizes[..11].windows(2).all(|w| w[0] < w[1]), "{sizes:?}");
    let states: Vec<String> = scol1(
        &s,
        "alpha",
        "SELECT state FROM talk.turns WHERE conversation_id=$1 ORDER BY seq",
        &[&conv],
    )
    .await;
    assert_eq!(
        states,
        match case {
            Case::NoGain => &["failed", "complete"][..],
            Case::Stop => &["interrupted"][..],
            _ => &["complete"][..],
        }
    );
    assert!(sizes[0] < 32_000 * 4);
    assert!(sizes.last().unwrap() < &sizes[10], "{sizes:?}");
    let last = joined(&requests[count - 1]);
    for needle in [CHANGE, "Which wood", "msg:", "Check invoice"] {
        assert!(last.contains(needle), "missing {needle}");
    }
    assert_eq!(
        q1::<i64>(
            &s,
            "SELECT count(*) FROM goals.decisions WHERE goal_id=$1 AND sentence=$2",
            &[&goal.0, &DECISION]
        )
        .await,
        1
    );
    let sql = "SELECT c.failed FROM public.model_calls c JOIN talk.turns t USING(turn_id) WHERE t.conversation_id=$1 AND c.purpose='goal_turn' ORDER BY c.call_id";
    let calls: Vec<bool> = scol1(&s, "alpha", sql, &[&conv]).await;
    assert_eq!(calls.len(), requests.len());
    assert_eq!(
        sq1::<i64>(
            &s,
            "alpha",
            "SELECT count(*) FROM talk.session_lines WHERE conversation_id=$1",
            &[&conv]
        )
        .await,
        0
    );
    let pages = "SELECT uid FROM talk.messages WHERE conversation_id=$1 AND role='tool' AND tool_call_id LIKE 'page_%'";
    let results: Vec<String> = scol1(&s, "alpha", pages, &[&conv.to_string()]).await;
    assert_eq!(results.len(), 10);
    for uid in results {
        assert!(last.contains(&format!("msg:{uid}")));
    }
    if case == Case::NoGain {
        assert_eq!(&calls[11..], &[true, true, false]);
        assert_eq!(messages(&requests[count]).len(), 1);
        assert!(joined(&requests[count]).contains(CHANGE));
        let cause: String = sq1(
            &s,
            "alpha",
            "SELECT cause FROM talk.turns WHERE conversation_id=$1 AND state='failed'",
            &[&conv],
        )
        .await;
        assert_eq!(cause, "refused");
    } else if case == Case::Stop {
        let late =
            "SELECT count(*) FROM goals.decisions WHERE goal_id=$1 AND sentence='Late comparison.'";
        assert_eq!(q1::<i64>(&s, late, &[&goal.0]).await, 0);
    } else {
        assert_eq!(
            calls.iter().filter(|&&failed| failed).count(),
            usize::from(refused)
        );
        talk(&core, "Add insurance.").await;
        wait_asked(&m, "goal", count + 1).await;
        wait_settled(&s, conv).await;
        let wakes = asked(&m, "goal");
        assert_eq!(wakes.len(), count + 1);
        assert_eq!(messages(&wakes[count]).len(), 1);
        assert!(joined(&wakes[count]).contains(DECISION));
        assert!(
            !json!(history(&core, "/agents/alpha/talk").await)
                .to_string()
                .contains("Check invoice")
        );
    }
}

// The high-usage request has armed the hold, but its tool result has not arrived.
async fn stop_before_the_cut() {
    let (db, s) = store("goal_stop_hold").await;
    let (owner, conn) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    owner
        .execute(
            "UPDATE world.agents SET context_window = 32000 WHERE agent_id = 'alpha'",
            &[],
        )
        .await
        .unwrap();
    let (_, conv, _) = open_goal(&s, "alpha", "Find vendors", "List vendors", &[]).await;
    let (release, gate) = std::sync::mpsc::channel();
    let mut first = Some(gate);
    let m = Magpie::answering(move |_| {
        let Some(gate) = first.take() else {
            return text("Unexpected continuation.");
        };
        gate.recv_timeout(std::time::Duration::from_secs(20))
            .unwrap();
        Reply::Asked(
            vec![("last_read".into(), "plan".into(), json!({"read":1}))],
            json!({"prompt_tokens":25000,"completion_tokens":10,"total_tokens":25010}),
        )
    });
    let core = driver(&db, &m);
    wait_asked(&m, "goal", 1).await;
    owner
        .batch_execute("BEGIN; LOCK TABLE goals.tasks IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    release.send(()).unwrap();
    until("plan read did not reach the hold", async || {
        owner.query_one("SELECT EXISTS(SELECT FROM pg_locks WHERE relation='goals.tasks'::regclass AND NOT granted AND mode='AccessShareLock')", &[]).await.unwrap().get(0)
    }).await;
    let stop = http()
        .post(format!("{}/alpha/talk/stop", core.agents))
        .header("x-lina-token", TOKEN);
    assert_eq!(
        stop.send().await.unwrap().status(),
        reqwest::StatusCode::NO_CONTENT
    );
    owner.batch_execute("COMMIT").await.unwrap();
    wait_settled(&s, conv).await;
    assert_eq!(asked(&m, "goal").len(), 1);
    assert_eq!(
        sq1::<String>(
            &s,
            "alpha",
            "SELECT state FROM talk.turns WHERE conversation_id=$1",
            &[&conv]
        )
        .await,
        "interrupted"
    );
}

#[tokio::test]
async fn a_goal_near_its_window_keeps_its_work() {
    replay("goal_pressure", Case::Pressure).await;
    replay("goal_stop_recovery", Case::Stop).await;
    stop_before_the_cut().await;
}

#[tokio::test]
async fn a_refused_goal_recovers_in_the_same_turn() {
    replay("goal_refused", Case::Refusal).await;
    replay("goal_no_gain", Case::NoGain).await;
}
