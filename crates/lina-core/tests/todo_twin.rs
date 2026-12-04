//! The same decision opened twice is one to-do (lina#1589). Opened by an agent and by a session of one of its goals, in
//! either order, it is the goal's: the goal waits on the person, its task is held, and the answer goes to the goal
//! alone. Two tasks of one goal that wait on it have a to-do each, each ended by its own answer. An agent's to-do of no
//! goal and a goal's, both already open, end together on an answer to either, each opener told as for its own.

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, GoalId, NewTask, NewTodo, Reading, TaskId, TaskKind};
use magpie::{Magpie, Reply, Request};
use reqwest::StatusCode;
use serde_json::{Value, json};
use server::{Core, GOAL_DRIVER_ON, TOKEN};
use support::Database;
use uuid::Uuid;

const WHAT: &str = "싱글 발매일을 12월 11일과 12월 18일 중에서 정하기";
const EARLIER: &str = "12월 11일";
const LATER: &str = "12월 18일";
const GOAL: &str = "발매 마감 일정 조사";

/// The goal session's requests offer `plan`; every other request is the conversation's.
fn session(request: &Request) -> &'static str {
    let tools = request.body["tools"].as_array();
    if tools.is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "plan")) {
        "goal"
    } else {
        "app"
    }
}

fn call(name: &str, arguments: Value) -> Reply {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let id = format!("call-{}", NEXT.fetch_add(1, Ordering::Relaxed));
    Reply::Calls(vec![(id, name.to_owned(), arguments)])
}

fn text(words: &str) -> Reply {
    Reply::Stream(vec![words.to_owned()], None)
}

fn decision(due: &str) -> Value {
    json!({"what": WHAT, "why": "The release plan waits on it.", "recommend": "12월 11일",
           "options": ["12월 11일", LATER], "due": due})
}

fn last(request: &Request) -> &Value {
    request.body["messages"].as_array().unwrap().last().unwrap()
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while !done().await {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn store(name: &str) -> (Database, Store) {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    (database, store)
}

/// Each to-do of alpha, oldest first: its id, state, answer and goal.
async fn todos(store: &Store) -> Vec<(Uuid, String, Option<String>, Option<Uuid>)> {
    store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT todo_id, state, answer, goal_id FROM work.todos ORDER BY created_at, todo_id",
                    &[],
                )
                .await?;
            Ok(rows
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
                .collect())
        })
        .await
        .unwrap()
}

