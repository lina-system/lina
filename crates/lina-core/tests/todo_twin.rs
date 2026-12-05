//! The same decision named twice is one to-do for the person (lina#1645). An agent that already keeps an open to-do with
//! a decision's choices is told of it and opens nothing until the call says `same_as` that to-do or `different`; the
//! title does not decide. Said the same by its conversation and a session of its goal, in either order, it is the
//! goal's one to-do with one card: the goal has the person's to-do open and the answer goes to the goal alone, and the
//! conversation's next step is told the answer. Said the same of another goal or task, it is a row of its own linked to
//! the first, and the answer to either ends both.

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, GoalId, NewTask, NewTodo, OpenedBy, Reading, Same, TaskId, TaskKind};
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
/// The same decision under another title.
const RETITLED: &str = "발매일 확정하기: 11일 아니면 18일";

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

fn decision(what: &str, due: &str) -> Value {
    json!({"what": what, "why": "The release plan waits on it.", "recommend": "12월 11일",
           "options": ["12월 11일", LATER], "due": due})
}

/// The model of both sessions: each takes its replies in order. A `todo_open` result that holds the call back is
/// answered with `retry`, the same call said to be `same_as` the to-do it was told of.
fn scripted(app: Vec<Reply>, goal: Vec<Reply>, retry: Value) -> Magpie {
    let (mut app, mut goal) = (VecDeque::from(app), VecDeque::from(goal));
    Magpie::answering(move |request| {
        if let Some(todo) = held_by(request) {
            let mut retry = retry.clone();
            retry["same_as"] = json!(todo);
            return call("todo_open", retry);
        }
        let queue = if session(request) == "goal" {
            &mut goal
        } else {
            &mut app
        };
        queue.pop_front().unwrap_or_else(|| text("Noted."))
    })
}

/// The to-do the request's last message, a tool result, says is already kept.
fn held_by(request: &Request) -> Option<Uuid> {
    let result: Value = serde_json::from_str(last(request)["content"].as_str()?).ok()?;
    result["held"][0]["todo"].as_str()?.parse().ok()
}

/// The last message of the `n`th request of a session, a tool result, as JSON.
fn result_of(magpie: &Magpie, of: &str, n: usize) -> Value {
    let requests: Vec<Request> = magpie
        .requests()
        .into_iter()
        .filter(|request| session(request) == of)
        .collect();
    serde_json::from_str(last(&requests[n])["content"].as_str().unwrap()).unwrap()
}

/// How many cards the person's chat holds for the to-do.
async fn cards(store: &Store, todo: Uuid) -> i64 {
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT count(*) FROM memory.messages WHERE native->'ref'->>'id' = $1::uuid::text",
                    &[&todo],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap()
}

