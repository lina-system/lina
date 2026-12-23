use tokio_postgres::NoTls;

use crate::common::*;
use crate::opening;

const SHED: &str = "The shed is blue.";
const DOOR: &str = "The door faces south.";
const ROOF: &str = "The roof stays tin.";
const GREEN: &str = "Paint the door green.";
const GATE: &str = "The gate stays shut.";
const BECAUSE: &str = "The neighbour's dog runs loose.";
const HELD: &str = "judgement to-dos are at the ceiling";

async fn decide(s: &Store, goal: GoalId, sentence: &str, tier: i16, why: Option<&str>) -> i64 {
    let sql = "INSERT INTO goals.decisions (goal_id, agent, sentence, origin, tier, why)
        SELECT goal_id, agent, $2, 'agent', $3, $4 FROM goals.goals WHERE goal_id = $1 RETURNING decision_id";
    q1(s, sql, &[&goal.0, &sentence, &tier, &why]).await
}

/// A judgement as a goal's end opened one before lina#615: keep or change, keep recommended, no wait.
async fn earlier_end_to_do(s: &Store, goal: GoalId, decision: i64, what: &str) -> Uuid {
    let (once, options) = (
        format!("decision:{decision}"),
        ["keep".to_owned(), "change".to_owned()],
    );
    let new = NewTodo {
        why: "",
        recommend: "keep",
        once_key: Some(&once),
        options: &options,
        judgement: true,
        ..new_todo(Some(goal), what)
    };
    open_todo(s, "alpha", new).await.0
}

async fn answer(core: &Core, todo: Uuid, body: Value) -> (u16, Value) {
    post_json(
        core,
        &format!("/goals/items/{todo}/answer"),
        Some(&body),
        false,
    )
    .await
}

#[tokio::test]
async fn setting_a_goal_done_opens_no_to_do_and_keeps_its_decisions() {
    let (db, s) = store("goal_end_no_todo").await;
    let (goal, _) = reviewed_goal(&s, "Paint the shed").await;
    decide(&s, goal, SHED, 3, None).await;
    decide(&s, goal, GATE, 3, Some(BECAUSE)).await;
    let dsql = "SELECT decision_id, sentence, tier, origin, coalesce(why, '') FROM goals.decisions WHERE goal_id = $1 ORDER BY decision_id";
    let decisions = async || -> Vec<(i64, String, i16, String, String)> {
        query(&s, dsql, &[&goal.0])
            .await
            .into_iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
            .collect()
    };
    let before = decisions().await;

    let m = keyed(vec![
        ("goal", done("The shed is painted.")),
        ("goal", text("Finish report: The shed is painted.")),
        ("app", text("It is done.")),
    ]);
    let _core = driver(&db, &m);
    wait_app_complete(&s).await;

    assert_eq!(goal_state(&s, goal).await, "done");
    assert_eq!(
        q1::<i64>(&s, "SELECT count(*) FROM goals.todos", &[]).await,
        0
    );
    assert_eq!(decisions().await, before);
}