/// alpha's open goal in a conversation of kind goal, with one planned task, and a to-do on that task when `held` names
/// one, so the driver queues no run before the test's opens.
async fn goal(store: &Store, held: &str) -> (GoalId, Uuid, TaskId) {
    let agent = AgentId::new("alpha");
    let conversation: Uuid = store
        .scoped(&agent, async |transaction| {
            Ok(transaction
                .query_one(
                    "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), 'alpha', 'goal', 'You drive one goal of alpha.')
                     RETURNING conversation_id",
                    &[],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    let options = [EARLIER.to_owned(), LATER.to_owned()];
    store
        .shared(async |transaction| {
            let goal = work::goal_open(
                transaction,
                &agent,
                conversation,
                GOAL,
                "Find each deadline.",
                None,
            )
            .await?;
            let task = NewTask {
                title: "Book the release".to_owned(),
                done_when: "The release is booked".to_owned(),
                kind: TaskKind::Other { doer: None },
                brief: "Book the release on the date.".to_owned(),
                skills: Vec::new(),
                tool: Some("claude".to_owned()),
                after: Vec::new(),
            };
            let task = work::plan_change(transaction, goal, &[task], &[]).await?[0];
            let new = NewTodo {
                goal: Some(goal),
                task: Some(task),
                what: held,
                why: "The release plan waits on it.",
                recommend: EARLIER,
                material: "",
                once_key: None,
                options: if held == WHAT { &options } else { &[] },
                due: None,
                judgement: false,
            };
            work::todo_open(transaction, &agent, new).await?;
            Ok((goal, conversation, task))
        })
        .await
        .unwrap()
}

async fn talk(core: &Core, message: &str) {
    let response = reqwest::Client::new()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": message}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response
            .text()
            .await
            .unwrap()
            .contains("event: run.completed")
    );
}

async fn answer(core: &Core, todo: Uuid, body: Value) {
    let api = core.agents.strip_suffix("/agents").unwrap();
    let response = reqwest::Client::new()
        .post(format!("{api}/work/items/{todo}/answer"))
        .header("x-hermes-session-token", TOKEN)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

fn asked(magpie: &Magpie, of: &str) -> usize {
    magpie
        .requests()
        .iter()
        .filter(|request| session(request) == of)
        .count()
}

/// One value of the shared read of `sql` with the one parameter `id`.
async fn one<T: for<'a> tokio_postgres::types::FromSql<'a>>(
    store: &Store,
    sql: &str,
    id: Uuid,
) -> T {
    store
        .shared(async |transaction| Ok(transaction.query_one(sql, &[&id]).await?.get(0)))
        .await
        .unwrap()
}

/// The one open decision of the goal: its id, goal, task and whether it is a judgement.
async fn decision_row(store: &Store) -> (Uuid, Option<Uuid>, Option<Uuid>, bool) {
    store
        .shared(async |transaction| {
            let row = transaction
                .query_one(
                    "SELECT todo_id, goal_id, task_id, judgement FROM work.todos WHERE what = $1",
                    &[&WHAT],
                )
                .await?;
            Ok((row.get(0), row.get(1), row.get(2), row.get(3)))
        })
        .await
        .unwrap()
}

/// The goal reads waiting on the person for the decision, its task waits on it and has no run.
async fn held(store: &Store, goal: GoalId, task: TaskId) {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let stand = store
            .shared(async |transaction| work::stand(transaction, goal).await)
            .await
            .unwrap()
            .unwrap();
        if stand.reading == Reading::Waiting && stand.detail == [WHAT] {
            break;
        }
        assert!(Instant::now() < deadline, "{stand:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let state: String = one(
        store,
        "SELECT state FROM work.items WHERE item_id = $1",
        task.0,
    )
    .await;
    assert_eq!(state, "waiting");
    let runs: i64 = one(
        store,
        "SELECT count(*) FROM work.runs WHERE task_id = $1",
        task.0,
    )
    .await;
    assert_eq!(runs, 0);
}

/// After the answer: the task runs with the answer in its brief, the goal's session has one turn admitted since the
/// answer, whose digest holds it, and the agent's own conversation is not asked. A second wake can be admitted only
/// once the first turn has ended, on a later pass.
async fn answered_to_the_goal(store: &Store, magpie: &Magpie, goal: GoalId, task: TaskId) {
    let app_asked = asked(magpie, "app");
    until("the task was not released", async || {
        one::<i64>(
            store,
            "SELECT count(*) FROM work.runs WHERE task_id = $1",
            task.0,
        )
        .await
            == 1
    })
    .await;
    let brief: String = one(
        store,
        "SELECT brief FROM work.runs WHERE task_id = $1",
        task.0,
    )
    .await;
    assert!(brief.contains(&format!("{WHAT} -> {LATER}")), "{brief}");
    let decided: String = one(
        store,
        "SELECT string_agg(sentence, '|') FROM work.decisions WHERE goal_id = $1",
        goal.0,
    )
    .await;
    assert!(decided.contains(&format!("{WHAT} -> {LATER}")), "{decided}");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(asked(magpie, "app"), app_asked);
    let agent = AgentId::new("alpha");
    let (turns, digest): (i64, String) = store
        .scoped(&agent, async |transaction| {
            let row = transaction
                .query_one(
                    "SELECT count(DISTINCT t.turn_id), coalesce(string_agg(m.content, '' ORDER BY t.seq), '')
                     FROM memory.turns t
                     JOIN work.goals g ON g.conversation_id = t.conversation_id
                     JOIN memory.messages m ON m.turn_id = t.turn_id
                     WHERE g.goal_id = $1 AND strpos(m.content, $2) > 0
                       AND t.created_at >= (SELECT state_at FROM work.todos WHERE what = $3)",
                    &[
                        &goal.0,
                        &"Why you are woken: a to-do of this goal was answered",
                        &WHAT,
                    ],
                )
                .await?;
            Ok((row.get(0), row.get(1)))
        })
        .await
        .unwrap();
    assert_eq!(turns, 1, "{digest}");
    assert!(digest.contains(&format!("{WHAT} -> {LATER}")), "{digest}");
}

/// The agent leaves the decision open in its conversation, then the goal's session opens it on its task: the one
/// to-do becomes the goal's, on the task, and stays the judgement the agent made it.
#[tokio::test]
async fn a_goal_opening_its_agents_decision_takes_that_todo_onto_its_task() {
    let (database, store) = store("todo_twin_goal_second").await;
    let other = "Is the budget fixed?";
    let (goal, _, task) = goal(&store, other).await;
    let mut agents = decision("2026-12-04");
    agents["judgement"] = json!(true);
    let mut goals = decision("2026-12-05");
    goals["task"] = json!(1);
    let magpie = Magpie::keyed(
        session,
        vec![
            ("app", call("todo_open", agents)),
            (
                "app",
                call("goal_tell", json!({"goal": goal.0.to_string()})),
            ),
            ("app", text("I left the date to you and told the goal.")),
            ("goal", call("todo_open", goals)),
            ("goal", text("The booking waits on the date.")),
            ("goal", text("The budget is fixed.")),
            ("goal", text("The date is set.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    talk(
        &core,
        "Leave the release date to me, and book it once I pick.",
    )
    .await;
    until(
        "the goal session did not read its call's result",
        async || asked(&magpie, "goal") == 2,
    )
    .await;

    let (todo, on_goal, on_task, judgement) = decision_row(&store).await;
    assert_eq!(
        (on_goal, on_task, judgement),
        (Some(goal.0), Some(task.0), true)
    );
    let result = last(
        magpie
            .requests()
            .iter()
            .rfind(|request| session(request) == "goal")
            .unwrap(),
    )
    .clone();
    let result: Value = serde_json::from_str(result["content"].as_str().unwrap()).unwrap();
    assert_eq!(result, json!({"todo": todo}));
    let budget: Uuid = store
        .shared(async |transaction| {
            Ok(transaction
                .query_one("SELECT todo_id FROM work.todos WHERE what = $1", &[&other])
                .await?
                .get(0))
        })
        .await
        .unwrap();
    answer(&core, budget, json!({"text": "Yes."})).await;
    // The budget's answer wakes the session on its own; answered alone, the decision's wake cannot fold into it.
    until(
        "the goal session was not woken for the budget",
        async || asked(&magpie, "goal") == 3,
    )
    .await;
    held(&store, goal, task).await;

    answer(&core, todo, json!({"option": LATER})).await;
    answered_to_the_goal(&store, &magpie, goal, task).await;
}

/// The goal's session left the decision open on its task, then the agent opens it in its conversation: the agent gets
/// the goal's to-do, unchanged but for the judgement it marks.
#[tokio::test]
async fn an_agent_opening_its_goals_decision_gets_the_goals_todo() {
    let (database, store) = store("todo_twin_agent_second").await;
    let (goal, _, task) = goal(&store, WHAT).await;
    let (todo, ..) = decision_row(&store).await;
    let mut agents = decision("2026-12-04");
    agents["judgement"] = json!(true);
    let magpie = Magpie::keyed(
        session,
        vec![
            ("app", call("todo_open", agents)),
            ("app", text("The date is yours.")),
            ("goal", text("The date is set.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    talk(&core, "Leave the release date to me.").await;

    assert_eq!(
        decision_row(&store).await,
        (todo, Some(goal.0), Some(task.0), true)
    );
    let result = last(&magpie.requests()[1]).clone();
    let result: Value = serde_json::from_str(result["content"].as_str().unwrap()).unwrap();
    assert_eq!(result, json!({"todo": todo}));
    held(&store, goal, task).await;

    answer(&core, todo, json!({"option": LATER})).await;
    answered_to_the_goal(&store, &magpie, goal, task).await;
}

/// One goal, one answer: the held task is released with the answer in its run, and the goal's session is woken once.
#[tokio::test]
async fn an_answer_releases_the_held_task_and_wakes_the_goal_once() {
    let (database, store) = store("todo_twin_wakes_once").await;
    let (goal, _, task) = goal(&store, WHAT).await;
    let (todo, ..) = decision_row(&store).await;
    let magpie = Magpie::keyed(session, vec![("goal", text("The date is set."))]);
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    held(&store, goal, task).await;
    answer(&core, todo, json!({"option": LATER})).await;
    answered_to_the_goal(&store, &magpie, goal, task).await;
}

#[tokio::test]
async fn an_answer_to_one_of_two_same_decisions_ends_both_and_tells_each_opener() {
    let (database, store) = store("todo_twin_answer").await;
    let agent = AgentId::new("alpha");
    let conversation: Uuid = store
        .scoped(&agent, async |transaction| {
            Ok(transaction
                .query_one(
                    "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), 'alpha', 'goal', 'You drive one goal of alpha.')
                     RETURNING conversation_id",
                    &[],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    let options = ["12월 11일".to_owned(), LATER.to_owned()];
    let (goal, goals) = store
        .shared(async |transaction| {
            let goal = work::goal_open(
                transaction,
                &agent,
                conversation,
                "발매 마감 일정 조사",
                "",
                None,
            )
            .await?;
            let mut opened = Vec::new();
            for goal in [None, Some(goal)] {
                let new = NewTodo {
                    goal,
                    task: None,
                    what: WHAT,
                    why: "The release plan waits on it.",
                    recommend: "12월 11일",
                    material: "",
                    once_key: None,
                    options: &options,
                    due: None,
                    judgement: false,
                };
                opened.push(work::todo_open(transaction, &agent, new).await?.unwrap());
            }
            Ok((goal, opened[1]))
        })
        .await
        .unwrap();
    let magpie = Magpie::start(vec![text("The 18th it is.")]);
    let core = Core::start(&database, &magpie);

    let api = core.agents.strip_suffix("/agents").unwrap();
    let response = reqwest::Client::new()
        .post(format!("{api}/work/items/{}/answer", goals.0))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"option": LATER}))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let todos = todos(&store).await;
    assert_eq!(todos.len(), 2);
    for (_, state, answer, _) in &todos {
        assert_eq!((state.as_str(), answer.as_deref()), ("done", Some(LATER)));
    }
    let decided: Vec<(String, Option<Uuid>)> = store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT sentence, todo_id FROM work.decisions WHERE goal_id = $1",
                    &[&goal.0],
                )
                .await?;
            Ok(rows.iter().map(|row| (row.get(0), row.get(1))).collect())
        })
        .await
        .unwrap();
    assert_eq!(decided, vec![(format!("{WHAT} -> {LATER}"), Some(goals.0))]);
    until("the agent was not told", async || {
        magpie.requests().len() == 1
    })
    .await;
    let words = format!("My answer to \"{WHAT}\": {LATER}");
    let sent = magpie.requests()[0].body["messages"].clone();
    assert!(
        sent.as_array()
            .unwrap()
            .iter()
            .any(|message| message["role"] == "user"
                && message["content"]
                    .as_str()
                    .unwrap_or_default()
                    .contains(&words)),
        "{sent}"
    );
}

#[tokio::test]
async fn a_decision_opened_again_as_a_judgement_is_one_that_rest_leaves_open() {
    let (database, store) = store("todo_twin_judgement").await;
    let mut judged = decision("2026-12-05");
    judged["judgement"] = json!(true);
    let magpie = Magpie::start(vec![
        call("todo_open", decision("2026-12-04")),
        call("todo_open", judged),
        text("The date is yours."),
    ]);
    let core = Core::start(&database, &magpie);
    let response = reqwest::Client::new()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": "Leave the release date to me."}))
        .send()
        .await
        .unwrap();
    assert!(
        response
            .text()
            .await
            .unwrap()
            .contains("event: run.completed")
    );
    let [(todo, ..)] = <[_; 1]>::try_from(todos(&store).await).unwrap();

    let api = core.agents.strip_suffix("/agents").unwrap();
    let response = reqwest::Client::new()
        .post(format!("{api}/work/items/{todo}/answer"))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"rest": "as_recommended"}))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let refusal: Value = response.json().await.unwrap();
    assert_eq!(refusal["error"]["code"], "judgement", "{refusal}");
    let [(_, state, ..)] = <[_; 1]>::try_from(todos(&store).await).unwrap();
    assert_eq!(state, "open");
}

/// One goal opens the decision for two of its tasks: two to-dos, and each task waits for its own answer.
#[tokio::test]
async fn a_decision_two_tasks_of_a_goal_wait_on_is_one_todo_for_each_task() {
    let (database, store) = store("todo_twin_two_tasks").await;
    let agent = AgentId::new("alpha");
    let other = "Is the budget fixed?";
    let (goal, first, second) = {
        let (goal, _, first) = goal(&store, WHAT).await;
        let second = store
            .shared(async |transaction| {
                let task = NewTask {
                    title: "Announce the release".to_owned(),
                    done_when: "The release is announced".to_owned(),
                    kind: TaskKind::Other { doer: None },
                    brief: "Announce the release on the date.".to_owned(),
                    skills: Vec::new(),
                    tool: Some("claude".to_owned()),
                    after: Vec::new(),
                };
                let task = work::plan_change(transaction, goal, &[task], &[]).await?[0];
                let new = NewTodo {
                    goal: Some(goal),
                    task: Some(task),
                    what: other,
                    why: "The announcement waits on it.",
                    recommend: "Yes",
                    material: "",
                    once_key: None,
                    options: &[],
                    due: None,
                    judgement: false,
                };
                work::todo_open(transaction, &agent, new).await?;
                Ok(task)
            })
            .await
            .unwrap();
        (goal, first, second)
    };
    let mut goals = decision("2026-12-05");
    goals["task"] = json!(2);
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "app",
                call("goal_tell", json!({"goal": goal.0.to_string()})),
            ),
            ("app", text("I told the goal.")),
            ("goal", call("todo_open", goals)),
            ("goal", text("The announcement waits on the date too.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    talk(&core, "The announcement waits on the release date as well.").await;
    until(
        "the goal session did not read its call's result",
        async || asked(&magpie, "goal") == 2,
    )
    .await;
    let budget: Uuid = store
        .shared(async |transaction| {
            Ok(transaction
                .query_one("SELECT todo_id FROM work.todos WHERE what = $1", &[&other])
                .await?
                .get(0))
        })
        .await
        .unwrap();
    answer(&core, budget, json!({"text": "Yes."})).await;

    // The answer to the other to-do is a commit the driver passes on within its gap.
    tokio::time::sleep(Duration::from_secs(2)).await;
    for task in [first, second] {
        let state: String = one(
            &store,
            "SELECT state FROM work.items WHERE item_id = $1",
            task.0,
        )
        .await;
        let runs: i64 = one(
            &store,
            "SELECT count(*) FROM work.runs WHERE task_id = $1",
            task.0,
        )
        .await;
        assert_eq!((state.as_str(), runs), ("waiting", 0), "{task:?}");
    }

    let rows: Vec<(Uuid, Uuid)> = store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT todo_id, task_id FROM work.todos WHERE what = $1 ORDER BY created_at, todo_id",
                    &[&WHAT],
                )
                .await?;
            Ok(rows.iter().map(|row| (row.get(0), row.get(1))).collect())
        })
        .await
        .unwrap();
    assert_eq!(
        rows.iter().map(|row| row.1).collect::<Vec<_>>(),
        vec![first.0, second.0]
    );
    let runs = async |task: TaskId| -> i64 {
        one(
            &store,
            "SELECT count(*) FROM work.runs WHERE task_id = $1",
            task.0,
        )
        .await
    };

    answer(&core, rows[0].0, json!({"option": LATER})).await;
    until("the first task was not released", async || {
        runs(first).await == 1
    })
    .await;
    // The release is a commit the driver passes on within its gap.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let state: String = one(
        &store,
        "SELECT state FROM work.todos WHERE todo_id = $1",
        rows[1].0,
    )
    .await;
    assert_eq!((state.as_str(), runs(second).await), ("open", 0));

    answer(&core, rows[1].0, json!({"option": LATER})).await;
    until("the second task was not released", async || {
        runs(second).await == 1
    })
    .await;
}