/// The conversation's latest request carries a note that says the person answered the decision.
fn told_the_answer(magpie: &Magpie) {
    let requests = magpie.requests();
    let request = requests
        .iter()
        .rfind(|request| session(request) == "app")
        .unwrap();
    let words = format!("{WHAT} -> {LATER}");
    let messages = request.body["messages"].as_array().unwrap();
    assert!(
        messages.iter().any(|message| {
            let content = message["content"].as_str().unwrap_or_default();
            message["role"] == "user"
                && content.contains("The person answered:")
                && content.contains(&words)
        }),
        "{messages:?}"
    );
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

/// A conversation of kind goal for alpha.
async fn goal_conversation(store: &Store, agent: &AgentId) -> Uuid {
    store
        .scoped(agent, async |transaction| {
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
        .unwrap()
}

/// alpha's open goal in a conversation of kind goal, with one planned task, and a to-do on that task when `held` names
/// one, so the driver queues no run before the test's opens.
async fn goal(store: &Store, held: &str) -> (GoalId, Uuid, TaskId) {
    let agent = AgentId::new("alpha");
    let conversation = goal_conversation(store, &agent).await;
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
                None,
            )
            .await?;
            let task = NewTask {
                title: "Book the release".to_owned(),
                purpose: "Book the release".to_owned(),
                done_when: "The release is booked".to_owned(),
                kind: TaskKind::Other { doer: None },
                brief: "Book the release on the date.".to_owned(),
                skills: Vec::new(),
                tool: Some("claude".to_owned()),
                after: Vec::new(),
                needs: Default::default(),
                secrets: Vec::new(),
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
                held: false,
                opened_by: OpenedBy::Agent,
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
async fn held_on_the_person(store: &Store, goal: GoalId, task: TaskId) {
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

/// The agent leaves the decision open in its conversation, then the goal's session opens it on its task under another
/// title: told of the agent's to-do, it says same_as, and the one to-do becomes the goal's, on the task, with one card.
/// The answer wakes the goal once, and the conversation's next step is told it.
#[tokio::test]
async fn a_goal_naming_its_agents_decision_the_same_makes_it_the_goals_one_card() {
    let (database, store) = store("todo_twin_goal_second").await;
    let other = "Is the budget fixed?";
    let (goal, _, task) = goal(&store, other).await;
    let mut agents = decision(WHAT, "2026-12-04");
    agents["judgement"] = json!(true);
    let mut goals = decision(RETITLED, "2026-12-05");
    goals["task"] = json!(1);
    let magpie = scripted(
        vec![
            call("todo_open", agents),
            call("goal_tell", json!({"goal": goal.0.to_string()})),
            text("I left the date to you and told the goal."),
        ],
        vec![
            call("todo_open", goals.clone()),
            text("The booking waits on the date."),
            text("The budget is fixed."),
            text("The date is set."),
        ],
        goals,
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    talk(
        &core,
        "Leave the release date to me, and book it once I pick.",
    )
    .await;
    until(
        "the goal session did not read its retry's result",
        async || asked(&magpie, "goal") == 3,
    )
    .await;

    let (todo, on_goal, on_task, judgement) = decision_row(&store).await;
    assert_eq!(
        (on_goal, on_task, judgement),
        (Some(goal.0), Some(task.0), true)
    );
    // The budget to-do and the one decision.
    assert_eq!(todos(&store).await.len(), 2);
    assert_eq!(cards(&store, todo).await, 1);
    let held = result_of(&magpie, "goal", 1);
    assert_eq!(
        held["held"],
        json!([{"todo": todo, "what": WHAT, "where": "your conversation"}])
    );
    assert_eq!(result_of(&magpie, "goal", 2), json!({"todo": todo}));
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
        async || asked(&magpie, "goal") == 4,
    )
    .await;
    held_on_the_person(&store, goal, task).await;

    answer(&core, todo, json!({"option": LATER})).await;
    answered_to_the_goal(&store, &magpie, goal, task).await;
    talk(&core, "What did I decide?").await;
    told_the_answer(&magpie);
}

/// The goal's session left the decision open on its task, then the agent opens it in its conversation under another
/// title: told of the goal's to-do, it says same_as, and gets that to-do, unchanged but for the judgement it marks,
/// with no card of its own.
#[tokio::test]
async fn an_agent_naming_its_goals_decision_the_same_gets_the_goals_one_card() {
    let (database, store) = store("todo_twin_agent_second").await;
    let (goal, _, task) = goal(&store, WHAT).await;
    let (todo, ..) = decision_row(&store).await;
    let mut agents = decision(RETITLED, "2026-12-04");
    agents["judgement"] = json!(true);
    let magpie = scripted(
        vec![
            call("todo_open", agents.clone()),
            text("The date is yours."),
        ],
        vec![text("The date is set.")],
        agents,
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    talk(&core, "Leave the release date to me.").await;

    assert_eq!(
        decision_row(&store).await,
        (todo, Some(goal.0), Some(task.0), true)
    );
    assert_eq!(todos(&store).await.len(), 1);
    // The goal's to-do was set up with no card, and the agent's merged call makes none.
    assert_eq!(cards(&store, todo).await, 0);
    let held = result_of(&magpie, "app", 1);
    let place = format!("goal \"{GOAL}\" ({}), task 1", goal.0);
    assert_eq!(
        held["held"],
        json!([{"todo": todo, "what": WHAT, "where": place}])
    );
    assert_eq!(result_of(&magpie, "app", 2), json!({"todo": todo}));
    held_on_the_person(&store, goal, task).await;

    answer(&core, todo, json!({"option": LATER})).await;
    answered_to_the_goal(&store, &magpie, goal, task).await;
    talk(&core, "What did I decide?").await;
    told_the_answer(&magpie);
}

/// One goal, one answer: the held task is released with the answer in its run, and the goal's session is woken once.
#[tokio::test]
async fn an_answer_releases_the_held_task_and_wakes_the_goal_once() {
    let (database, store) = store("todo_twin_wakes_once").await;
    let (goal, _, task) = goal(&store, WHAT).await;
    let (todo, ..) = decision_row(&store).await;
    let magpie = Magpie::keyed(session, vec![("goal", text("The date is set."))]);
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    held_on_the_person(&store, goal, task).await;
    answer(&core, todo, json!({"option": LATER})).await;
    answered_to_the_goal(&store, &magpie, goal, task).await;
}

/// Two decisions with the same choices that the agent says are different are two to-dos, each with its card.
#[tokio::test]
async fn decisions_the_agent_says_are_different_are_two_todos() {
    let (database, store) = store("todo_twin_different").await;
    let mut other = decision(RETITLED, "2026-12-05");
    other["different"] = json!(true);
    let magpie = Magpie::start(vec![
        call("todo_open", decision(WHAT, "2026-12-04")),
        call("todo_open", other),
        text("Two dates to pick."),
    ]);
    let core = Core::start(&database, &magpie);
    talk(&core, "Leave both release dates to me.").await;

    let todos = todos(&store).await;
    assert_eq!(todos.len(), 2);
    for (todo, state, ..) in &todos {
        assert_eq!(state, "open");
        assert_eq!(cards(&store, *todo).await, 1);
        let same_as: Option<Uuid> = one(
            &store,
            "SELECT same_as FROM work.todos WHERE todo_id = $1",
            *todo,
        )
        .await;
        assert_eq!(same_as, None);
    }
}

/// Two goals of one agent name the decision the same: two rows, the later pointing at the first, and the answer to
/// either ends both and is each goal's decision.
#[tokio::test]
async fn an_answer_to_one_of_two_goals_same_decisions_ends_both() {
    let (database, store) = store("todo_twin_answer").await;
    let agent = AgentId::new("alpha");
    let options = [EARLIER.to_owned(), LATER.to_owned()];
    let (first_conversation, second_conversation) = (
        goal_conversation(&store, &agent).await,
        goal_conversation(&store, &agent).await,
    );
    let (goals, first, second) = store
        .shared(async |transaction| {
            let mut goals = Vec::new();
            for (title, conversation) in [
                (GOAL, first_conversation),
                ("발매 홍보 일정 조사", second_conversation),
            ] {
                goals.push(
                    work::goal_open(transaction, &agent, conversation, title, "", None, None)
                        .await?,
                );
            }
            let new = |goal: GoalId, what| NewTodo {
                goal: Some(goal),
                task: None,
                what,
                why: "The release plan waits on it.",
                recommend: EARLIER,
                material: "",
                once_key: None,
                options: &options,
                due: None,
                judgement: false,
                held: false,
                opened_by: OpenedBy::Agent,
            };
            let first = work::todo_open(transaction, &agent, new(goals[0], WHAT))
                .await?
                .unwrap();
            let Same::Opened(second) =
                work::todo_same(transaction, &agent, first, new(goals[1], RETITLED)).await?
            else {
                panic!("a to-do of another goal opens its own row");
            };
            Ok((goals, first, second))
        })
        .await
        .unwrap();
    let linked: Option<Uuid> = one(
        &store,
        "SELECT same_as FROM work.todos WHERE todo_id = $1",
        second.0,
    )
    .await;
    assert_eq!(linked, Some(first.0));
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);

    answer(&core, second.0, json!({"option": LATER})).await;

    let todos = todos(&store).await;
    assert_eq!(todos.len(), 2);
    for (_, state, answer, _) in &todos {
        assert_eq!((state.as_str(), answer.as_deref()), ("done", Some(LATER)));
    }
    let mut decided: Vec<(Uuid, String, Uuid)> = store
        .shared(async |transaction| {
            let rows = transaction
                .query("SELECT goal_id, sentence, todo_id FROM work.decisions", &[])
                .await?;
            Ok(rows
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2)))
                .collect())
        })
        .await
        .unwrap();
    decided.sort();
    let mut expected = vec![
        (goals[0].0, format!("{WHAT} -> {LATER}"), first.0),
        (goals[1].0, format!("{RETITLED} -> {LATER}"), second.0),
    ];
    expected.sort();
    assert_eq!(decided, expected);
}

/// An answer to a decision opened again as a judgement is one that `rest` leaves open.
#[tokio::test]
async fn a_decision_named_again_as_a_judgement_is_one_that_rest_leaves_open() {
    let (database, store) = store("todo_twin_judgement").await;
    let mut judged = decision(RETITLED, "2026-12-05");
    judged["judgement"] = json!(true);
    let magpie = scripted(
        vec![
            call("todo_open", decision(WHAT, "2026-12-04")),
            call("todo_open", judged.clone()),
            text("The date is yours."),
        ],
        Vec::new(),
        judged,
    );
    let core = Core::start(&database, &magpie);
    talk(&core, "Leave the release date to me.").await;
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

/// One goal says the decision the same for two of its tasks: a to-do for each task, the second pointing at the first,
/// each task waits, and the answer to either releases both.
#[tokio::test]
async fn a_decision_two_tasks_of_a_goal_wait_on_is_one_todo_for_each_task_and_one_answer() {
    let (database, store) = store("todo_twin_two_tasks").await;
    let agent = AgentId::new("alpha");
    let other = "Is the budget fixed?";
    let (goal, first, second) = {
        let (goal, _, first) = goal(&store, WHAT).await;
        let second = store
            .shared(async |transaction| {
                let task = NewTask {
                    title: "Announce the release".to_owned(),
                    purpose: "Announce the release".to_owned(),
                    done_when: "The release is announced".to_owned(),
                    kind: TaskKind::Other { doer: None },
                    brief: "Announce the release on the date.".to_owned(),
                    skills: Vec::new(),
                    tool: Some("claude".to_owned()),
                    after: Vec::new(),
                    needs: Default::default(),
                    secrets: Vec::new(),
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
                    held: false,
                    opened_by: OpenedBy::Agent,
                };
                work::todo_open(transaction, &agent, new).await?;
                Ok(task)
            })
            .await
            .unwrap();
        (goal, first, second)
    };
    let mut goals = decision(RETITLED, "2026-12-05");
    goals["task"] = json!(2);
    let magpie = scripted(
        vec![
            call("goal_tell", json!({"goal": goal.0.to_string()})),
            text("I told the goal."),
        ],
        vec![
            call("todo_open", goals.clone()),
            text("The announcement waits on the date too."),
        ],
        goals,
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    talk(&core, "The announcement waits on the release date as well.").await;
    until(
        "the goal session did not read its retry's result",
        async || asked(&magpie, "goal") == 3,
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

    let rows: Vec<(Uuid, Uuid, Option<Uuid>)> = store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT todo_id, task_id, same_as FROM work.todos
                     WHERE cardinality(options) > 0 ORDER BY created_at, todo_id",
                    &[],
                )
                .await?;
            Ok(rows
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2)))
                .collect())
        })
        .await
        .unwrap();
    assert_eq!(
        rows.iter().map(|row| (row.1, row.2)).collect::<Vec<_>>(),
        vec![(first.0, None), (second.0, Some(rows[0].0))]
    );

    answer(&core, rows[0].0, json!({"option": LATER})).await;
    for task in [first, second] {
        until("a task was not released", async || {
            one::<i64>(
                &store,
                "SELECT count(*) FROM work.runs WHERE task_id = $1",
                task.0,
            )
            .await
                == 1
        })
        .await;
    }
    for (todo, ..) in &rows {
        let state: String = one(
            &store,
            "SELECT state FROM work.todos WHERE todo_id = $1",
            *todo,
        )
        .await;
        assert_eq!(state, "done");
    }
}

