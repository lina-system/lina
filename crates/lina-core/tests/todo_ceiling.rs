//! A ceiling on new judgement to-dos, shown at set times (lina#1540). A judgement a goal session opens waits: the
//! person's list, the chat and the push show it only from a set time in the person's zone, at most the ceiling a day,
//! oldest first. One due today, one asked for in the person's own turn and a plain to-do are shown at once. A held
//! to-do parks its task and the goal's other tasks start.

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Days, NaiveDate, Timelike as _, Utc};
use chrono_tz::Tz;
use lina_core::show_held;
use lina_core::store::{AgentId, Store};
use lina_core::work::{
    self, Filter, GoalId, NewTask, NewTodo, OpenedBy, SettingsEdit, SettingsWrite, TaskId, TaskKind,
};
use magpie::{Magpie, Reply, Request};
use serde_json::{Value, json};
use server::{Core, GOAL_DRIVER_ON, TOKEN};
use support::Database;
use uuid::Uuid;

const ZONE: Tz = chrono_tz::Asia::Seoul;
const FIVE: [&str; 5] = [
    "Which wood?",
    "Which finish?",
    "Which legs?",
    "Which size?",
    "Which maker?",
];

/// The goal session's requests offer `plan`; every other request is the conversation's.
fn session(request: &Request) -> &'static str {
    let tools = request.body["tools"].as_array();
    if tools.is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "plan")) {
        "goal"
    } else {
        "app"
    }
}

fn asks(id: usize, what: &str, judgement: bool, due: Option<NaiveDate>) -> (&'static str, Reply) {
    let mut arguments =
        json!({"what": what, "why": "The build waits on it.", "judgement": judgement});
    if let Some(due) = due {
        arguments["due"] = json!(due.to_string());
    }
    let call = (format!("call-{id}"), "todo_open".to_owned(), arguments);
    ("goal", Reply::Calls(vec![call]))
}

fn says(words: &str) -> (&'static str, Reply) {
    ("goal", Reply::Stream(vec![words.to_owned()], None))
}

fn today(zone: Tz) -> NaiveDate {
    DateTime::<Utc>::from(SystemTime::now())
        .with_timezone(&zone)
        .date_naive()
}