#[tokio::test]
async fn an_end_whose_turn_had_not_begun_is_told_once_after_a_restart() {
    let (db, s) = store("goal_end_restart").await;
    let mut goals_done = Vec::new();
    for title in ["Paint the shed", "Mend the gate"] {
        let (goal, _, _) = open_goal(&s, "alpha", title, "do it well", &[]).await;
        assert!(
            shared(&s, async |tx| goals::goal_done(tx, goal, None, &[], &[])
                .await)
            .await
        );
        assert_eq!(goals::ends(&s, false).await.len(), 1);
        goals_done.push(goal);
    }
    // The second turn had begun. What it did is unknown, so it is not run again.
    let (owner, connection) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let begun = "UPDATE talk.turns SET state = 'running' WHERE turn_id =
        (SELECT turn_id FROM talk.messages WHERE native #>> '{ended,goal}' = $1::uuid::text)";
    assert_eq!(owner.execute(begun, &[&goals_done[1].0]).await.unwrap(), 1);

    let m = keyed(vec![
        ("app", text("The shed is painted.")),
        ("app", text("You are welcome.")),
    ]);
    let core = driver(&db, &m);
    until("the end was not told after the restart", async || {
        app_turns(&s).await == ["complete", "interrupted"]
    })
    .await;
    assert!(joined(&asked(&m, "app")[0]).contains("Paint the shed"));
    drop(core);

    let core = driver(&db, &m);
    talk(&core, "Thanks.").await;
    assert_eq!(
        app_turns(&s).await,
        ["complete", "interrupted", "complete"],
        "a second restart tells nothing again"
    );
    assert_eq!(asked(&m, "app").len(), 2);
}

#[tokio::test]
async fn an_end_the_person_stopped_is_not_told_after_a_restart() {
    let (db, s) = store("goal_end_stopped").await;
    let m = keyed(vec![("app", text("You are welcome."))]);
    let core = Core::start(&db, &m);
    let (goal, _, _) = open_goal(&s, "alpha", "Paint the shed", "do it well", &[]).await;
    assert!(
        shared(&s, async |tx| goals::goal_done(tx, goal, None, &[], &[])
            .await)
        .await
    );
    // Stored here, so the running core does not hold the turn and it is still queued when the core dies.
    assert_eq!(goals::ends(&s, false).await.len(), 1);
    let stop = http().post(format!("{}/alpha/talk/stop", core.agents));
    let response = stop.header("x-lina-token", TOKEN).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::NO_CONTENT);
    assert_eq!(app_turns(&s).await, ["queued"]);
    drop(core);

    let core = driver(&db, &m);
    talk(&core, "Thanks.").await;
    assert_eq!(app_turns(&s).await, ["interrupted", "complete"]);
    assert_eq!(asked(&m, "app").len(), 1);
}

/// The agent has no app conversation yet, so telling the end and taking the message both make it (lina#1726).
#[tokio::test]
async fn a_message_sent_while_a_goals_end_is_being_told_is_answered() {
    let (db, s) = store("goal_end_message").await;
    let (goal, _, _) = open_goal(&s, "alpha", "Paint the shed", "do it well", &[]).await;
    assert!(
        shared(&s, async |tx| goals::goal_done(tx, goal, None, &[], &[])
            .await)
        .await
    );
    let m = keyed(vec![("app", text("Noted."))]);
    let core = owner_core(&db, &m, "goal-end-message", false);
    // One connection, so its backend is the one that tells the end.
    let teller = Store::connect(&db.app_dsn(), 1).await.unwrap();
    let telling: i32 = q1(&teller, "SELECT pg_backend_pid()", &[]).await;
    let (owner, connection) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let lock = "SELECT pg_advisory_lock(hashtextextended('public.events', 0))";
    owner.execute(lock, &[]).await.unwrap();

    let message = async {
        let queued = "SELECT pg_backend_pid() = ANY(pg_blocking_pids($1))";
        until("the end did not wait for the event lock", async || {
            owner.query_one(queued, &[&telling]).await.unwrap().get(0)
        })
        .await;
        talk(&core, "Buy chairs.").await
    };
    let release = async {
        // The intake of a message holds the lock of its request key while it waits for the event lock.
        let queued = "SELECT EXISTS (SELECT FROM pg_locks w JOIN pg_locks h USING (pid)
            WHERE w.locktype = 'advisory' AND NOT w.granted AND h.locktype = 'advisory' AND h.granted
                AND pg_backend_pid() = ANY(pg_blocking_pids(w.pid)))";
        until("the message did not wait for the event lock", async || {
            owner.query_one(queued, &[]).await.unwrap().get(0)
        })
        .await;
        let unlock = "SELECT pg_advisory_unlock(hashtextextended('public.events', 0))";
        owner.execute(unlock, &[]).await.unwrap();
    };
    let (told, _, ()) = tokio::join!(goals::ends(&teller, false), message, release);
    assert_eq!(told.len(), 1, "the goal's end was not told");
    assert_eq!(app_turns(&s).await.len(), 2);
}