/// The to-do the item read gives for `todo`.
async fn read(core: &Core, todo: Uuid) -> Value {
    let api = core.agents.strip_suffix("/agents").unwrap();
    let response = reqwest::Client::new()
        .get(format!("{api}/work/items/{todo}"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.json().await.unwrap()
}

/// An agent that has no ground to recommend a choice leaves `recommend` out. The to-do opens, reads as the agent's with
/// no recommendation, still holds a second open with its choices, and its answer is still told to the agent.
#[tokio::test]
async fn an_agents_to_do_with_choices_and_no_recommendation_opens_holds_its_twin_and_is_told_when_answered()
 {
    let (database, store) = store("todo_twin_no_recommendation").await;
    let open =
        json!({"what": WHAT, "why": "The release plan waits on it.", "options": [EARLIER, LATER]});
    let mut replies = VecDeque::from([
        call("todo_open", open.clone()),
        call("todo_open", open),
        text("I left the date to you."),
    ]);
    let magpie = Magpie::answering(move |_| replies.pop_front().unwrap_or_else(|| text("Noted.")));
    let core = Core::start(&database, &magpie);

    talk(&core, "Leave the release date to me.").await;

    let (todo, ..) = decision_row(&store).await;
    assert_eq!(todos(&store).await.len(), 1);
    assert_eq!(
        result_of(&magpie, "app", 2)["held"],
        json!([{"todo": todo, "what": WHAT, "where": "your conversation"}])
    );
    let read = read(&core, todo).await;
    assert_eq!(read["todo"]["opened_by"], "agent");
    assert!(read["todo"].get("recommend").is_none(), "{read}");
    assert_eq!(read["todo"]["options"], json!([EARLIER, LATER]));

    answer(&core, todo, json!({"option": LATER})).await;
    until("the keeper was not told", async || {
        asked(&magpie, "app") == 4
    })
    .await;
    let requests = magpie.requests();
    let words = format!("My answer to \"{WHAT}\": {LATER}");
    let messages = requests.last().unwrap().body["messages"]
        .as_array()
        .unwrap();
    assert!(
        messages.iter().any(|message| {
            message["role"] == "user"
                && message["content"]
                    .as_str()
                    .is_some_and(|content| content.contains(&words))
        }),
        "{messages:?}"
    );
}