/// `hour`:`minute` in the person's zone, `days` after today there.
fn at(days: u64, hour: u32, minute: u32) -> DateTime<Utc> {
    (today(ZONE) + Days::new(days))
        .and_hms_opt(hour, minute, 0)
        .unwrap()
        .and_local_timezone(ZONE)
        .unwrap()
        .to_utc()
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

fn one_task(title: &str) -> NewTask {
    NewTask {
        title: title.to_owned(),
        purpose: title.to_owned(),
        done_when: format!("{title}: RESULT.md names notes.md"),
        kind: TaskKind::Other { doer: None },
        brief: format!("{title}, and upload notes.md."),
        skills: Vec::new(),
        tool: Some("claude".to_owned()),
        after: Vec::new(),
        needs: Default::default(),
        secrets: Vec::new(),
    }
}

/// alpha's open goal. With no tasks the driver wakes its session to plan.
async fn goal(store: &Store, tasks: &[NewTask]) -> (GoalId, Vec<TaskId>) {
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
    store
        .shared(async |transaction| {
            let goal = work::goal_open(
                transaction,
                &agent,
                conversation,
                "Build the desk",
                "do it well",
                None,
                None,
            )
            .await?;
            let tasks = if tasks.is_empty() {
                Vec::new()
            } else {
                work::plan_change(transaction, goal, tasks, &[]).await?
            };
            Ok((goal, tasks))
        })
        .await
        .unwrap()
}

async fn set_ceiling(store: &Store, ceiling: i64) {
    let by = json!({"kind": "cli", "principal": "owner", "device": "local"});
    let patch = json!({"todos": {"ceiling": ceiling}});
    let written = store
        .shared(async |transaction| {
            let newest = work::settings_revision(transaction, None).await?.unwrap();
            work::settings_write(
                transaction,
                &newest.etag(),
                SettingsEdit::Patch(&patch),
                &by,
                false,
            )
            .await
        })
        .await
        .unwrap();
    assert!(matches!(written, SettingsWrite::Written { .. }));
}

/// Waits until `count` to-dos exist and no turn of alpha's is on its way.
async fn asked(store: &Store, count: i64) {
    until("the goal session did not ask", async || {
        let todos: i64 = store
            .shared(async |transaction| {
                Ok(transaction
                    .query_one("SELECT count(*) FROM work.todos", &[])
                    .await?
                    .get(0))
            })
            .await
            .unwrap();
        let pending: bool = store
            .scoped(&AgentId::new("alpha"), async |transaction| {
                Ok(transaction
                    .query_one(
                        "SELECT EXISTS (SELECT FROM memory.turns WHERE state IN ('queued', 'running'))",
                        &[],
                    )
                    .await?
                    .get(0))
            })
            .await
            .unwrap();
        todos == count && !pending
    })
    .await;
}

/// The to-dos on the person's list, in its order.
async fn listed(store: &Store) -> Vec<String> {
    let filter = Filter {
        on_person: true,
        ..Filter::default()
    };
    store
        .shared(async |transaction| work::items(transaction, &filter).await)
        .await
        .unwrap()
        .iter()
        .map(|item| {
            serde_json::to_value(item).unwrap()["title"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

/// The to-do of each card in alpha's chats, in the order the to-dos were opened.
async fn carded(store: &Store) -> Vec<String> {
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            let rows = transaction
                .query(
                    "SELECT w.what FROM memory.messages m
                     JOIN work.todos w ON w.todo_id::text = m.native #>> '{ref,id}'
                     ORDER BY w.created_at, w.todo_id",
                    &[],
                )
                .await?;
            Ok(rows.iter().map(|row| row.get(0)).collect())
        })
        .await
        .unwrap()
}

/// The titles a subscribed device is owed, sorted: the push has an order of its own.
async fn pushed(store: &Store) -> Vec<String> {
    let owed = store
        .shared(async |transaction| work::push_owed(transaction).await)
        .await
        .unwrap();
    let mut titles: Vec<String> = owed
        .iter()
        .map(|owed| {
            serde_json::from_str::<Value>(&owed.message).unwrap()["title"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    titles.sort();
    titles
}

/// The list, the chat and the push each hold the first `count` of the five.
async fn reached(store: &Store, count: usize, when: &str) {
    let first = &FIVE[..count];
    let mut sorted = first.to_vec();
    sorted.sort_unstable();
    assert_eq!(listed(store).await, first, "list {when}");
    assert_eq!(carded(store).await, first, "chat {when}");
    assert_eq!(pushed(store).await, sorted, "push {when}");
}

#[tokio::test]
async fn judgements_of_a_goal_session_reach_the_person_at_set_times_two_a_day_in_order() {
    let (database, store) = store("todo_ceiling_two").await;
    database.lina_core(&[
        "agent",
        "set",
        "beta",
        "--model",
        "test-model",
        "--timezone",
        "Asia/Seoul",
    ]);
    // Before the person is set: the ETag of the settings covers who that is.
    set_ceiling(&store, 2).await;
    // The person's zone is their LINA agent's, another agent than the keeper.
    database.lina_core(&["person", "set", "--lina-agent", "beta"]);
    store
        .shared(async |transaction| {
            work::push_subscribe(
                transaction,
                "https://push.example/phone",
                &[4; 65],
                &[7; 16],
                None,
            )
            .await
        })
        .await
        .unwrap();
    goal(&store, &[]).await;
    let mut replies: Vec<_> = FIVE
        .iter()
        .enumerate()
        .map(|(id, what)| asks(id, what, true, None))
        .collect();
    replies.push(says("Asked."));
    let magpie = Magpie::keyed(session, replies);
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    asked(&store, 5).await;
    // From here only the instants below show anything.
    drop(core);
    reached(&store, 0, "as opened").await;
    let told = magpie.requests().last().unwrap().body.to_string();
    assert!(
        told.contains("at the next set time"),
        "the session is not told"
    );

    show_held(&store, at(1, 8, 59)).await;
    reached(&store, 0, "before the first set time").await;
    show_held(&store, at(1, 9, 0)).await;
    reached(&store, 2, "at the first set time").await;
    // A restarted core passes over the same rows.
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    show_held(&store, at(1, 9, 0)).await;
    reached(&store, 2, "after a restart").await;
    show_held(&store, at(1, 18, 0)).await;
    reached(&store, 2, "at the second set time of the day").await;
    show_held(&store, at(2, 9, 0)).await;
    reached(&store, 4, "the next day").await;
    show_held(&store, at(3, 18, 0)).await;
    reached(&store, 5, "the day after").await;
}

#[tokio::test]
async fn a_judgement_due_today_or_asked_in_the_persons_turn_and_a_plain_todo_are_shown_at_once() {
    let (database, store) = store("todo_ceiling_at_once").await;
    let (goal, _) = goal(&store, &[]).await;
    // No LINA agent is named, so the person's day is UTC's.
    let day = today(chrono_tz::UTC);
    let magpie = Magpie::keyed(
        session,
        vec![
            asks(0, "Pay the deposit today?", true, Some(day)),
            asks(1, "Measure the wall.", false, None),
            asks(2, "Order next week?", true, Some(day + Days::new(1))),
            says("Asked."),
            asks(3, "Keep the old top?", true, None),
            says("Asked you."),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    asked(&store, 3).await;
    let base = core.agents.strip_suffix("/agents").unwrap();
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{base}/work/items/{}/talk", goal.0))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": "Ask me about the top now."}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body = response.text().await.unwrap();
    assert!(body.contains("event: run.completed"), "{body}");
    asked(&store, 4).await;

    let shown = [
        "Pay the deposit today?",
        "Measure the wall.",
        "Keep the old top?",
    ];
    let mut list = listed(&store).await;
    list.sort();
    let mut expected = shown.to_vec();
    expected.sort_unstable();
    assert_eq!(list, expected);
    assert_eq!(carded(&store).await, shown);
}

#[tokio::test]
async fn a_held_todo_parks_its_task_and_the_goals_other_task_starts() {
    let (database, store) = store("todo_ceiling_parks").await;
    let tasks = [one_task("Cut the top"), one_task("Sand the legs")];
    let (goal, tasks) = goal(&store, &tasks).await;
    let new = NewTodo {
        goal: Some(goal),
        task: Some(tasks[0]),
        what: "Which wood?",
        why: "The cut waits on it.",
        recommend: "",
        material: "",
        once_key: None,
        options: &[],
        due: None,
        judgement: true,
        held: true,
        opened_by: OpenedBy::Agent,
    };
    store
        .shared(async |transaction| work::todo_open(transaction, &AgentId::new("alpha"), new).await)
        .await
        .unwrap()
        .unwrap();
    let runs = async |task: TaskId| -> i64 {
        store
            .shared(async |transaction| {
                Ok(transaction
                    .query_one(
                        "SELECT count(*) FROM work.runs WHERE task_id = $1",
                        &[&task.0],
                    )
                    .await?
                    .get(0))
            })
            .await
            .unwrap()
    };
    let magpie = Magpie::start(Vec::new());
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    until("the other task did not start", async || {
        runs(tasks[1]).await == 1
    })
    .await;
    // One pass queues every ready task, so the parked one would have its run by now.
    assert_eq!(runs(tasks[0]).await, 0);
    drop(core);
}

/// A zone where it is now about three in the morning, so the next 09:00 there is still today.
fn early_zone() -> Tz {
    let hour = i64::from(DateTime::<Utc>::from(SystemTime::now()).hour());
    let ahead = (3 - hour).rem_euclid(24);
    let ahead = if ahead > 14 { ahead - 24 } else { ahead };
    // The sign of an Etc zone's name is the reverse of its offset.
    format!("Etc/GMT{:+}", -ahead).parse().unwrap()
}

#[tokio::test]
async fn a_held_judgement_asked_again_to_be_shown_at_once_is_and_leaves_the_days_ceiling_whole() {
    let (database, store) = store("todo_ceiling_again").await;
    let zone = early_zone();
    database.lina_core(&[
        "agent",
        "set",
        "beta",
        "--model",
        "test-model",
        "--timezone",
        zone.name(),
    ]);
    set_ceiling(&store, 1).await;
    database.lina_core(&["person", "set", "--lina-agent", "beta"]);
    let (goal, _) = goal(&store, &[]).await;
    let day = today(zone);
    // A held judgement of no goal, which the session names as the same one.
    let options = ["oak".to_owned(), "ash".to_owned()];
    let new = NewTodo {
        goal: None,
        task: None,
        what: "Which top?",
        why: "The order waits on it.",
        recommend: "",
        material: "",
        once_key: None,
        options: &options,
        due: None,
        judgement: true,
        held: true,
        opened_by: OpenedBy::Agent,
    };
    let top = store
        .shared(async |transaction| work::todo_open(transaction, &AgentId::new("alpha"), new).await)
        .await
        .unwrap()
        .unwrap();
    let same = json!({"what": "Which top, then?", "why": "The order waits on it.", "judgement": true,
        "options": options, "same_as": top.0.to_string(), "due": day.to_string()});
    let magpie = Magpie::keyed(
        session,
        vec![
            asks(0, "Pay the deposit?", true, None),
            asks(1, "Pay the deposit?", true, Some(day)),
            (
                "goal",
                Reply::Calls(vec![("call-2".to_owned(), "todo_open".to_owned(), same)]),
            ),
            asks(3, "Keep the old top?", true, None),
            asks(4, "Which wood?", true, None),
            asks(5, "Which finish?", true, None),
            says("Asked."),
            asks(6, "Keep the old top?", true, None),
            says("Asked you."),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    asked(&store, 5).await;
    let first = magpie.requests()[1].body.to_string();
    assert!(first.contains("at the next set time"), "not held at first");
    let mut at_once = vec!["Which top?", "Pay the deposit?"];
    assert_eq!(carded(&store).await, at_once, "chat after the due date");
    let mut list = listed(&store).await;
    list.sort();
    assert_eq!(list, ["Pay the deposit?", "Which top?"]);

    let base = core.agents.strip_suffix("/agents").unwrap();
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{base}/work/items/{}/talk", goal.0))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": "Ask me about the old top now."}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body = response.text().await.unwrap();
    assert!(body.contains("event: run.completed"), "{body}");
    asked(&store, 5).await;
    drop(core);
    at_once.push("Keep the old top?");
    assert_eq!(
        carded(&store).await,
        at_once,
        "chat after the person's turn"
    );
    assert_eq!(listed(&store).await.len(), 3);

    let nine = day
        .and_hms_opt(9, 0, 0)
        .unwrap()
        .and_local_timezone(zone)
        .unwrap()
        .to_utc();
    at_once.push("Which wood?");
    for when in ["at the set time", "a second time"] {
        show_held(&store, nine).await;
        assert_eq!(carded(&store).await, at_once, "chat {when}");
        assert_eq!(listed(&store).await.len(), 4, "list {when}");
    }
}