#[tokio::test]
async fn a_to_do_an_earlier_goal_end_opened_does_not_hold_a_new_goal() {
    let (_db, s) = store("goal_end_ceiling").await;
    set_ceiling(&s, 1).await;
    let (ended, _, _) = open_goal(&s, "alpha", "Paint the shed", "do it well", &[]).await;
    let id = decide(&s, ended, SHED, 3, None).await;
    earlier_end_to_do(&s, ended, id, SHED).await;

    let (next, _, _) = open_goal(&s, "alpha", "Fix the gate", "do it well", &[]).await;
    reads(&s, next, Reading::Running, &["plan"]).await;

    let ordinary = NewTodo {
        why: "The finish waits on it.",
        judgement: true,
        ..new_todo(None, "Which wood?")
    };
    open_todo(&s, "alpha", ordinary).await;
    reads(&s, next, Reading::NotStarted, &[HELD]).await;
}

#[tokio::test]
async fn a_to_do_an_earlier_goal_end_opened_still_takes_the_persons_answer() {
    let (db, s) = store("goal_end_answer").await;
    let (goal, _, _) = open_goal(&s, "alpha", "Paint the shed", "do it well", &[]).await;
    let mut todos = Vec::new();
    for what in [SHED, DOOR, ROOF] {
        let id = decide(&s, goal, what, 3, None).await;
        todos.push((id, what));
    }
    let line = "The work stands.";
    assert!(
        shared(&s, async |tx| goals::goal_done(
            tx,
            goal,
            Some(line),
            &[],
            &[]
        )
        .await)
        .await
    );
    let mut ids = Vec::new();
    for (id, what) in todos {
        ids.push(earlier_end_to_do(&s, goal, id, what).await);
    }
    let (shed, door, roof) = (ids[0], ids[1], ids[2]);
    let m = keyed(vec![
        ("app", text("It is done.")),
        ("app", text("The door stays.")),
        ("app", text("The roof stays.")),
    ]);
    let core = driver(&db, &m);
    wait_app_complete(&s).await;

    let (status, body) = answer(&core, shed, json!({"rest": "as_recommended"})).await;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"].as_str(), Some("judgement"));
    assert_eq!(todo_state(&s, shed).await, "open");

    let mine = async || -> Vec<(String, i16, String, Uuid)> {
        let q = "SELECT origin, tier, sentence, todo_id FROM goals.decisions WHERE goal_id = $1 AND origin = 'person' ORDER BY decision_id";
        query(&s, q, &[&goal.0])
            .await
            .into_iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
            .collect()
    };
    assert_eq!(answer(&core, shed, json!({"option": "keep"})).await.0, 200);
    assert_eq!(todo_state(&s, shed).await, "done");
    assert_eq!(app_turns(&s).await, ["complete"]);
    assert_eq!(
        mine().await,
        [("person".into(), 3, format!("{SHED} -> keep"), shed)]
    );

    let changes = [
        (
            door,
            json!({"option": "change"}),
            format!("My answer to \"{DOOR}\": change"),
            format!("{DOOR} -> change"),
        ),
        (
            roof,
            json!({"text": GREEN}),
            GREEN.to_owned(),
            format!("{ROOF} -> {GREEN}"),
        ),
    ];
    for (idx, (todo, body, needle, sentence)) in changes.into_iter().enumerate() {
        assert_eq!(answer(&core, todo, body).await.0, 200);
        let turn = idx + 1;
        until("the answer was not carried", async || {
            let turns = app_turns(&s).await;
            turns.len() == turn + 1 && turns[turn] == "complete"
        })
        .await;
        let carried: String = messages(&asked(&m, "app")[turn])
            .iter()
            .map(opening::text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(carried.contains(&needle), "{carried}");
        assert_eq!(mine().await[turn], ("person".into(), 3, sentence, todo));
    }
}
